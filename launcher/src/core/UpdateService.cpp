#include "UpdateService.h"

#include "AppSettings.h"
#include "EmulatorBuild.h"
#include "Paths.h"
#include "ProcessGate.h"

#include <QCoreApplication>
#include <QDateTime>
#include <QDir>
#include <QDirIterator>
#include <QEventLoop>
#include <QFile>
#include <QFileInfo>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QMetaObject>
#include <QNetworkAccessManager>
#include <QNetworkReply>
#include <QNetworkRequest>
#include <QProcess>
#include <QSaveFile>
#include <QThread>
#include <QTimer>

#include <algorithm>
#include <memory>

namespace {

// An asset download that stops sending data for this long is given up on rather than held forever;
// progress restarts the clock.
constexpr int kAssetStallTimeoutMs = 60000;

// One GET into memory or into a file. GitHub's API wants a User-Agent, and its asset downloads
// redirect to a storage host, so redirects are followed.
bool httpGet(const QUrl& url, const QByteArray& userAgent, QIODevice* sink, QByteArray* body,
             const std::function<bool(qint64, qint64)>& progress, int timeoutMs, QString* error,
             bool* partial = nullptr, bool reload = false)
{
    QNetworkAccessManager nam;
    QNetworkRequest req(url);
    req.setHeader(QNetworkRequest::UserAgentHeader, userAgent);
    req.setRawHeader("Accept", "application/vnd.github+json");
    if (reload)
        req.setRawHeader("Cache-Control", "no-cache");
    req.setAttribute(QNetworkRequest::RedirectPolicyAttribute, QNetworkRequest::NoLessSafeRedirectPolicy);
    if (timeoutMs > 0)
        req.setTransferTimeout(timeoutMs);
    QNetworkReply* reply = nam.get(req);
    QEventLoop loop;
    bool cancelled = false;
    QObject::connect(reply, &QNetworkReply::finished, &loop, &QEventLoop::quit);
    QObject::connect(reply, &QNetworkReply::readyRead, &loop, [reply, sink, body] {
        const QByteArray chunk = reply->readAll();
        if (sink)
            sink->write(chunk);
        else if (body)
            body->append(chunk);
    });
    QObject::connect(reply, &QNetworkReply::downloadProgress, &loop, [&](qint64 done, qint64 total) {
        if (progress && !cancelled && !progress(done, total)) {
            cancelled = true;
            reply->abort();
        }
    });
    loop.exec();
    const QByteArray rest = reply->readAll();
    if (sink)
        sink->write(rest);
    else if (body)
        body->append(rest);
    const QNetworkReply::NetworkError code = reply->error();
    const QString message = reply->errorString();
    const int status = reply->attribute(QNetworkRequest::HttpStatusCodeAttribute).toInt();
    reply->deleteLater();
    if (cancelled) {
        if (error)
            *error = QStringLiteral("cancelled");
        return false;
    }
    if (code != QNetworkReply::NoError) {
        if (error)
            *error = message;
        return false;
    }
    if (sink && status != 200) {
        if (partial)
            *partial = status == 206;
        if (error)
            *error = QStringLiteral("HTTP %1 返回了不完整的文件").arg(status);
        return false;
    }
    return true;
}

QByteArray fetchDefault(const QUrl& url, const QByteArray& userAgent, int timeoutMs, QString* error)
{
    QByteArray body;
    if (!httpGet(url, userAgent, nullptr, &body, {}, timeoutMs, error))
        return {};
    return body;
}

bool downloadDefault(const QUrl& url, const QByteArray& userAgent, const QString& file,
                     const std::function<bool(qint64, qint64)>& progress, QString* error)
{
    bool partial = false;
    const auto attempt = [&](bool reload) {
        QSaveFile out(file);
        if (out.open(QIODevice::WriteOnly)) {
            if (!httpGet(url, userAgent, &out, nullptr, progress, kAssetStallTimeoutMs, error, &partial, reload))
                return false;
            if (out.commit()) {
                if (error)
                    error->clear();
                return true;
            }
        }
        if (error)
            *error = QStringLiteral("无法写入 %1").arg(QDir::toNativeSeparators(file));
        return false;
    };
    return attempt(false) || (partial && attempt(true));
}

QString join(const QString& a, const QString& b) { return QDir::cleanPath(a + QLatin1Char('/') + b); }

bool samePath(const QString& a, const QString& b)
{
#ifdef Q_OS_WIN
    return QDir::cleanPath(a).compare(QDir::cleanPath(b), Qt::CaseInsensitive) == 0;
#else
    return QDir::cleanPath(a) == QDir::cleanPath(b);
#endif
}

bool removeTree(const QString& dir)
{
    QDir d(dir);
    return !d.exists() || d.removeRecursively();
}

// Unpacks a zip into dir. Windows 10 and later ship bsdtar as tar.exe, which reads zip; unzip and
// PowerShell's Expand-Archive are the fallbacks (a plain GNU tar cannot read zip, so on Linux this
// uses unzip).
bool extract(const QString& zip, const QString& dir, QString* error)
{
    if (!QDir().mkpath(dir)) {
        if (error)
            *error = QStringLiteral("无法创建 %1").arg(QDir::toNativeSeparators(dir));
        return false;
    }
    const QList<QStringList> attempts = {
        {QStringLiteral("tar"), QStringLiteral("-xf"), zip, QStringLiteral("-C"), dir},
        {QStringLiteral("unzip"), QStringLiteral("-o"), QStringLiteral("-q"), zip, QStringLiteral("-d"), dir},
        {QStringLiteral("powershell"), QStringLiteral("-NoProfile"), QStringLiteral("-NonInteractive"), QStringLiteral("-Command"),
         QStringLiteral("Expand-Archive -LiteralPath '%1' -DestinationPath '%2' -Force").arg(zip, dir)},
    };
    QStringList reasons;
    for (const QStringList& args : attempts) {
        QProcess p;
        p.setProcessChannelMode(QProcess::MergedChannels);
        p.start(args.value(0), args.mid(1));
        if (!p.waitForStarted(5000)) {
            reasons << QStringLiteral("%1 未启动").arg(args.value(0));
            continue;
        }
        if (!p.waitForFinished(300000) || p.exitStatus() != QProcess::NormalExit || p.exitCode() != 0) {
            reasons << QStringLiteral("%1: %2").arg(args.value(0), QString::fromLocal8Bit(p.readAll()).trimmed().section(QLatin1Char('\n'), 0, 0));
            continue;
        }
        return true;
    }
    if (error)
        *error = QStringLiteral("无法解压 %1（%2）").arg(QFileInfo(zip).fileName(), reasons.join(QStringLiteral("; ")));
    return false;
}

// The directory that holds the launcher program inside an unpacked launcher zip.
QString findLauncherDir(const QString& root, const QString& program)
{
    if (QFileInfo::exists(join(root, program)))
        return root;
    QDirIterator it(root, {program}, QDir::Files, QDirIterator::Subdirectories);
    if (it.hasNext())
        return QFileInfo(it.next()).absolutePath();
    return {};
}

QByteArray userAgentFor(const QString& launcherVersion)
{
    return QStringLiteral("XSEmuLauncher/%1").arg(launcherVersion).toUtf8();
}

}

UpdateService::UpdateService(AppSettings& settings, ProcessGate& gate, QObject* parent)
    : QObject(parent)
    , m_settings(settings)
    , m_gate(gate)
{
    setDirectories(Paths::appDir(), Paths::coreDir());
    m_fetch = [version = launcherVersion()](const QUrl& url, QString* error, int timeoutMs) {
        return fetchDefault(url, userAgentFor(version), timeoutMs, error);
    };
    m_download = [version = launcherVersion()](const QUrl& url, const QString& file,
                                               const std::function<bool(qint64, qint64)>& progress, QString* error) {
        return downloadDefault(url, userAgentFor(version), file, progress, error);
    };
    refresh();
}

UpdateService::~UpdateService()
{
    m_cancel.store(true);
    if (m_thread) {
        m_thread->wait(10000);
        m_thread = nullptr;
    }
}

void UpdateService::setDirectories(const QString& appDir, const QString& coreDir)
{
    m_appDir = QDir::cleanPath(appDir);
    m_coreDir = QDir::cleanPath(coreDir);
}

void UpdateService::setTransport(Fetch fetch, Download download)
{
    if (fetch)
        m_fetch = std::move(fetch);
    if (download)
        m_download = std::move(download);
}

QString UpdateService::launcherVersion() const { return QStringLiteral(XSEMU_VERSION); }

QString UpdateService::installedCoreVersion() const
{
    // The release packaging writes core\version.json and every Core update rewrites it, so it names
    // the bundled Core exactly (the emulator's --version reports its Cargo version, without the
    // release's pre-release suffix).
    QFile f(join(m_coreDir, kCoreVersionFile));
    if (f.open(QIODevice::ReadOnly)) {
        QString parseError;
        const QJsonObject o = parseJsonObject(f.readAll(), &parseError);
        const QString v = o.value(QLatin1String("version")).toString().trimmed();
        if (!v.isEmpty())
            return v;
    }
    // No version file (a Core placed by hand, or the 0.1.0-pre.1 layout): the emulator's own answer,
    // when it has been asked already.
    QString v = EmulatorBuild::cached(m_settings.emulatorPath()).version;
    if (v.startsWith(QLatin1String("XSEmu ")))
        v = v.mid(6).trimmed();
    return v;
}

void UpdateService::forgetCoreAnswer() const { EmulatorBuild::forget(m_settings.emulatorPath()); }

QString UpdateService::previousCoreDir() const { return m_coreDir + QLatin1String(".old"); }

void UpdateService::simulateForScreenshot(const Status& status)
{
    m_simulated = true;
    m_status = status;
    emit changed();
}

void UpdateService::refresh()
{
    if (m_status.busy() || m_simulated)
        return;
    m_status.launcherVersion = launcherVersion();
    m_status.corePath = m_settings.emulatorPath();
    m_status.coreBundled = !m_status.corePath.isEmpty() && samePath(QFileInfo(m_status.corePath).absolutePath(), m_coreDir);
    m_status.installedCore = installedCoreVersion();
    m_status.corePreviousKept = QFileInfo::exists(previousCoreDir());
    if (!m_status.checkedAt.isValid())
        m_status.checkedAt = m_settings.lastUpdateCheck();
}

bool UpdateService::canInstall(Part part, QString* why) const
{
    const auto no = [why](const QString& reason) {
        if (why)
            *why = reason;
        return false;
    };
    if (why)
        why->clear();
    if (m_status.busy())
        return no(QStringLiteral("更新已在进行中。"));
    if (!m_gate.isFree())
        return no(QStringLiteral("XSEmu 正在处理 %1。请停止后再更新。").arg(m_gate.ownerTitle().isEmpty() ? QStringLiteral("一个游戏") : m_gate.ownerTitle()));
    if (const ProcessGate::External other = m_gate.external(); other.busy())
        return no(other.reason());
    if (part == Part::Launcher) {
        if (!m_status.launcherUpdate)
            return no(QStringLiteral("XSEmu Launcher 已是最新版本。"));
#ifndef Q_OS_WIN
        return no(QStringLiteral("启动器仅在 Windows 上自我替换。在此系统上，请从源码构建。"));
#else
        if (!QFileInfo(m_appDir).isWritable())
            return no(QStringLiteral("启动器文件夹为只读，因此无法自我替换。"));
#endif
    } else {
        if (!m_status.coreBundled)
            return no(QStringLiteral("XSEmu Core 设置为 %1，位于启动器自身文件夹之外。只会更新随附的 Core。")
                          .arg(QDir::toNativeSeparators(m_status.corePath)));
        if (!m_status.coreUpdate)
            return no(QStringLiteral("XSEmu Core 已是最新版本。"));
        if (!QFileInfo(m_coreDir).isWritable())
            return no(QStringLiteral("启动器的 core 文件夹为只读，因此无法更新。"));
    }
    return true;
}

void UpdateService::setState(State state, const QString& message)
{
    m_status.state = state;
    m_status.message = message;
    if (state != State::Idle && state != State::Failed)
        m_status.error.clear();
    emit changed();
}

void UpdateService::finishFailed(const QString& error)
{
    releaseGate();
    m_status.state = State::Failed;
    m_status.error = error;
    m_status.message = error;
    m_status.done = -1;
    m_status.total = -1;
    emit changed();
}

void UpdateService::post(std::function<void()> f)
{
    QMetaObject::invokeMethod(this, std::move(f), Qt::QueuedConnection);
}

void UpdateService::startWorker(std::function<void()> job)
{
    if (m_thread) {
        m_thread->wait();
        m_thread = nullptr;
    }
    m_cancel.store(false);
    QThread* t = QThread::create(std::move(job));
    m_thread = t;
    connect(t, &QThread::finished, t, &QObject::deleteLater);
    connect(t, &QThread::finished, this, [this, t] {
        if (m_thread == t)
            m_thread = nullptr;
    });
    t->start();
}

void UpdateService::cancel()
{
    if (!m_status.busy())
        return;
    m_cancel.store(true);
    m_status.message = QStringLiteral("停止中...");
    emit changed();
}

void UpdateService::check(bool manual)
{
    if (m_status.busy())
        return;
    refresh();
    m_manual = manual;
    setState(State::Checking, QStringLiteral("正在检查更新..."));

    // Everything the worker needs, read here: QSettings is not shared with another thread.
    auto inputs = std::make_shared<CheckInputs>(CheckInputs{launcherVersion(), m_status.installedCore, m_settings.prereleaseUpdates()});
    startWorker([this, inputs] { runCheck(*inputs); });
}

void UpdateService::runCheck(const CheckInputs& in)
{
    const auto fail = [this](const QString& why) {
        post([this, why] { finishFailed(why); });
    };
    QString error;
    const QByteArray list = m_fetch(QUrl(QString::fromLatin1(kApiReleases)), &error, 30000);
    if (m_cancel.load()) {
        post([this] { setState(State::Idle, QStringLiteral("已停止检查。")); });
        return;
    }
    if (!error.isEmpty()) {
        fail(QStringLiteral("无法读取发行版列表：%1").arg(error));
        return;
    }
    QJsonParseError parseError;
    const QJsonDocument doc = QJsonDocument::fromJson(list, &parseError);
    if (parseError.error != QJsonParseError::NoError || !doc.isArray()) {
        fail(QStringLiteral("发行版列表不是 GitHub 返回的内容（%1）。").arg(parseError.errorString()));
        return;
    }
    QList<QJsonObject> candidates;
    for (const QJsonValue& v : doc.array()) {
        const QJsonObject release = v.toObject();
        if (release.value(QLatin1String("draft")).toBool())
            continue;
        if (release.value(QLatin1String("prerelease")).toBool() && !in.prereleases)
            continue;
        if (releaseAssetUrl(release, QString::fromLatin1(kManifestAsset)).isEmpty())
            continue;
        QString tag = release.value(QLatin1String("tag_name")).toString().trimmed();
        if (tag.startsWith(QLatin1Char('v')))
            tag = tag.mid(1);
        const bool newer = newerThan(tag, in.launcher) || (!in.core.isEmpty() && newerThan(tag, in.core));
        if (!newer)
            continue;
        candidates.append(release);
    }
    std::sort(candidates.begin(), candidates.end(), [](const QJsonObject& a, const QJsonObject& b) {
        return compare(ReleaseVersion::parse(a.value(QLatin1String("tag_name")).toString()),
                       ReleaseVersion::parse(b.value(QLatin1String("tag_name")).toString())) > 0;
    });

    Status found;
    QString why;
    int asked = 0;
    bool unreadable = false;
    for (const QJsonObject& release : candidates) {
        if (asked++ >= 5 || m_cancel.load())
            break;
        const QString url = releaseAssetUrl(release, QString::fromLatin1(kManifestAsset));
        QString fetchError;
        const QByteArray bytes = m_fetch(QUrl(url), &fetchError, 30000);
        if (!fetchError.isEmpty()) {
            unreadable = true;
            continue;
        }
        QString parseWhy;
        const QJsonObject manifest = parseJsonObject(bytes, &parseWhy);
        if (!parseWhy.isEmpty())
            continue;
        QString releaseWhy;
        const ReleaseInfo info = parseRelease(release, manifest, &releaseWhy);
        if (!info.hasParts()) {
            why = releaseWhy;
            unreadable = true;
            continue;
        }
        Status s;
        s.release = info;
        s.launcherVersion = in.launcher;
        s.installedCore = in.core;
        s.launcherUpdate = info.launcher.valid() && newerThan(info.launcher.version, in.launcher);
        // A Core whose version nobody knows (a hand-placed program) is not replaced blindly, and a
        // Core outside the launcher's folder is never replaced at all.
        s.coreUpdate = info.core.valid() && !in.core.isEmpty() && newerThan(info.core.version, in.core);
        s.checkedAt = QDateTime::currentDateTimeUtc();
        if (s.updateAvailable()) {
            found = s;
            break;
        }
    }

    post([this, found, asked, unreadable] {
        const bool had = found.updateAvailable();
        m_status.release = found.release;
        m_status.launcherUpdate = found.launcherUpdate;
        m_status.coreUpdate = found.coreUpdate && m_status.coreBundled;
        m_status.checkedAt = QDateTime::currentDateTimeUtc();
        m_settings.setLastUpdateCheck(m_status.checkedAt);
        m_status.done = -1;
        m_status.total = -1;
        m_status.state = had ? State::Available : State::UpToDate;
        if (had) {
            QStringList parts;
            if (m_status.launcherUpdate)
                parts << QStringLiteral("XSEmu Launcher %1").arg(found.release.launcher.version);
            if (m_status.coreUpdate)
                parts << QStringLiteral("XSEmu Core %1").arg(found.release.core.version);
            m_status.message = QStringLiteral("%1 可用。").arg(parts.join(QStringLiteral(" 和 ")));
            if (found.coreUpdate && !m_status.coreBundled)
                m_status.message += QStringLiteral("当前使用的 Core 位于启动器文件夹之外，因此只能更新启动器。");
        } else {
            m_status.message = asked == 0
                ? QStringLiteral("未找到比 %1 更新的版本。").arg(launcherVersion())
                : QStringLiteral("XSEmu Launcher %1 和 XSEmu Core %2 均为最新版本。")
                      .arg(launcherVersion(), m_status.installedCore.isEmpty() ? QStringLiteral("（版本未知）") : m_status.installedCore);
            if (unreadable)
                m_status.message += QStringLiteral("部分较新版本无法读取，因此可能仍有一个版本存在。");
        }
        emit changed();
    });
}

void UpdateService::releaseGate()
{
    if (m_gate.owner() == ProcessGate::Owner::Update)
        m_gate.release(ProcessGate::Owner::Update);
}

void UpdateService::install(Part part)
{
    QString why;
    if (!canInstall(part, &why)) {
        finishFailed(why);
        return;
    }
    // Hold the one-process gate for the whole update. A game or a warm-up started mid-download would
    // otherwise be replaced under, or killed by the launcher quitting to update itself.
    const QString held = part == Part::Launcher ? QStringLiteral("启动器更新") : QStringLiteral("XSEmu Core 更新");
    if (!m_gate.acquire(ProcessGate::Owner::Update, held, [this] { cancel(); })) {
        finishFailed(QStringLiteral("有其他程序正在使用模拟器。更新需要启动器空闲。"));
        return;
    }
    const ReleasePart releasePart = part == Part::Launcher ? m_status.release.launcher : m_status.release.core;
    m_status.state = State::Downloading;
    m_status.message = QStringLiteral("正在下载 %1...").arg(releasePart.asset);
    m_status.error.clear();
    m_status.done = 0;
    m_status.total = releasePart.size;
    emit changed();
    startWorker([this, part, releasePart] { runInstall(part, releasePart); });
}

void UpdateService::runInstall(Part part, const ReleasePart& releasePart)
{
    const auto fail = [this](const QString& why) {
        post([this, why] { finishFailed(why); });
    };
    const QString updateDir = join(m_appDir, QString::fromLatin1(kUpdateDir));
    removeTree(updateDir);
    if (!QDir().mkpath(updateDir)) {
        fail(QStringLiteral("无法写入 %1。").arg(QDir::toNativeSeparators(m_appDir)));
        return;
    }
    const QString asset = join(updateDir, releasePart.asset);
    QString error;
    qint64 lastShown = -1;
    const bool downloaded = m_download(
        QUrl(releasePart.url), asset,
        [this, &lastShown](qint64 done, qint64 total) {
            const qint64 step = lastShown < 0 ? 0 : (total > 0 ? qMax<qint64>(1, total / 100) : 1 << 20);
            if (lastShown < 0 || done - lastShown >= step) {
                lastShown = done;
                post([this, done, total] {
                    m_status.done = done;
                    m_status.total = total;
                    emit changed();
                });
            }
            return !m_cancel.load();
        },
        &error);
    if (!downloaded) {
        fail(error == QLatin1String("cancelled") ? QStringLiteral("已停止。") : QStringLiteral("无法下载 %1：%2").arg(releasePart.asset, error));
        return;
    }
    post([this] { setState(State::Applying, QStringLiteral("正在检查下载...")); });
    if (m_gate.owner() != ProcessGate::Owner::Update) {
        fail(QStringLiteral("更新让位于游戏或预热；未替换任何内容。"));
        return;
    }
    if (const ProcessGate::External other = m_gate.external(); other.busy()) {
        fail(QStringLiteral("有一个 XSEmu 进程在启动器之外运行（%1）；未替换任何内容。").arg(other.reason()));
        return;
    }
    const QFileInfo file(asset);
    if (!file.isFile()) {
        fail(QStringLiteral("无法读取下载的 %1。").arg(releasePart.asset));
        return;
    }
    if (releasePart.size >= 0 && file.size() != releasePart.size) {
        fail(QStringLiteral("为 %2 下载了 %1 字节；预期为 %3。")
                 .arg(file.size()).arg(releasePart.asset).arg(releasePart.size));
        return;
    }
    const QString digest = fileSha256(asset);
    if (digest.isEmpty()) {
        fail(QStringLiteral("无法读取下载的 %1。").arg(releasePart.asset));
        return;
    }
    if (digest.compare(releasePart.sha256, Qt::CaseInsensitive) != 0) {
        fail(QStringLiteral("%1 与发行版声明的 SHA-256 不符。").arg(releasePart.asset));
        return;
    }
    const QString unpacked = join(updateDir, part == Part::Launcher ? QStringLiteral("launcher") : QStringLiteral("core"));
    if (!extract(asset, unpacked, &error)) {
        fail(error);
        return;
    }

    if (part == Part::Core) {
        QString applyError;
        const QString version = releasePart.version;
        if (!applyCore(unpacked, releasePart, updateDir, &applyError)) {
            fail(applyError);
            return;
        }
        post([this, version] {
            releaseGate();
            removeTree(join(m_appDir, QString::fromLatin1(kUpdateDir)));
            m_status.state = State::UpToDate;
            refresh();
            m_status.coreUpdate = false;
            m_status.launcherUpdate = m_status.release.launcher.valid() && newerThan(m_status.release.launcher.version, launcherVersion());
            m_status.state = m_status.updateAvailable() ? State::Available : State::UpToDate;
            m_status.message = QStringLiteral("XSEmu Core %1 已安装。在它启动之前，先前的副本会保留在 core.old 中，期间可以还原。")
                                   .arg(version);
            m_status.done = -1;
            m_status.total = -1;
            emit changed();
        });
        return;
    }

    const QString program = QStringLiteral("XSEmuLauncher.exe");
    const QString stage = findLauncherDir(unpacked, program);
    if (stage.isEmpty()) {
        fail(QStringLiteral("启动器的 zip 中没有 %1。").arg(program));
        return;
    }
    const QString backup = join(updateDir, QStringLiteral("backup"));
    const QString log = join(QDir::tempPath(), QStringLiteral("xsemu-launcher-update.log"));
    const QString script = writeUpdaterScript(&error);
    if (script.isEmpty()) {
        fail(error);
        return;
    }
    const QStringList args = {QStringLiteral("-NoProfile"), QStringLiteral("-ExecutionPolicy"), QStringLiteral("绕过"),
                              QStringLiteral("-WindowStyle"), QStringLiteral("隐藏"), QStringLiteral("-File"), script,
                              QStringLiteral("-WaitPid"), QString::number(QCoreApplication::applicationPid()),
                              QStringLiteral("-AppDir"), m_appDir, QStringLiteral("-Stage"), stage,
                              QStringLiteral("-Backup"), backup, QStringLiteral("-Log"), log,
                              QStringLiteral("-Program"), program};
    if (!QProcess::startDetached(QStringLiteral("powershell.exe"), args)) {
        fail(QStringLiteral("无法启动更新程序。"));
        return;
    }
    post([this] {
        releaseGate();
        m_status.state = State::Applying;
        m_status.message = QStringLiteral("正在重启启动器以完成更新...");
        m_status.done = -1;
        m_status.total = -1;
        emit changed();
        emit launcherUpdateReady();
    });
}

bool UpdateService::applyCore(const QString& staged, const ReleasePart& part, const QString& updateDir, QString* error)
{
    const auto fail = [error](const QString& why) {
        if (error)
            *error = why;
        return false;
    };
    // The manifest names the Core's files; the program must be one of them, and it must answer
    // --version as XSEmu before anything in the launcher's folder is touched.
    QString program;
    for (const ReleaseFile& f : part.files) {
        if (QFileInfo(f.name).fileName() == Paths::emulatorExecutableName())
            program = f.name;
    }
    if (program.isEmpty())
        return fail(QStringLiteral("Core 的清单中未列出 %1。").arg(Paths::emulatorExecutableName()));
    for (const ReleaseFile& f : part.files) {
        const QString file = join(staged, f.name);
        if (!QFileInfo::exists(file))
            return fail(QStringLiteral("Core 的压缩包中没有 %1。").arg(f.name));
        if (fileSha256(file).compare(f.sha256, Qt::CaseInsensitive) != 0)
            return fail(QStringLiteral("Core 压缩包中的 %1 与发行版声明的 SHA-256 不符。").arg(f.name));
    }
    const EmulatorBuild probe = EmulatorBuild::probe(join(staged, program));
    if (!probe.found || !probe.version.startsWith(QLatin1String("XSEmu ")))
        return fail(QStringLiteral("新的 XSEmu Core 未响应 --version，因此未安装。"));
    if (!probe.capable)
        return fail(QStringLiteral("新的 XSEmu Core 对此启动器而言过旧（%1），因此未安装。").arg(probe.version));

    // Keep the previous copy of every file the update replaces, instead of the whole folder: the DX
    // compiler beside the Core belongs to the launcher and is not part of a Core update. The restore
    // also removes a file the update introduced (a version file beside an older hand-placed Core).
    const QString previous = previousCoreDir();
    // Two copies, for two different jobs. `recent` is exactly what this update replaces, and a failure
    // restores it (it is dropped with the update folder). `previous` (core.old) is the last Core a
    // launch proved: it is what the user can go back to, so a second update must not overwrite it with
    // a build that has not started yet.
    const QString recent = join(updateDir, QStringLiteral("core-previous"));
    const bool keepProven = !QFileInfo::exists(previous);
    const auto copyTo = [&](const QString& dir) -> bool {
        if (!QDir().mkpath(dir))
            return false;
        for (const ReleaseFile& f : part.files) {
            const QString from = join(m_coreDir, f.name);
            if (!QFileInfo::exists(from))
                continue;
            const QString to = join(dir, f.name);
            QDir().mkpath(QFileInfo(to).absolutePath());
            QFile::remove(to);
            if (!QFile::copy(from, to))
                return false;
        }
        return true;
    };
    // False when something could not be put back: the copy in `recent` is then the only one left, so
    // it must not be deleted.
    const auto restore = [&]() -> bool {
        bool ok = true;
        for (const ReleaseFile& f : part.files) {
            const QString from = join(recent, f.name);
            const QString to = join(m_coreDir, f.name);
            if (QFileInfo::exists(from)) {
                QFile::remove(to);
                ok = QFile::copy(from, to) && ok;
            } else if (QFileInfo::exists(to)) {
                ok = QFile::remove(to) && ok;
            }
        }
        return ok;
    };
    if (!copyTo(recent)) {
        removeTree(recent);
        return fail(QStringLiteral("无法将当前 XSEmu Core 复制到旁边，因此未替换任何内容。"));
    }
    if (keepProven && !copyTo(previous)) {
        removeTree(recent);
        removeTree(previous);
        return fail(QStringLiteral("无法保留可回退的副本，因此未替换任何内容。"));
    }
    if (!QDir().mkpath(m_coreDir)) {
        removeTree(recent);
        if (keepProven)
            removeTree(previous);
        return fail(QStringLiteral("无法写入 %1。").arg(QDir::toNativeSeparators(m_coreDir)));
    }
    for (const ReleaseFile& f : part.files) {
        const QString to = join(m_coreDir, f.name);
        QDir().mkpath(QFileInfo(to).absolutePath());
        QFile::remove(to);
        if (!QFile::copy(join(staged, f.name), to) || fileSha256(to).compare(f.sha256, Qt::CaseInsensitive) != 0) {
            if (restore()) {
                removeTree(recent);
                forgetCoreAnswer();
                return fail(QStringLiteral("无法将 %1 安装到位；原有的 Core 已回退。").arg(f.name));
            }
            return fail(QStringLiteral("无法将 %1 安装到位，且原有的 Core 也无法放回：其文件保留在 %2。")
                            .arg(f.name, QDir::toNativeSeparators(recent)));
        }
    }
    forgetCoreAnswer();
    return true;
}

QString UpdateService::writeUpdaterScript(QString* error) const
{
    // Runs after the launcher has exited (it cannot replace the program or the Qt libraries that are
    // loaded), keeps a copy of every file it replaces, starts the new launcher, and only then removes
    // the backup. A failure restores the backup and starts the old launcher again.
    const QString script = join(QDir::tempPath(), QStringLiteral("xsemu-launcher-update.ps1"));
    QSaveFile out(script);
    if (!out.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
        if (error)
            *error = QStringLiteral("无法将更新程序脚本写入 %1。").arg(QDir::toNativeSeparators(script));
        return {};
    }
    const QString text = QStringLiteral(R"([CmdletBinding()]
param([int]$WaitPid, [string]$AppDir, [string]$Stage, [string]$Backup, [string]$Log, [string]$Program)
$ErrorActionPreference = 'Stop'
function Note([string]$What) { "$(Get-Date -Format o) $What" | Add-Content -LiteralPath $Log }
function Restore-Backup {
  if (-not (Test-Path -LiteralPath $Backup)) { return }
  $root = (Resolve-Path -LiteralPath $Backup).Path
  foreach ($f in Get-ChildItem -LiteralPath $root -Recurse -File) {
    $dest = Join-Path $AppDir $f.FullName.Substring($root.Length).TrimStart('\')
    Copy-Item -LiteralPath $f.FullName -Destination $dest -Force
  }
  Note 'the previous launcher files are back'
}
try {
  Note "waiting for the launcher ($WaitPid) to exit"
  $deadline = (Get-Date).AddMinutes(3)
  while ((Get-Process -Id $WaitPid -ErrorAction SilentlyContinue) -and ((Get-Date) -lt $deadline)) { Start-Sleep -Milliseconds 250 }
  if (Get-Process -Id $WaitPid -ErrorAction SilentlyContinue) { throw 'the launcher did not exit' }
  New-Item -ItemType Directory -Force -Path $Backup | Out-Null
  $addedFile = "$Backup.added.txt"
  Remove-Item -LiteralPath $addedFile -Force -ErrorAction SilentlyContinue
  $root = (Resolve-Path -LiteralPath $Stage).Path
  $files = @(Get-ChildItem -LiteralPath $root -Recurse -File)
  Note "replacing $($files.Count) files from $root"
  foreach ($f in $files) {
    # Either separator: the relative path is what decides whether a file is the Core's, and the
    # regex below is what keeps a launcher update from replacing it.
    $rel = $f.FullName.Substring($root.Length).TrimStart('\', '/')
    if ($rel -match '^core[\\/]') { Note "keeping $rel : XSEmu Core replaces it, not a launcher update"; continue }
    $dest = Join-Path $AppDir $rel
    if (Test-Path -LiteralPath $dest) {
      $bak = Join-Path $Backup $rel
      New-Item -ItemType Directory -Force -Path (Split-Path -LiteralPath $bak) | Out-Null
      Copy-Item -LiteralPath $dest -Destination $bak -Force
    } else {
      Add-Content -LiteralPath $addedFile -Value $rel
    }
    New-Item -ItemType Directory -Force -Path (Split-Path -LiteralPath $dest) | Out-Null
    Copy-Item -LiteralPath $f.FullName -Destination $dest -Force
  }
  Note 'files replaced; starting the new launcher'
  $new = Start-Process -FilePath (Join-Path $AppDir $Program) -PassThru
  Start-Sleep -Seconds 8
  if ($null -eq $new -or $new.HasExited) { throw 'the new launcher exited at once' }
  Note "the new launcher ($($new.Id)) is up; removing the backup"
  Remove-Item -LiteralPath $Backup -Recurse -Force -ErrorAction SilentlyContinue
  Remove-Item -LiteralPath $addedFile -Force -ErrorAction SilentlyContinue
  Remove-Item -LiteralPath $Stage -Recurse -Force -ErrorAction SilentlyContinue
  Note 'done'
} catch {
  Note "failed: $($_.Exception.Message); restoring"
  if (Test-Path -LiteralPath $addedFile) {
    # files the update brought that the old launcher does not know: a rollback takes them away again
    foreach ($rel in Get-Content -LiteralPath $addedFile) { Remove-Item -LiteralPath (Join-Path $AppDir $rel) -Force -ErrorAction SilentlyContinue }
    Remove-Item -LiteralPath $addedFile -Force -ErrorAction SilentlyContinue
  }
  Restore-Backup
  Start-Process -FilePath (Join-Path $AppDir $Program)
}
)");
    const bool wrote = out.write(text.toUtf8()) > 0 && out.commit();
    if (!wrote) {
        if (error)
            *error = QStringLiteral("无法将更新程序脚本写入 %1。").arg(QDir::toNativeSeparators(script));
        return {};
    }
    return script;
}

void UpdateService::noteTestLever(const QString& line)
{
    // Beside the settings file, so a test with a data folder of its own keeps the record with it.
    QFile log(QFileInfo(m_settings.fileName()).absolutePath() + QStringLiteral("/update-test.log"));
    if (log.open(QIODevice::WriteOnly | QIODevice::Append | QIODevice::Text))
        log.write(QDateTime::currentDateTime().toString(Qt::ISODate).toUtf8() + ' ' + line.toUtf8() + '\n');
    qWarning("XSEMU_UPDATE_TEST: %s", qUtf8Printable(line));
}

void UpdateService::armTestLever(const QString& lever)
{
    if (lever.isEmpty())
        return;
    if (lever != QLatin1String("install") && lever != QLatin1String("restore")) {
        noteTestLever(QStringLiteral("'%1' 既不是安装也不是还原；未设置任何操作").arg(lever));
        return;
    }
    m_testLever = lever;
    noteTestLever(QStringLiteral("已设置 '%1'").arg(lever));
    if (lever == QLatin1String("restore")) {
        QString error;
        const bool restored = restorePreviousCore(&error);
        noteTestLever(restored ? QStringLiteral("还原：上一个 Core 已恢复")
                               : QStringLiteral("还原失败：%1").arg(error));
        QTimer::singleShot(0, QCoreApplication::instance(), &QCoreApplication::quit);
        return;
    }
    connect(this, &UpdateService::changed, this, &UpdateService::stepTestInstall);
}

void UpdateService::stepTestInstall()
{
    if (m_testLever != QLatin1String("install"))
        return;
    // One failure ends the run for good, whatever a later check finds: a Core failure can be keeping
    // its recovery copy in update/, and the launcher's half deletes that folder.
    if (m_status.state == State::Failed) {
        m_testLever.clear();
        noteTestLever(QStringLiteral("在某一步失败后停止"));
        return;
    }
    // Only the settled "something is available" state moves the sequence on.
    if (m_status.state != State::Available)
        return;
    // The Core first. A launcher update ends with the launcher quitting so its updater script can
    // replace the files, and the Core's half has to be done before that.
    if (m_status.coreUpdate && m_status.coreBundled && !m_testInstalledCore) {
        m_testInstalledCore = true;
        noteTestLever(QStringLiteral("安装：Core，从 %1 到 %2").arg(m_status.installedCore, m_status.release.core.version));
        install(Part::Core);
        return;
    }
    if (m_status.launcherUpdate && !m_testInstalledLauncher) {
        m_testInstalledLauncher = true;
        noteTestLever(QStringLiteral("安装：启动器，从 %1 到 %2").arg(launcherVersion(), m_status.release.launcher.version));
        install(Part::Launcher);
    }
}

void UpdateService::noteEmulatorStarted()
{
    const QString previous = previousCoreDir();
    if (!QFileInfo::exists(previous))
        return;
    removeTree(previous);
    m_status.corePreviousKept = false;
    m_status.message = QStringLiteral("XSEmu Core %1 已启动，因此先前的副本已删除。")
                           .arg(m_status.installedCore.isEmpty() ? QStringLiteral("（版本未知）") : m_status.installedCore);
    emit changed();
}

bool UpdateService::restorePreviousCore(QString* error)
{
    const QString previous = previousCoreDir();
    if (!QFileInfo::exists(previous)) {
        if (error)
            *error = QStringLiteral("没有可回退的先前 XSEmu Core。");
        return false;
    }
    if (!m_gate.isFree()) {
        if (error)
            *error = QStringLiteral("XSEmu 正在运行。请先停止它再回退到先前的 Core。");
        return false;
    }
    if (m_status.busy()) {
        if (error)
            *error = QStringLiteral("更新正在进行。请等待其完成。");
        return false;
    }
    if (const ProcessGate::External other = m_gate.external(); other.busy()) {
        if (error)
            *error = other.reason();
        return false;
    }
    QStringList kept;
    QDirIterator it(previous, QDir::Files, QDirIterator::Subdirectories);
    while (it.hasNext()) {
        const QString from = it.next();
        const QString relative = QDir(previous).relativeFilePath(from);
        const QString to = join(m_coreDir, relative);
        QDir().mkpath(QFileInfo(to).absolutePath());
        QFile::remove(to);
        if (!QFile::copy(from, to)) {
            if (error)
                *error = QStringLiteral("无法将 %1 放回。").arg(QFileInfo(to).fileName());
            return false;
        }
        kept.append(relative);
    }
    // A file the update introduced (the Core's version.json beside an older hand-placed program) says
    // nothing about the Core that is back now.
    if (QFileInfo::exists(join(m_coreDir, QString::fromLatin1(kCoreVersionFile))) && !kept.contains(QString::fromLatin1(kCoreVersionFile)))
        QFile::remove(join(m_coreDir, QString::fromLatin1(kCoreVersionFile)));
    removeTree(previous);
    forgetCoreAnswer();
    refresh();
    m_status.message = QStringLiteral("先前的 XSEmu Core（%1）已恢复。")
                           .arg(m_status.installedCore.isEmpty() ? QStringLiteral("版本未知") : m_status.installedCore);
    emit changed();
    return true;
}

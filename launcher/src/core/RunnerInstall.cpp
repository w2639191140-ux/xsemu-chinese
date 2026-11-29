#include "RunnerInstall.h"

#include "CustomRunner.h"
#include "Paths.h"
#include "ProcessTree.h"
#include "ProgressParsers.h"

#include <QDateTime>
#include <QDir>
#include <QFileInfo>
#include <QJsonDocument>
#include <QJsonObject>
#include <QNetworkAccessManager>
#include <QNetworkReply>
#include <QProcess>
#include <QSaveFile>
#include <QStandardPaths>
#include <QTimer>

namespace {

QString toolchainsDir() { return QDir(Paths::runnersDir()).filePath(QStringLiteral("_toolchains")); }

QString exe(const QString& name)
{
#ifdef Q_OS_WIN
    return name + QStringLiteral(".exe");
#else
    return name;
#endif
}

}

RunnerInstall::RunnerInstall(const RunnerSpec& spec, QObject* parent)
    : QObject(parent)
    , m_spec(spec)
    , m_dir(Paths::runnerDir(spec.id))
    , m_net(new QNetworkAccessManager(this))
    , m_env(QProcessEnvironment::systemEnvironment())
{
    if (spec.custom) {
        QProcessEnvironment build;
        for (const QString& key : {QStringLiteral("PATH"), QStringLiteral("SystemRoot"), QStringLiteral("SystemDrive"), QStringLiteral("ComSpec"),
                                   QStringLiteral("PATHEXT"), QStringLiteral("TEMP"), QStringLiteral("TMP"), QStringLiteral("LOCALAPPDATA"), QStringLiteral("APPDATA"),
                                   QStringLiteral("USERPROFILE"), QStringLiteral("HOME"), QStringLiteral("ProgramData"), QStringLiteral("ProgramFiles"),
                                   QStringLiteral("ProgramFiles(x86)"), QStringLiteral("NUMBER_OF_PROCESSORS"), QStringLiteral("LIB"), QStringLiteral("LIBPATH"),
                                   QStringLiteral("INCLUDE"), QStringLiteral("VCINSTALLDIR"), QStringLiteral("VSINSTALLDIR"), QStringLiteral("WindowsSdkDir"),
                                   QStringLiteral("WindowsSDKVersion")}) {
            if (m_env.contains(key))
                build.insert(key, m_env.value(key));
        }
        build.insert(QStringLiteral("GIT_TERMINAL_PROMPT"), QStringLiteral("0"));
        build.insert(QStringLiteral("GIT_CONFIG_NOSYSTEM"), QStringLiteral("1"));
#ifdef Q_OS_WIN
        build.insert(QStringLiteral("GIT_CONFIG_GLOBAL"), QStringLiteral("NUL"));
#else
        build.insert(QStringLiteral("GIT_CONFIG_GLOBAL"), QStringLiteral("/dev/null"));
#endif
        build.insert(QStringLiteral("GIT_ALLOW_PROTOCOL"), QStringLiteral("https"));
        m_env = build;
    }
    const QString staging = QDir(m_dir).filePath(QStringLiteral("staging"));
    if (spec.install == RunnerSpec::Install::ReleaseAsset) {
        if (spec.assetName.endsWith(QLatin1String(".exe"), Qt::CaseInsensitive)) {
            m_steps << Step{QStringLiteral("正在下载"), [this, staging] {
                                if (!QDir(staging).removeRecursively()) {
                                    fail(QStringLiteral("无法清除 %1 的暂存文件夹。").arg(m_spec.name));
                                    return;
                                }
                                download(m_spec.downloadUrl(), QDir(staging).filePath(m_spec.assetName), m_spec.assetSha256);
                            }};
        } else {
            const QString archive = QDir(m_dir).filePath(QStringLiteral("download/") + spec.assetName);
            m_steps << Step{QStringLiteral("正在下载"), [this, archive] { download(m_spec.downloadUrl(), archive, m_spec.assetSha256); }};
            m_steps << Step{QStringLiteral("解压中"), [this, archive, staging] {
                                QDir(staging).removeRecursively();
                                QDir().mkpath(staging);
                                runProcess(unpackCommand(archive, staging), m_dir, {});
                            }};
        }
        m_steps << Step{QStringLiteral("完成中"), [this, staging] { finishInstall(staging); }};
    } else {
        for (const QString& tool : spec.toolchains) {
            if (tool == QLatin1String("git"))
                m_steps << Step{QStringLiteral("正在检查 Git"), [this] { ensureGit(); }};
            else if (tool == QLatin1String("msvc"))
                m_steps << Step{QStringLiteral("正在检查 C++ 构建工具"), [this] { ensureMsvc(); }};
            else if (tool == QLatin1String("rust"))
                m_steps << Step{QStringLiteral("正在安装 Rust"), [this] { ensureRust(); }};
        }
        const QString src = m_spec.checkoutDir();
        m_steps << Step{QStringLiteral("正在获取源码"), [this, src] {
                            QDir().mkpath(src);
                            if (QFileInfo::exists(QDir(src).filePath(QStringLiteral(".git")))) {
                                next();
                                return;
                            }
                            runProcess({m_git, QStringLiteral("-c"), QStringLiteral("init.defaultBranch=main"), QStringLiteral("init"), QStringLiteral("-q"), QStringLiteral(".")}, src, {});
                        }};
        m_steps << Step{QStringLiteral("正在获取源码"), [this, src] { fetchFrom(src, 0, {}); }};
        if (spec.custom)
            m_steps << Step{QStringLiteral("正在清理源码检出"), [this, src] {
                                runProcess({m_git, QStringLiteral("clean"), QStringLiteral("-ffdx")}, src, {});
                            }};
        m_steps << Step{QStringLiteral("正在获取源码"), [this, src] {
                            runProcess({m_git, QStringLiteral("checkout"), QStringLiteral("-q"), QStringLiteral("--force"), QStringLiteral("--detach"), m_spec.commit}, src, {}, [this, src](bool ok) {
                                if (!ok) {
                                    fail(QStringLiteral("git 无法检出 %1：%2").arg(m_spec.commit.left(7), m_lastLine.left(200)));
                                    return;
                                }
                                if (const QString why = pinMismatch(src, QStringLiteral("HEAD")); !why.isEmpty()) {
                                    fail(QStringLiteral("检出内容不是锁定的源码：%1。").arg(why));
                                    return;
                                }
                                next();
                            });
                        }};
        for (const RunnerSpec::Fetch& fetch : spec.fetches)
            m_steps << Step{QStringLiteral("正在获取源码"), [this, src, fetch] { download(fetch.url, QDir(src).filePath(fetch.to), fetch.sha256); }};
        if (spec.custom)
            m_steps << Step{QStringLiteral("正在构建"), [this] {
                                const QString artifact = QDir(m_spec.targetDir()).filePath(m_spec.artifacts.first().first);
                                if (QFileInfo::exists(artifact) && !QFile::remove(artifact)) {
                                    fail(QStringLiteral("无法清除先前的构建输出。"));
                                    return;
                                }
                                next();
                            }};
        for (const QStringList& cmd : spec.buildSteps)
            m_steps << Step{QStringLiteral("正在构建"), [this, cmd, src] {
                                QDir().mkpath(m_spec.targetDir());
                                m_env.insert(QStringLiteral("CARGO_TARGET_DIR"), QDir::toNativeSeparators(m_spec.targetDir()));
                                runProcess(RunnerSpec::expand(cmd, {{QStringLiteral("targetDir"), m_spec.targetDir()}}), src, QStringLiteral("cargo"));
                            }};
        m_steps << Step{QStringLiteral("完成中"), [this, staging] {
                            QDir(staging).removeRecursively();
                            QDir().mkpath(staging);
                            for (const auto& [built, name] : m_spec.artifacts) {
                                const QString artifact = QDir(m_spec.targetDir()).filePath(built);
                                if (m_spec.custom && !CustomRunner::isWindowsExecutable(artifact)) {
                                    fail(QStringLiteral("构建未在 %1 生成 64 位 Windows 可执行文件。").arg(built));
                                    return;
                                }
                                if (!QFile::copy(artifact, QDir(staging).filePath(name))) {
                                    fail(QStringLiteral("构建已完成，但缺少 %1。").arg(built));
                                    return;
                                }
                            }
                            finishInstall(staging);
                        }};
    }
}

RunnerInstall::~RunnerInstall()
{
    if (m_reply)
        m_reply->abort();
}

QStringList RunnerInstall::unpackCommand(const QString& archive, const QString& intoDir)
{
#ifdef Q_OS_WIN
    const QString tar = QDir(qEnvironmentVariable("SystemRoot", QStringLiteral("C:\\Windows"))).filePath(QStringLiteral("System32/tar.exe"));
    return {QDir::toNativeSeparators(tar), QStringLiteral("-xf"), QDir::toNativeSeparators(archive), QStringLiteral("-C"), QDir::toNativeSeparators(intoDir)};
#else
    if (archive.endsWith(QLatin1String(".zip"), Qt::CaseInsensitive))
        return {QStringLiteral("unzip"), QStringLiteral("-q"), QStringLiteral("-o"), archive, QStringLiteral("-d"), intoDir};
    return {QStringLiteral("tar"), QStringLiteral("-xf"), archive, QStringLiteral("-C"), intoDir};
#endif
}

void RunnerInstall::start()
{
    QDir().mkpath(m_dir);
    m_log.setFileName(logPath(m_spec.id));
    if (m_log.open(QIODevice::WriteOnly | QIODevice::Truncate | QIODevice::Text))
        log(QStringLiteral("%1 %2、%3，进入 %4").arg(m_spec.name, m_spec.pinnedVersion(), QDateTime::currentDateTime().toString(Qt::ISODate), QDir::toNativeSeparators(m_dir)));
    next();
}

QString RunnerInstall::logPath(const QString& id) { return QDir(Paths::runnerDir(id)).filePath(QStringLiteral("install.log")); }
QString RunnerInstall::failurePath(const QString& id) { return QDir(Paths::runnerDir(id)).filePath(QStringLiteral("install-failed.json")); }

void RunnerInstall::log(const QString& line)
{
    if (!m_log.isOpen())
        return;
    m_log.write(line.toUtf8());
    if (!line.endsWith(QLatin1Char('\n')))
        m_log.write("\n");
    m_log.flush();
}

void RunnerInstall::cancel()
{
    if (m_done)
        return;
    m_cancelled = true;
    if (m_reply)
        m_reply->abort();
    if (m_process)
        m_process->killTree();
    fail(QStringLiteral("已取消。"));
}

void RunnerInstall::next()
{
    if (m_done || m_cancelled)
        return;
    ++m_index;
    if (m_index >= m_steps.size()) {
        m_done = true;
        log(QStringLiteral("已在 %2 安装 %1").arg(m_spec.pinnedVersion(), QDir::toNativeSeparators(m_spec.installDir())));
        m_log.close();
        emit finished(true, {});
        return;
    }
    const QDateTime started = m_progress.startedAt.isValid() ? m_progress.startedAt : QDateTime::currentDateTime();
    m_progress = {};
    m_progress.startedAt = started;
    m_progress.step = m_steps[m_index].name;
    const QString& n = m_progress.step;
    m_progress.phase = n == QLatin1String("完成中") ? 2
                       : (n == QLatin1String("解压中") || n == QLatin1String("Building")) ? 1
                                                                                              : 0;
    m_progress.stepIndex = m_index + 1;
    m_progress.stepCount = int(m_steps.size());
    emit progressChanged();
    log(QStringLiteral("== %1（%2 / %3）").arg(m_progress.step).arg(m_progress.stepIndex).arg(m_progress.stepCount));
    m_steps[m_index].run();
}

void RunnerInstall::fail(const QString& error)
{
    if (m_done)
        return;
    m_done = true;
    if (m_process && m_process->state() != QProcess::NotRunning)
        m_process->killTree();
    m_file.close();
    QDir(QDir(m_dir).filePath(QStringLiteral("staging"))).removeRecursively();
    log(QStringLiteral("%1: %2").arg(m_cancelled ? QStringLiteral("安装已取消") : QStringLiteral("安装失败"), error));
    m_log.close();
    // Stopping an install is not a failure: with no record, the runner reads afterwards as it did before
    // (not installed, or installed at the version it has), also after a restart.
    if (!m_cancelled) {
        QSaveFile record(failurePath(m_spec.id));
        if (record.open(QIODevice::WriteOnly)) {
            record.write(QJsonDocument(QJsonObject{{QStringLiteral("error"), error},
                                                   {QStringLiteral("at"), QDateTime::currentDateTimeUtc().toString(Qt::ISODate)}})
                             .toJson());
            record.commit();
        }
    }
    emit finished(false, error);
}

void RunnerInstall::setStep(const QString& detail)
{
    m_progress.detail = detail;
    emit progressChanged();
}

void RunnerInstall::download(const QString& url, const QString& to, const QString& sha256, int attempt)
{
    QDir().mkpath(QFileInfo(to).absolutePath());
    m_file.setFileName(to + QStringLiteral(".part"));
    if (!m_file.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
        fail(QStringLiteral("无法写入 %1：%2").arg(QDir::toNativeSeparators(m_file.fileName()), m_file.errorString()));
        return;
    }
    m_hash.reset();
    log(QStringLiteral("GET %1%2").arg(url, attempt > 0 ? QStringLiteral("（第 %1 次尝试）").arg(attempt + 1) : QString()));
    m_progress.bytes = true;
    setStep(QUrl(url).fileName());
    QNetworkRequest req{QUrl(url)};
    req.setHeader(QNetworkRequest::UserAgentHeader, QStringLiteral("XSEmuLauncher"));
    req.setAttribute(QNetworkRequest::RedirectPolicyAttribute, QNetworkRequest::NoLessSafeRedirectPolicy);
    m_reply = m_net->get(req);
    // the reply the callbacks below belong to: m_reply may be cleared (finished) or replaced before a
    // queued readyRead arrives, and the file is closed by then
    QNetworkReply* const reply = m_reply;
    const auto store = [this](const QByteArray& bytes, bool complete) {
        if (m_file.write(bytes) != bytes.size() || (complete && !m_file.flush())) {
            fail(QStringLiteral("无法写入 %1：%2").arg(QDir::toNativeSeparators(m_file.fileName()), m_file.errorString()));
            return false;
        }
        m_hash.addData(bytes);
        return true;
    };
    connect(reply, &QNetworkReply::readyRead, this, [this, reply, store] {
        if (m_cancelled || m_done)
            return;
        store(reply->readAll(), false);
    });
    connect(reply, &QNetworkReply::downloadProgress, this, [this](qint64 got, qint64 total) {
        if (m_done)
            return;
        m_progress.done = got;
        m_progress.total = total > 0 ? total : -1;
        emit progressChanged();
    });
    connect(reply, &QNetworkReply::finished, this, [this, reply, to, sha256, url, attempt, store] {
        m_reply.clear();
        reply->deleteLater();
        if (m_cancelled || m_done)
            return;
        if (reply->error() != QNetworkReply::NoError) {
            m_file.close();
            const QString why = reply->errorString();
            if (attempt + 1 < kDownloadAttempts) {
                log(QStringLiteral("从 %1 下载失败（%2）；正在重试").arg(url, why));
                QTimer::singleShot(1000 * (attempt + 1), this, [this, url, to, sha256, attempt] {
                    if (!m_cancelled && !m_done)
                        download(url, to, sha256, attempt + 1);
                });
                return;
            }
            fail(QStringLiteral("从 %1 下载失败：%2").arg(QUrl(url).host().isEmpty() ? url : QUrl(url).host(), why));
            return;
        }
        if (!store(reply->readAll(), true))
            return;
        m_file.close();
        const QString got = QString::fromLatin1(m_hash.result().toHex());
        if (!sha256.isEmpty() && got != sha256.toLower()) {
            QFile::remove(m_file.fileName());
            fail(QStringLiteral("下载内容与锁定的 SHA-256 不符（预期 %1，实际 %2），因此已删除。").arg(sha256.left(12), got.left(12)));
            return;
        }
        QFile::remove(to);
        if (!QFile::rename(m_file.fileName(), to)) {
            fail(QStringLiteral("无法将下载内容移动到位。"));
            return;
        }
        next();
    });
}

// git fetch --depth 1 <remote> <pin>; a host that refuses a commit it does not advertise gets its HEAD
// fetched instead. Either way FETCH_HEAD must be the pinned commit with the pinned tree, else the
// next remote is tried.
void RunnerInstall::fetchFrom(const QString& src, int remote, QStringList refused)
{
    const QStringList urls = m_spec.fetchUrls();
    if (remote >= urls.size()) {
        fail(QStringLiteral("没有来源包含 %1 %2：%3").arg(m_spec.name, m_spec.commit.left(7), refused.join(QStringLiteral("; "))));
        return;
    }
    const QString url = urls.at(remote);
    const QStringList fetch = {m_git, QStringLiteral("fetch"), QStringLiteral("--progress"), QStringLiteral("--no-tags"),
                               QStringLiteral("--depth"), QStringLiteral("1"), url};
    const auto check = [this, src, remote, refused, url] {
        const QString why = pinMismatch(src, QStringLiteral("FETCH_HEAD"));
        if (why.isEmpty()) {
            next();
            return;
        }
        log(QStringLiteral("拒绝 %1：%2").arg(url, why));
        fetchFrom(src, remote + 1, refused + QStringList{QStringLiteral("%1 %2").arg(url, why)});
    };
    runProcess(fetch + QStringList{m_spec.commit}, src, QStringLiteral("git"), [this, src, remote, refused, url, fetch, check](bool ok) {
        if (ok) {
            check();
            return;
        }
        log(QStringLiteral("%1 did not give %2; fetching its HEAD to check").arg(url, m_spec.commit.left(7)));
        runProcess(fetch + QStringList{QStringLiteral("HEAD")}, src, QStringLiteral("git"), [this, src, remote, refused, url, check](bool headOk) {
            if (headOk) {
                check();
                return;
            }
            log(QStringLiteral("无法从 %1 获取").arg(url));
            fetchFrom(src, remote + 1, refused + QStringList{QStringLiteral("无法获取 %1").arg(url)});
        });
    });
}

QString RunnerInstall::pinMismatch(const QString& src, const QString& rev)
{
    const auto parse = [this, src](const QString& what) {
        QProcess git;
        git.setWorkingDirectory(src);
        git.setProcessEnvironment(m_env);
        git.start(resolveProgram(m_git, m_env), {QStringLiteral("rev-parse"), QStringLiteral("--verify"), QStringLiteral("-q"), what});
        return git.waitForFinished(30000) && git.exitCode() == 0 ? QString::fromLatin1(git.readAllStandardOutput()).trimmed() : QString();
    };
    const QString commit = parse(rev + QStringLiteral("^{commit}"));
    if (commit != m_spec.commit)
        return QStringLiteral("其提交为 %1，而不是 %2").arg(commit.isEmpty() ? QStringLiteral("none") : commit, m_spec.commit);
    if (m_spec.tree.isEmpty())
        return {};
    const QString tree = parse(rev + QStringLiteral("^{tree}"));
    if (tree != m_spec.tree)
        return QStringLiteral("提交 %1 的树是 %2，而不是 %3").arg(commit.left(7), tree.isEmpty() ? QStringLiteral("none") : tree, m_spec.tree);
    return {};
}

void RunnerInstall::runProcess(const QStringList& command, const QString& workDir, const QString& parser, std::function<void(bool)> then)
{
    m_process = new ProcessTree(this);
    m_process->setWorkingDirectory(workDir);
    m_process->setProcessEnvironment(m_env);
    m_process->setProcessChannelMode(QProcess::MergedChannels);
    m_progress.bytes = false;
    connect(m_process, &QProcess::readyReadStandardOutput, this, [this, parser] {
        // git and cargo redraw progress with \r; treat it as a line end
        const QString text = QString::fromUtf8(m_process->readAllStandardOutput()).replace(QLatin1Char('\r'), QLatin1Char('\n'));
        log(text);
        for (const QString& raw : text.split(QLatin1Char('\n'), Qt::SkipEmptyParts)) {
            const QString line = raw.trimmed();
            if (line.isEmpty())
                continue;
            m_lastLine = line;
            if (!parser.isEmpty()) {
                if (const auto u = ProgressParsers::parse(parser, line)) {
                    if (u->phase == QLatin1String("Compiling") && u->total < 0)
                        m_progress.done = qMax<qint64>(0, m_progress.done) + 1; // crates compiled so far
                    if (u->total > 0) {
                        m_progress.done = u->done;
                        m_progress.total = u->total;
                    }
                    if (!u->detail.isEmpty())
                        m_progress.detail = u->detail;
                    else if (!u->phase.isEmpty())
                        m_progress.detail = u->phase;
                    emit progressChanged();
                    continue;
                }
            }
            setStep(line.left(120));
        }
    });
    connect(m_process, &QProcess::errorOccurred, this, [this, command, workDir](QProcess::ProcessError e) {
        if (e == QProcess::FailedToStart)
            fail(QStringLiteral("无法在 %2 中启动 %1：%3").arg(command.join(QLatin1Char(' ')), QDir::toNativeSeparators(workDir), m_process->errorString()));
    });
    connect(m_process, &QProcess::finished, this, [this, command, then](int code, QProcess::ExitStatus status) {
        m_process->deleteLater();
        if (m_cancelled || m_done)
            return;
        log(QStringLiteral("退出代码 %1").arg(code));
        if (then) {
            then(status == QProcess::NormalExit && code == 0);
            return;
        }
        if (status != QProcess::NormalExit || code != 0) {
            fail(QStringLiteral("%1 以退出代码 %2%3 停止").arg(QFileInfo(command.value(0)).fileName()).arg(code)
                     .arg(m_lastLine.isEmpty() ? QStringLiteral(".") : QStringLiteral(": ") + m_lastLine.left(200)));
            return;
        }
        next();
    });
    log(QStringLiteral("$ %1  （位于 %2）").arg(command.join(QLatin1Char(' ')), QDir::toNativeSeparators(workDir)));
    m_process->startTree(resolveProgram(command.value(0), m_env), command.mid(1));
}

QString RunnerInstall::resolveProgram(const QString& program, const QProcessEnvironment& env)
{
    if (program.isEmpty() || program.contains(QLatin1Char('/')) || program.contains(QLatin1Char('\\')))
        return program;
    const QStringList path = env.value(QStringLiteral("PATH")).split(QDir::listSeparator(), Qt::SkipEmptyParts);
    const QString found = QStandardPaths::findExecutable(program, path);
    return found.isEmpty() ? program : found;
}

void RunnerInstall::ensureGit()
{
    m_git = QStandardPaths::findExecutable(QStringLiteral("git"));
    if (!m_git.isEmpty()) {
        next();
        return;
    }
#ifdef Q_OS_WIN
    const QString winget = QStandardPaths::findExecutable(QStringLiteral("winget"));
    if (!winget.isEmpty()) {
        m_steps.insert(m_index + 1, Step{QStringLiteral("正在检查 Git"), [this] {
                                            const QString programs = qEnvironmentVariable("ProgramFiles", QStringLiteral("C:/Program Files"));
                                            m_git = QDir(programs).filePath(QStringLiteral("Git/cmd/git.exe"));
                                            if (QFileInfo::exists(m_git))
                                                next();
                                            else
                                                fail(QStringLiteral("Git 已安装但找不到；请重启启动器后重试。"));
                                        }});
        setStep(QStringLiteral("正在使用 winget 安装 Git"));
        runProcess({winget, QStringLiteral("install"), QStringLiteral("--id"), QStringLiteral("Git.Git"), QStringLiteral("-e"), QStringLiteral("--silent"),
                    QStringLiteral("--accept-package-agreements"), QStringLiteral("--accept-source-agreements")},
                   m_dir, {});
        return;
    }
#endif
    fail(QStringLiteral("%1 由源码构建，需要 Git。请安装 Git 后重试。").arg(m_spec.name));
}

void RunnerInstall::ensureMsvc()
{
#ifdef Q_OS_WIN
    const QString programsX86 = qEnvironmentVariable("ProgramFiles(x86)", QStringLiteral("C:/Program Files (x86)"));
    const QString vswhere = QDir(programsX86).filePath(QStringLiteral("Microsoft Visual Studio/Installer/vswhere.exe"));
    auto installed = [vswhere] {
        if (!QFileInfo::exists(vswhere))
            return false;
        QProcess p;
        p.start(vswhere, {QStringLiteral("-products"), QStringLiteral("*"), QStringLiteral("-requires"),
                          QStringLiteral("Microsoft.VisualStudio.Component.VC.Tools.x86.x64"), QStringLiteral("-property"), QStringLiteral("installationPath")});
        return p.waitForFinished(15000) && !p.readAllStandardOutput().trimmed().isEmpty();
    };
    if (installed()) {
        next();
        return;
    }
    const QString winget = QStandardPaths::findExecutable(QStringLiteral("winget"));
    if (winget.isEmpty()) {
        fail(QStringLiteral("%1 需要 Visual Studio C++ 构建工具。请从 Visual Studio Build Tools 安装“使用 C++ 的桌面开发”，然后重试。").arg(m_spec.name));
        return;
    }
    // Windows may ask once for permission to install them
    setStep(QStringLiteral("正在安装 Visual Studio C++ 构建工具（Windows 可能会请求权限）"));
    runProcess({winget, QStringLiteral("install"), QStringLiteral("--id"), QStringLiteral("Microsoft.VisualStudio.2022.BuildTools"), QStringLiteral("-e"), QStringLiteral("--silent"),
                QStringLiteral("--accept-package-agreements"), QStringLiteral("--accept-source-agreements"), QStringLiteral("--override"),
                QStringLiteral("--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended")},
               m_dir, {});
#else
    next();
#endif
}

void RunnerInstall::ensureRust()
{
    const QString home = toolchainsDir();
    const QString cargoHome = QDir(home).filePath(QStringLiteral("cargo"));
    const QString bin = QDir(cargoHome).filePath(QStringLiteral("bin"));
    const bool haveManagedCargo = QFileInfo::exists(QDir(bin).filePath(exe(QStringLiteral("cargo"))));
    const bool haveSystemCargo = !QStandardPaths::findExecutable(QStringLiteral("cargo")).isEmpty();
    if (m_spec.custom && !haveManagedCargo && haveSystemCargo) {
        m_env.insert(QStringLiteral("CARGO_HOME"), QDir::toNativeSeparators(QDir(m_dir).filePath(QStringLiteral("cargo-home"))));
        next();
        return;
    }
    m_env.insert(QStringLiteral("CARGO_HOME"), QDir::toNativeSeparators(cargoHome));
    m_env.insert(QStringLiteral("RUSTUP_HOME"), QDir::toNativeSeparators(QDir(home).filePath(QStringLiteral("rustup"))));
    m_env.insert(QStringLiteral("PATH"), QDir::toNativeSeparators(bin) + QDir::listSeparator() + m_env.value(QStringLiteral("PATH")));
    if (haveManagedCargo || haveSystemCargo) {
        next();
        return;
    }
#ifdef Q_OS_WIN
    const QString triple = QStringLiteral("x86_64-pc-windows-msvc");
#else
    const QString triple = QStringLiteral("x86_64-unknown-linux-gnu");
#endif
    const QString url = QStringLiteral("https://static.rust-lang.org/rustup/dist/%1/%2").arg(triple, exe(QStringLiteral("rustup-init")));
    const QString to = QDir(home).filePath(exe(QStringLiteral("rustup-init")));
    // rustup publishes the SHA-256 of rustup-init next to it
    QNetworkReply* sum = m_net->get(QNetworkRequest(QUrl(url + QStringLiteral(".sha256"))));
    connect(sum, &QNetworkReply::finished, this, [this, sum, url, to] {
        sum->deleteLater();
        if (m_cancelled || m_done)
            return;
        const QString sha = QString::fromLatin1(sum->readAll()).section(QLatin1Char(' '), 0, 0).trimmed();
        if (sum->error() != QNetworkReply::NoError || sha.size() != 64) {
            fail(QStringLiteral("无法读取 Rust 安装程序的校验和：%1").arg(sum->errorString()));
            return;
        }
        // run rustup-init once the download is in place: insert it as the next step
        m_steps.insert(m_index + 1, Step{QStringLiteral("正在安装 Rust"), [this, to] {
                                            QFile::setPermissions(to, QFile::permissions(to) | QFile::ExeOwner);
                                            runProcess({to, QStringLiteral("-y"), QStringLiteral("--no-modify-path"), QStringLiteral("--profile"), QStringLiteral("minimal"),
                                                        QStringLiteral("--default-toolchain"), QStringLiteral("stable")},
                                                       toolchainsDir(), {});
                                        }});
        download(url, to, sha);
    });
}

void RunnerInstall::finishInstall(const QString& stagingDir)
{
    const QString app = m_spec.installDir();
    QString executable = m_spec.executable;
    QString root = stagingDir;
    if (!executable.isEmpty() && !QFileInfo::exists(QDir(stagingDir).filePath(executable))) {
        // a release zip often wraps everything in one top-level folder: look one level down
        const QStringList subdirs = QDir(stagingDir).entryList(QDir::Dirs | QDir::NoDotAndDotDot);
        if (subdirs.size() == 1 && QFileInfo::exists(QDir(stagingDir).filePath(subdirs.first() + QLatin1Char('/') + executable))) {
            root = QDir(stagingDir).filePath(subdirs.first());
            executable = subdirs.first() + QLatin1Char('/') + executable;
        } else {
            fail(QStringLiteral("%1 已解压，但其中没有 %2。").arg(m_spec.name, executable));
            return;
        }
    }
    for (const auto& [file, sha] : m_spec.fileSha256) {
        QFile f(QDir(root).filePath(file));
        QCryptographicHash h(QCryptographicHash::Sha256);
        if (!f.open(QIODevice::ReadOnly) || !h.addData(&f) || QString::fromLatin1(h.result().toHex()) != sha) {
            fail(QStringLiteral("下载中的 %1 与锁定的 SHA-256 不符，因此未安装。").arg(file));
            return;
        }
    }
    for (const auto& [from, to] : m_spec.copyFiles) {
        const QString dst = QDir(root).filePath(to);
        QFile::remove(dst);
        if (!QFile::copy(QDir(root).filePath(from), dst)) {
            fail(QStringLiteral("无法将 %1 复制到 %3 中的 %2。").arg(from, to, m_spec.name));
            return;
        }
    }
    const QString old = app + QStringLiteral(".old");
    QDir(old).removeRecursively();
    if (QFileInfo::exists(app) && !QDir().rename(app, old)) {
        fail(QStringLiteral("已安装的 %1 正在使用；请停止后重试。").arg(m_spec.name));
        return;
    }
    if (!QDir().rename(stagingDir, app)) {
        QDir().rename(old, app);
        fail(QStringLiteral("无法将 %1 移动到位。").arg(m_spec.name));
        return;
    }
    QDir(old).removeRecursively();
    QFile::setPermissions(QDir(app).filePath(executable), QFile::permissions(QDir(app).filePath(executable)) | QFile::ExeOwner);
    // the install record is what makes the runner Installed: a copy without one is not installed
    QSaveFile f(QDir(m_dir).filePath(QStringLiteral("runner.json")));
    const bool recorded = f.open(QIODevice::WriteOnly)
                          && f.write(QJsonDocument(QJsonObject{{QStringLiteral("id"), m_spec.id},
                                                               {QStringLiteral("version"), m_spec.pinnedVersion()},
                                                               {QStringLiteral("executable"), executable},
                                                               {QStringLiteral("installedAt"), QDateTime::currentDateTimeUtc().toString(Qt::ISODate)}})
                                         .toJson())
                                 > 0
                          && f.commit();
    if (!recorded) {
        fail(QStringLiteral("%1 已构建，但无法写入其安装记录 %2：%3").arg(m_spec.name, QDir::toNativeSeparators(f.fileName()), f.errorString()));
        return;
    }
    QFile::remove(failurePath(m_spec.id));
    QDir(QDir(m_dir).filePath(QStringLiteral("download"))).removeRecursively();
    next();
}

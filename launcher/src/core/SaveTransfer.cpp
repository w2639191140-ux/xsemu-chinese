#include "SaveTransfer.h"

#include "AppSettings.h"
#include "LaunchConfig.h"
#include "Paths.h"
#include "Runner.h"
#include "SaveArchive.h"

#include <QCryptographicHash>
#include <QDir>
#include <QFileInfo>
#include <QUuid>

namespace {

QString backupFolder(const SaveTransfer::Target& target, const QString& launcherData)
{
    QString root = QDir::cleanPath(target.root);
#ifdef Q_OS_WIN
    root = root.toCaseFolded();
#endif
    const QString profile = QString::fromLatin1(QCryptographicHash::hash(root.toUtf8(), QCryptographicHash::Sha256).toHex());
    return QDir(launcherData).filePath(QStringLiteral("save-backups/%1/%2").arg(target.runner, profile));
}

bool cleanParents(const QString& path)
{
    QString cursor = QDir(path).absolutePath();
    while (true) {
        const QFileInfo info(cursor);
        if (info.isSymLink() || info.isJunction() || (info.exists() && !info.isDir()))
            return false;
        if (QDir(cursor).isRoot())
            return true;
        const QString parent = info.absolutePath();
        if (parent == cursor)
            return false;
        cursor = parent;
    }
}

bool fail(QString* error, const QString& reason)
{
    if (error)
        *error = reason;
    return false;
}

}

const QString& SaveTransfer::titleId()
{
    static const QString id = QStringLiteral("RockstarGamesInc.28872443D20A7");
    return id;
}

QList<SaveTransfer::Target> SaveTransfer::targets(const AppSettings& settings)
{
    const QString scid = QStringLiteral("00000000-0000-0000-0000-00007952987a");
    const auto env = LaunchConfig::runEnvironment(QProcessEnvironment::systemEnvironment(), settings, titleId());
    const QString configured = QDir::fromNativeSeparators(env.value(QStringLiteral("XCL_DATA_ROOT")));
    const QString coreData = configured.isEmpty() ? Paths::dataRoot()
        : QDir(QFileInfo(settings.emulatorPath()).absolutePath()).absoluteFilePath(configured);
    QList<Target> result;
    for (const RunnerSpec& spec : Runners::curated()) {
        if (spec.isBuiltIn()) {
            result.append(Target{spec.id, QDir(coreData).filePath(titleId() + QStringLiteral("/gamesave/") + scid), SaveStore::Format::Core});
            continue;
        }
        const auto tokens = spec.tokens({}, {}, titleId(), QStringLiteral("lockhart"), 0);
        const QString victoryData = QDir::fromNativeSeparators(spec.processEnvironment(tokens, settings.runnerOptions(spec.id), false)
                                                                   .value(QStringLiteral("VICTORY_DATA_DIR")));
        const bool victory = spec.id == QLatin1String("kelvaroq") || spec.id == QLatin1String("victory-dexnom")
                             || spec.id == QLatin1String("victory-7900xtx") || spec.id == QLatin1String("victory-nvidia")
                             || spec.id == QLatin1String("coolfox") || spec.id == QLatin1String("percyscarlett");
        if (victory && QDir::isAbsolutePath(victoryData))
            result.append(Target{spec.id, QDir(victoryData).filePath(QStringLiteral("7952987A/saves/0009000000000001/") + scid), SaveStore::Format::Victory});
        else
            result.append(Target{spec.id, {}, std::nullopt});
    }
    return result;
}

QList<SaveTransfer::Backup> SaveTransfer::backups(const Target& target, const QString& launcherData)
{
    if (!target.format)
        return {};
    const QDir folder(backupFolder(target, launcherData));
    if (!cleanParents(folder.path()))
        return {};
    QList<Backup> result;
    for (const QFileInfo& file : folder.entryInfoList({QStringLiteral("*.zip")}, QDir::Files | QDir::NoSymLinks, QDir::Time)) {
        if (file.isFile() && !file.isJunction()) {
            const QString slot = QString::fromUtf8(QByteArray::fromBase64(file.completeBaseName().mid(37).toLatin1(), QByteArray::Base64UrlEncoding));
            result.append(Backup{file.absoluteFilePath(), file.lastModified(), slot});
        }
    }
    return result;
}

bool SaveTransfer::install(const Target& target, const Saves::Snapshot& snapshot, const QString& launcherData,
                           const Saves::Progress& progress, QString* error)
{
    if (!target.format)
        return fail(error, QStringLiteral("此运行器没有经过验证的 GTA VI 存档格式。"));
    if (SaveStore::exists(target.root, *target.format, snapshot.name)) {
        const auto old = SaveStore::read(target.root, *target.format, snapshot.name, error);
        if (!old)
            return false;
        const QString folder = backupFolder(target, launcherData);
        if (!cleanParents(folder) || !QDir().mkpath(folder))
            return fail(error, QStringLiteral("无法创建安全的备份文件夹。目标存档未更改。"));
        const QString slot = QString::fromLatin1(old->name.left(40).toUtf8().toBase64(QByteArray::Base64UrlEncoding | QByteArray::OmitTrailingEquals));
        const QString path = QDir(folder).filePath(QUuid::createUuid().toString(QUuid::WithoutBraces) + QLatin1Char('_') + slot + QStringLiteral(".zip"));
        if (!SaveArchive::write(path, {target.runner, {}, *old}, progress, error))
            return false;
        const auto verified = SaveArchive::read(path, {}, error);
        if (!verified || verified->sourceRunner != target.runner || verified->snapshot.name != old->name
            || verified->snapshot.display != old->display || verified->snapshot.blobs != old->blobs)
            return fail(error, QStringLiteral("无法验证备份。目标存档未更改。"));
    }
    return SaveStore::write(target.root, *target.format, snapshot, error);
}

bool SaveTransfer::restore(const Target& target, const Backup& backup, const QString& launcherData,
                           const Saves::Progress& progress, QString* error)
{
    const QString folder = QDir(backupFolder(target, launcherData)).absolutePath();
    const QFileInfo file(backup.path);
    if (!target.format || file.absolutePath() != folder || !cleanParents(folder) || !file.isFile()
        || file.isSymLink() || file.isJunction() || file.suffix() != QLatin1String("zip"))
        return fail(error, QStringLiteral("这不是所选运行器和存档文件夹的备份。"));
    const auto package = SaveArchive::read(backup.path, progress, error);
    if (!package)
        return false;
    if (package->sourceRunner != target.runner)
        return fail(error, QStringLiteral("此备份属于其他运行器。"));
    return install(target, package->snapshot, launcherData, {}, error);
}

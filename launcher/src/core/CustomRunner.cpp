#include "CustomRunner.h"

#include <QCryptographicHash>
#include <QFile>
#include <QFileInfo>
#include <QJsonArray>
#include <QRegularExpression>
#include <QSet>
#include <QtEndian>

namespace CustomRunner {

QString githubRepo(const QString& url)
{
    static const QRegularExpression github(QStringLiteral(R"(\Ahttps://github\.com/([a-z0-9][a-z0-9-]{0,38})/([a-z0-9_][a-z0-9_.-]{0,99})/?\z)"),
                                          QRegularExpression::CaseInsensitiveOption);
    const auto match = github.match(url.trimmed());
    if (!match.hasMatch())
        return {};
    QString name = match.captured(2);
    if (name.endsWith(QLatin1String(".git"), Qt::CaseInsensitive))
        name.chop(4);
    return match.captured(1) + QLatin1Char('/') + name;
}

bool matchesVictory(const QJsonObject& tree, bool* needsTables)
{
    if (tree.value(QStringLiteral("truncated")).toBool())
        return false;
    static const QString tables = QStringLiteral("crates/victory-formats/src/bcpack-tables.bin");
    QSet<QString> required = {QStringLiteral("Cargo.toml"), QStringLiteral("Cargo.lock"), QStringLiteral("apps/victory/Cargo.toml"),
                              QStringLiteral("apps/victory/src/main.rs"), QStringLiteral("crates/victory-formats/Cargo.toml")};
    *needsTables = true;
    for (const QJsonValue& item : tree.value(QStringLiteral("tree")).toArray()) {
        const QJsonObject file = item.toObject();
        const QString path = file.value(QStringLiteral("path")).toString();
        const QString mode = file.value(QStringLiteral("mode")).toString();
        const bool regular = mode == QLatin1String("100644") || mode == QLatin1String("100755");
        if (path == tables) {
            if (!regular)
                return false;
            *needsTables = false;
        }
        if (regular)
            required.remove(path);
    }
    return required.isEmpty();
}

std::optional<RunnerSpec> victory(const QString& repo, const QJsonObject& source)
{
    const QString commit = source.value(QStringLiteral("commit")).toString();
    const QString tree = source.value(QStringLiteral("tree")).toString();
    static const QRegularExpression sha(QStringLiteral(R"(\A[0-9a-f]{40}\z)"));
    if (githubRepo(QStringLiteral("https://github.com/") + repo) != repo || !sha.match(commit).hasMatch() || !sha.match(tree).hasMatch()
        || !source.value(QStringLiteral("needsTables")).isBool())
        return std::nullopt;

    RunnerSpec spec;
    spec.id = QStringLiteral("custom-") + QString::fromLatin1(QCryptographicHash::hash(repo.toLower().toUtf8(), QCryptographicHash::Sha256).toHex().left(20));
    spec.name = repo.section(QLatin1Char('/'), 1).left(38);
    spec.repo = repo;
    spec.badge = QStringLiteral("自定义");
    spec.summary = QStringLiteral("用户添加的兼容 VIctory 的源码构建。");
    spec.custom = true;
    spec.windowsOnly = true;
    spec.install = RunnerSpec::Install::BuildFromSource;
    spec.commit = commit;
    spec.tree = tree;
    spec.toolchains = {QStringLiteral("git"), QStringLiteral("msvc"), QStringLiteral("rust")};
    if (source.value(QStringLiteral("needsTables")).toBool()) {
        spec.fetches = {{QStringLiteral("https://raw.githubusercontent.com/Marvisak/VIctory/2849477415a46f5a079c85cf3e64a3dff32f713c/crates/victory-formats/src/bcpack-tables.bin"),
                         QStringLiteral("1f1d4760419202bb5672f0c428ce51e456b5d08fbaec8f371d043fd94e01c36b"), QStringLiteral("crates/victory-formats/src/bcpack-tables.bin")}};
    }
    spec.buildSteps = {{QStringLiteral("cargo"), QStringLiteral("build"), QStringLiteral("--locked"), QStringLiteral("--release"), QStringLiteral("--target"),
                        QStringLiteral("x86_64-pc-windows-msvc"), QStringLiteral("--target-dir"), QStringLiteral("{targetDir}"),
                        QStringLiteral("-p"), QStringLiteral("victory"), QStringLiteral("--bin"), QStringLiteral("victory")}};
    spec.executable = QStringLiteral("victory.exe");
    spec.artifacts = {{QStringLiteral("x86_64-pc-windows-msvc/release/victory.exe"), spec.executable}};
    spec.launchArgs = {QStringLiteral("run"), QStringLiteral("{gameExe}"), QStringLiteral("--execute"), QStringLiteral("--console"), QStringLiteral("{console}")};
    spec.cacheDir = QStringLiteral("{runnerDir}/cache");
    spec.environment = {{QStringLiteral("VICTORY_CONFIG"), QStringLiteral("{runnerDir}/data/victory.toml")},
                        {QStringLiteral("VICTORY_CACHE_DIR"), spec.cacheDir},
                        {QStringLiteral("VICTORY_DATA_DIR"), QStringLiteral("{runnerDir}/data")}};
    spec.configFile = spec.environment.first().second;
    spec.configPaths = {{QStringLiteral("game_dir"), QStringLiteral("{gameDir}"), false},
                        {QStringLiteral("cache_dir"), spec.cacheDir, true},
                        {QStringLiteral("data_dir"), QStringLiteral("{runnerDir}/data"), true}};
    spec.clearEnvironment = {QStringLiteral("VICTORY_KEYS")};
    return spec;
}

bool isWindowsExecutable(const QString& path)
{
    const QFileInfo info(path);
    QFile f(path);
    if (!info.isFile() || info.isSymLink() || !f.open(QIODevice::ReadOnly))
        return false;
    const QByteArray dos = f.read(64);
    if (dos.size() != 64 || !dos.startsWith("MZ"))
        return false;
    const quint32 offset = qFromLittleEndian<quint32>(dos.constData() + 60);
    if (offset < 64 || !f.seek(offset))
        return false;
    const QByteArray pe = f.read(26);
    if (pe.size() != 26 || !pe.startsWith(QByteArray("PE\0\0\x64\x86", 6)))
        return false;
    const quint16 flags = qFromLittleEndian<quint16>(pe.constData() + 22);
    return (flags & 2) != 0 && (flags & 0x2000) == 0 && qFromLittleEndian<quint16>(pe.constData() + 24) == 0x20b;
}

}

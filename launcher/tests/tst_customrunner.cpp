#include "app/Services.h"
#include "core/CustomRunner.h"
#include "core/DevFixtures.h"
#include "core/RunnerInstall.h"
#include "pages/FirstLaunchPage.h"
#include "pages/GameDetailsPage.h"
#include "pages/RunnersPage.h"
#include "pages/RunsWithPicker.h"
#include "pages/WarmupPage.h"
#include "theme/Theme.h"
#include "widgets/Button.h"
#include "widgets/Dialog.h"
#include "widgets/Text.h"

#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QJsonArray>
#include <QLineEdit>
#include <QRadioButton>
#include <QScopeGuard>
#include <QSignalSpy>
#include <QStandardPaths>
#include <QTemporaryDir>
#include <QTest>

#include <utility>

namespace {

QJsonObject source()
{
    return {{QStringLiteral("commit"), QString(40, QLatin1Char('a'))},
            {QStringLiteral("tree"), QString(40, QLatin1Char('b'))}, {QStringLiteral("needsTables"), true}};
}

QJsonObject entry(const QString& path, const QString& mode = QStringLiteral("100644"))
{
    return {{QStringLiteral("path"), path}, {QStringLiteral("mode"), mode}};
}

}

class TestCustomRunner : public QObject {
    Q_OBJECT

private slots:
    void onlyAcceptsGitHubRepositoryUrls();
    void detectsCompatibleLayoutAndOptionalTables();
    void pinSurvivesRestartWithoutChangingRecommendations();
    void launchCommandUsesSelectedConsole();
    void rejectsNonWindowsBuildOutput();
    void buildsPinnedSourceAndPublishesTheExe();
    void opensImportAndChecksInputWithoutStartingBuild();
    void addingRunnerUpdatesAllSurfacesAndSurvivesRestart();
};

void TestCustomRunner::onlyAcceptsGitHubRepositoryUrls()
{
    QCOMPARE(CustomRunner::githubRepo(QStringLiteral(" HTTPS://GitHub.com/DexNom/VIctory.git/ ")), QStringLiteral("DexNom/VIctory"));
    for (const QString& url : {QStringLiteral("http://github.com/o/r"), QStringLiteral("https://github.com.evil.example/o/r"),
                               QStringLiteral("https://person@github.com/o/r"), QStringLiteral("https://github.com/o/r?tag=main"),
                               QStringLiteral("https://github.com/o/r/tree/main"), QStringLiteral("https://github.com/o/../r"),
                               QStringLiteral("https://github.com/o/%72"), QStringLiteral("https://github.com/o/r#head")})
        QVERIFY(CustomRunner::githubRepo(url).isEmpty());
}

void TestCustomRunner::detectsCompatibleLayoutAndOptionalTables()
{
    QJsonArray files{entry(QStringLiteral("Cargo.toml")), entry(QStringLiteral("Cargo.lock")),
                     entry(QStringLiteral("apps/victory/Cargo.toml")), entry(QStringLiteral("apps/victory/src/main.rs")),
                     entry(QStringLiteral("crates/victory-formats/Cargo.toml"))};
    const QString tables = QStringLiteral("crates/victory-formats/src/bcpack-tables.bin");
    bool needsTables = false;
    QVERIFY(CustomRunner::matchesVictory({{QStringLiteral("tree"), files}}, &needsTables));
    QVERIFY(needsTables);
    files.append(entry(tables));
    QVERIFY(CustomRunner::matchesVictory({{QStringLiteral("tree"), files}}, &needsTables));
    QVERIFY(!needsTables);
    QVERIFY(!CustomRunner::matchesVictory({{QStringLiteral("tree"), files}, {QStringLiteral("truncated"), true}}, &needsTables));
    files.replace(5, entry(tables, QStringLiteral("120000")));
    QVERIFY(!CustomRunner::matchesVictory({{QStringLiteral("tree"), files}}, &needsTables));
    files.removeLast();
    files.removeAt(1);
    QVERIFY(!CustomRunner::matchesVictory({{QStringLiteral("tree"), files}}, &needsTables));
}

void TestCustomRunner::pinSurvivesRestartWithoutChangingRecommendations()
{
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    const auto spec = CustomRunner::victory(QStringLiteral("dexnom/victory"), source());
    QVERIFY(spec);
    QVERIFY(spec->custom);
    QCOMPARE(spec->commit.size(), 40);
    QCOMPARE(spec->pinnedVersion(), spec->commit);
    QCOMPARE(spec->artifacts.first().second, QStringLiteral("victory.exe"));
    QCOMPARE(spec->fetches.size(), 1);
    QVERIFY(!spec->supportsPrecache());
    QVERIFY(!CustomRunner::victory(QStringLiteral("../victory"), source()));
    QVERIFY(!CustomRunner::victory(QStringLiteral("dexnom/victory"), {{QStringLiteral("commit"), QStringLiteral("main")}}));
    const QString ini = dir.filePath(QStringLiteral("settings.ini"));
    {
        AppSettings settings(ini);
        settings.setCustomRunner(spec->repo, source().toVariantMap());
        settings.setCustomRunner(QStringLiteral("invalid"), source().toVariantMap());
    }
    AppSettings restored(ini);
    RunnerManager manager;
    manager.setSettings(&restored);
    QCOMPARE(manager.specs().size(), Runners::curated().size() + 1);
    QVERIFY(manager.spec(spec->id));
    QCOMPARE(manager.spec(spec->id)->tree, spec->tree);
    QVERIFY(!Runners::find(spec->id));
    QCOMPARE(manager.spec(spec->id)->recommendFor, RunnerSpec::Vendor::Any);
}

void TestCustomRunner::launchCommandUsesSelectedConsole()
{
    const auto spec = CustomRunner::victory(QStringLiteral("fixture/victory"), source());
    QVERIFY(spec);
    for (const auto& [device, console] : {std::pair("lockhart", "series-s"), std::pair("anaconda", "series-x")}) {
        const QStringList args = RunnerSpec::expand(spec->launchArgs, spec->tokens({}, QStringLiteral("game.exe"), {}, QString::fromLatin1(device), 0));
        const qsizetype flag = args.indexOf(QStringLiteral("--console"));
        QVERIFY(flag >= 0);
        QCOMPARE(args.value(flag + 1), QString::fromLatin1(console));
    }
}

void TestCustomRunner::rejectsNonWindowsBuildOutput()
{
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    const QString path = dir.filePath(QStringLiteral("victory.exe"));
    QVERIFY(!CustomRunner::isWindowsExecutable(path));
    QByteArray bytes(90, '\0');
    bytes.replace(0, 2, "MZ");
    bytes[60] = 64;
    bytes.replace(64, 6, QByteArray("PE\0\0\x64\x86", 6));
    bytes[86] = 2;
    bytes[88] = 0x0b;
    bytes[89] = 2;
    const auto write = [&path, &bytes] {
        QFile file(path);
        return file.open(QIODevice::WriteOnly | QIODevice::Truncate) && file.write(bytes) == bytes.size();
    };
    QVERIFY(write());
    QVERIFY(CustomRunner::isWindowsExecutable(path));
    bytes[87] = 0x20;
    QVERIFY(write());
    QVERIFY(!CustomRunner::isWindowsExecutable(path));
    bytes[87] = 0;
    bytes[68] = 0;
    QVERIFY(write());
    QVERIFY(!CustomRunner::isWindowsExecutable(path));
}

void TestCustomRunner::opensImportAndChecksInputWithoutStartingBuild()
{
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    QStandardPaths::setTestModeEnabled(true);
    qputenv("XSEMU_LAUNCHER_DATA", dir.filePath(QStringLiteral("launcher")).toUtf8());
    qputenv("XSEMU_RUNNERS_DIR", dir.filePath(QStringLiteral("runners")).toUtf8());
    qputenv("XCL_DATA_ROOT", dir.filePath(QStringLiteral("core")).toUtf8());
    qputenv("XCL_DXIL_CACHE", dir.filePath(QStringLiteral("cache")).toUtf8());
    Theme::instance().install(*qApp);
    Services services;
    QSignalSpy changed(&services.runners, &RunnerManager::catalogChanged);
    RunnersPage page(services);
    page.resize(1280, 720);
    page.show();
    auto* add = page.findChild<Button*>(QStringLiteral("addCustomRunner"));
    QVERIFY(add && add->isVisible());
    add->click();
    auto* dialog = page.findChild<Dialog*>(QStringLiteral("customRunnerDialog"));
    QVERIFY(dialog && dialog->isVisible());
    auto* input = dialog->findChild<QLineEdit*>(QStringLiteral("customRunnerUrl"));
    auto* action = dialog->findChild<Button*>(QStringLiteral("customRunnerAction"));
    auto* status = dialog->findChild<Label*>(QStringLiteral("customRunnerStatus"));
    QVERIFY(input && action && status);
    QVERIFY(!action->isEnabled());
    input->setText(QStringLiteral("https://example.org/not/github"));
    action->click();
    QVERIFY(status->text().contains(QStringLiteral("Use a repository URL")));
    QVERIFY(changed.isEmpty());
    QVERIFY(services.runners.busyId().isEmpty());
}

void TestCustomRunner::buildsPinnedSourceAndPublishesTheExe()
{
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    const QByteArray oldPath = qgetenv("PATH");
    const QByteArray oldRunners = qgetenv("XSEMU_RUNNERS_DIR");
    const auto restore = qScopeGuard([&] {
        qputenv("PATH", oldPath);
        if (oldRunners.isNull())
            qunsetenv("XSEMU_RUNNERS_DIR");
        else
            qputenv("XSEMU_RUNNERS_DIR", oldRunners);
    });
    qputenv("PATH", (QDir::toNativeSeparators(dir.path()) + QDir::listSeparator()).toUtf8() + oldPath);
    qputenv("XSEMU_RUNNERS_DIR", dir.filePath(QStringLiteral("runners")).toUtf8());
    const QString extension = QFileInfo(QStringLiteral(XSEMU_FAKE_CUSTOM_TOOLS)).suffix();
    for (const QString& tool : {QStringLiteral("git"), QStringLiteral("cargo")}) {
        const QString path = dir.filePath(extension.isEmpty() ? tool : tool + QLatin1Char('.') + extension);
        QVERIFY(QFile::copy(QStringLiteral(XSEMU_FAKE_CUSTOM_TOOLS), path));
        QVERIFY(QFile::setPermissions(path, QFile::permissions(path) | QFile::ExeOwner));
    }

    QJsonObject data = source();
    data.insert(QStringLiteral("needsTables"), false);
    auto spec = CustomRunner::victory(QStringLiteral("fixture/victory"), data);
    QVERIFY(spec);
    spec->toolchains = {QStringLiteral("git")};
    RunnerInstall installer(*spec);
    QSignalSpy result(&installer, &RunnerInstall::finished);
    installer.start();
    QTRY_COMPARE_WITH_TIMEOUT(result.size(), 1, 15000);
    QVERIFY2(result.first().at(0).toBool(), qPrintable(result.first().at(1).toString()));
    QVERIFY(CustomRunner::isWindowsExecutable(QDir(spec->installDir()).filePath(QStringLiteral("victory.exe"))));
    AppSettings settings(dir.filePath(QStringLiteral("settings.ini")));
    settings.setCustomRunner(spec->repo, data.toVariantMap());
    RunnerManager manager;
    manager.setSettings(&settings);
    QVERIFY(manager.isRunnable(spec->id));
    QCOMPARE(manager.status(spec->id).installedVersion, spec->commit);
}

void TestCustomRunner::addingRunnerUpdatesAllSurfacesAndSurvivesRestart()
{
#ifndef Q_OS_WIN
    QSKIP("Adding custom runners requires Windows.");
#endif
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    const QByteArray oldPath = qgetenv("PATH");
    const auto restore = qScopeGuard([&] { qputenv("PATH", oldPath); });
    QStandardPaths::setTestModeEnabled(true);
    qputenv("XSEMU_LAUNCHER_DATA", dir.filePath(QStringLiteral("launcher")).toUtf8());
    qputenv("XSEMU_RUNNERS_DIR", dir.filePath(QStringLiteral("runners")).toUtf8());
    qputenv("XCL_DATA_ROOT", dir.filePath(QStringLiteral("core")).toUtf8());
    qputenv("XCL_DXIL_CACHE", dir.filePath(QStringLiteral("cache")).toUtf8());
    qputenv("PATH", dir.path().toUtf8() + QDir::listSeparator().toLatin1() + oldPath);
    Theme::instance().install(*qApp);
    QVERIFY(DevFixtures::materialize(QStringLiteral(XSEMU_FIXTURES_DIR "/games"), dir.filePath(QStringLiteral("games"))));
    const QString extension = QFileInfo(QStringLiteral(XSEMU_FAKE_CUSTOM_TOOLS)).suffix();
    for (const QString& tool : {QStringLiteral("git"), QStringLiteral("cargo")}) {
        const QString path = dir.filePath(extension.isEmpty() ? tool : tool + QLatin1Char('.') + extension);
        QVERIFY(QFile::copy(QStringLiteral(XSEMU_FAKE_CUSTOM_TOOLS), path));
        QVERIFY(QFile::setPermissions(path, QFile::permissions(path) | QFile::ExeOwner));
    }
    QJsonObject data = source();
    data.insert(QStringLiteral("needsTables"), false);
    const auto spec = CustomRunner::victory(QStringLiteral("fixture/victory"), data);
    QVERIFY(spec);
    const QString id = spec->id;
    const auto checkSurfaces = [&](Services& s, RunnersPage& runners, FirstLaunchPage& quickStart) {
        QVERIFY(runners.findChild<QWidget*>(QStringLiteral("runner-") + id));
        QVERIFY(!s.library.games().isEmpty());
        const Game game = s.library.games().first();
        const auto pick = [&](QWidget& page, RunsWithSelector* selector) {
            page.resize(1280, 800);
            page.show();
            QVERIFY(selector && selector->isVisible() && selector->isEnabled());
            selector->openPicker();
            auto* row = page.findChild<QWidget*>(QStringLiteral("runsWith-") + id);
            QVERIFY(row && row->isVisible());
            QTest::mouseClick(row, Qt::LeftButton);
            QCOMPARE(s.settings.runnerFor(game.titleId()), id);
            s.settings.clearGameOverride(game.titleId(), QStringLiteral("runner"));
        };
        GameDetailsPage details(s);
        details.setGame(game);
        pick(details, details.runsWith());
        WarmupPage warmup(s);
        pick(warmup, warmup.findChild<RunsWithSelector*>(QStringLiteral("warmupRunner")));
        quickStart.setStep(FirstLaunchPage::RunnerStep);
        quickStart.show();
        auto* radio = quickStart.findChild<QRadioButton*>(QStringLiteral("quickStartRunner-") + id);
        QVERIFY(radio && radio->isVisible() && radio->isEnabled());
        radio->click();
        QVERIFY(radio->isChecked());
    };
    {
        Services s;
        s.settings.setArtLookups(false);
        s.settings.setGameFolders({dir.filePath(QStringLiteral("games"))});
        s.library.rescanNow();
        RunnersPage runners(s);
        FirstLaunchPage quickStart(s);
        quickStart.setStep(FirstLaunchPage::RunnerStep);
        runners.resize(1280, 800);
        runners.show();
        auto* add = runners.findChild<Button*>(QStringLiteral("addCustomRunner"));
        QVERIFY(add && add->isVisible());
        add->click();
        auto* dialog = runners.findChild<Dialog*>(QStringLiteral("customRunnerDialog"));
        QVERIFY(dialog && dialog->isVisible());
        QSignalSpy finished(&s.runners, &RunnerManager::installFinished);
        QString error;
        QVERIFY2(s.runners.buildCustom(spec->repo, data, &error), qPrintable(error));
        QTRY_COMPARE_WITH_TIMEOUT(finished.count(), 1, 20000);
        QVERIFY2(finished.first().at(1).toBool(), qPrintable(finished.first().at(2).toString()));
        QVERIFY(s.runners.isRunnable(id));
        QFile saved(s.settings.fileName());
        QVERIFY(saved.open(QIODevice::ReadOnly));
        QVERIFY(saved.readAll().contains(spec->commit.toUtf8()));
        dialog->dismiss();
        checkSurfaces(s, runners, quickStart);
    }
    Services s;
    s.library.rescanNow();
    QVERIFY(s.runners.isRunnable(id));
    RunnersPage runners(s);
    FirstLaunchPage quickStart(s);
    checkSurfaces(s, runners, quickStart);
}

QTEST_MAIN(TestCustomRunner)
#include "tst_customrunner.moc"

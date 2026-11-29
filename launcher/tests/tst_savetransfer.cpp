#include "AppSettings.h"
#include "Paths.h"
#include "SaveArchive.h"
#include "SaveTransfer.h"

#include <QDir>
#include <QFile>
#include <QTemporaryDir>
#include <QTest>

namespace {

Saves::Snapshot slot(const QByteArray& bytes)
{
    return {QStringLiteral("SARC0015"), QStringLiteral("Fixture slot"), QDateTime::currentDateTimeUtc(),
            {{QStringLiteral("Save Game Data"), bytes}, {QStringLiteral("Save Game Header"), "fixture header"}}};
}

}

class TestSaveTransfer : public QObject {
    Q_OBJECT
private slots:
    void usesLauncherSavePaths()
    {
        QTemporaryDir temp;
        QVERIFY(temp.isValid());
        qputenv("XSEMU_LAUNCHER_DATA", temp.filePath(QStringLiteral("launcher")).toUtf8());
        qputenv("XSEMU_RUNNERS_DIR", temp.filePath(QStringLiteral("runners")).toUtf8());
        qputenv("XCL_DATA_ROOT", temp.filePath(QStringLiteral("core")).toUtf8());
        AppSettings settings;
        const auto targets = SaveTransfer::targets(settings);
        qsizetype usable = 0;
        for (const auto& target : targets) {
            if (target.runner == QLatin1String("xsemu")) {
                QCOMPARE(target.format, SaveStore::Format::Core);
                QVERIFY(target.root.startsWith(temp.filePath(QStringLiteral("core/"))));
            } else if (target.runner == QLatin1String("xvalkyrie") || target.runner == QLatin1String("openscarlett")) {
                QVERIFY(!target.format);
            } else {
                QCOMPARE(target.format, SaveStore::Format::Victory);
                QVERIFY(target.root.startsWith(QDir(Paths::runnerDir(target.runner)).filePath(QStringLiteral("data/7952987A/saves/"))));
            }
            if (target.format)
                ++usable;
        }
        QCOMPARE(usable, 7);
        QCOMPARE(targets.size(), 9);
        QVERIFY(!QDir(temp.filePath(QStringLiteral("runners"))).exists());
    }

    void backsUpOverwrittenSlotsAndRestoresBothDirections()
    {
        QTemporaryDir temp;
        QVERIFY(temp.isValid());
        const SaveTransfer::Target core{QStringLiteral("xsemu"), temp.filePath(QStringLiteral("core")), SaveStore::Format::Core};
        const SaveTransfer::Target victory{QStringLiteral("victory-nvidia"), temp.filePath(QStringLiteral("victory")), SaveStore::Format::Victory};
        const QString data = temp.filePath(QStringLiteral("app"));
        const auto original = slot("old Core data");
        const auto incoming = slot("new VIctory data");
        QString error;
        QVERIFY2(SaveStore::write(core.root, *core.format, original, &error), qPrintable(error));
        QVERIFY2(SaveStore::write(victory.root, *victory.format, incoming, &error), qPrintable(error));
        const auto fromVictory = SaveStore::read(victory.root, *victory.format, incoming.name, &error);
        QVERIFY2(fromVictory, qPrintable(error));
        QVERIFY2(SaveTransfer::install(core, *fromVictory, data, {}, &error), qPrintable(error));
        const auto overwritten = SaveStore::read(core.root, *core.format, incoming.name, &error);
        QVERIFY2(overwritten, qPrintable(error));
        QCOMPARE(overwritten->blobs, incoming.blobs);
        const auto backups = SaveTransfer::backups(core, data);
        QCOMPARE(backups.size(), 1);
        QCOMPARE(backups.front().slot, original.name);
        QVERIFY(!SaveTransfer::restore(victory, backups.front(), data, {}, &error));
        QVERIFY2(SaveTransfer::restore(core, backups.front(), data, {}, &error), qPrintable(error));
        QCOMPARE(SaveTransfer::backups(core, data).size(), 2);
        const auto restored = SaveStore::read(core.root, *core.format, original.name, &error);
        QVERIFY2(restored, qPrintable(error));
        QCOMPARE(restored->blobs, original.blobs);
        QVERIFY2(SaveTransfer::install(victory, *restored, data, {}, &error), qPrintable(error));
        const auto copied = SaveStore::read(victory.root, *victory.format, original.name, &error);
        QVERIFY2(copied, qPrintable(error));
        QCOMPARE(copied->blobs, original.blobs);
    }

    void leavesExistingSlotUntouchedIfBackupCannotBeWritten()
    {
        QTemporaryDir temp;
        QVERIFY(temp.isValid());
        const SaveTransfer::Target target{QStringLiteral("xsemu"), temp.filePath(QStringLiteral("core")), SaveStore::Format::Core};
        const auto original = slot("original");
        QString error;
        QVERIFY2(SaveStore::write(target.root, *target.format, original, &error), qPrintable(error));
        QFile notADirectory(temp.filePath(QStringLiteral("launcher")));
        QVERIFY(notADirectory.open(QIODevice::WriteOnly));
        notADirectory.close();
        QVERIFY(!SaveTransfer::install(target, slot("overwrite"), notADirectory.fileName(), {}, &error));
        QVERIFY(error.contains(QStringLiteral("backup")));
        const auto existing = SaveStore::read(target.root, *target.format, original.name, &error);
        QVERIFY2(existing, qPrintable(error));
        QCOMPARE(existing->blobs, original.blobs);
    }
};

QTEST_GUILESS_MAIN(TestSaveTransfer)
#include "tst_savetransfer.moc"

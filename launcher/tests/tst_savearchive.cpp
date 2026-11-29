#include "SaveArchive.h"

#include <QCryptographicHash>
#include <QDir>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QProcess>
#include <QStandardPaths>
#include <QTemporaryDir>
#include <QTest>
#include <QtEndian>

namespace {

Saves::Package fixture()
{
    return {QStringLiteral("fixture-runner"), QStringLiteral("1.2.3.4"),
            {QStringLiteral("slot-42"), QStringLiteral("Synthetic save \u2603"),
             QDateTime::fromString(QStringLiteral("2026-11-28T10:23:42.123Z"), Qt::ISODateWithMs),
             {{QStringLiteral("binary"), QByteArray::fromHex("00017f80ff090a000d")},
              {QStringLiteral("empty"), QByteArray()},
              {QStringLiteral("opaque/name \u2603"), QByteArray(1024 * 1024, '\x8b')}}}};
}

QByteArray fileBytes(const QString& path)
{
    QFile file(path);
    return file.open(QIODevice::ReadOnly) ? file.readAll() : QByteArray();
}

bool putBytes(const QString& path, const QByteArray& bytes)
{
    QFile file(path);
    return file.open(QIODevice::WriteOnly) && file.write(bytes) == bytes.size() && file.flush();
}

void verifyProgress(const QList<QPair<qint64, qint64>>& reports, qint64 size)
{
    QVERIFY(reports.size() > 2);
    QCOMPARE(reports.first().first, 0);
    QCOMPARE(reports.last().first, size);
    qint64 previous = -1;
    for (const auto& update : reports) {
        QCOMPARE(update.second, size);
        QVERIFY(update.first > previous);
        previous = update.first;
    }
}

}

class TestSaveArchive : public QObject {
    Q_OBJECT
private slots:
    void roundTripAndAtomicOverwrite();
    void standardUnzip();
    void unknownMetadata();
    void invalidArchive_data();
    void invalidArchive();
    void explainsNonShareZip_data();
    void explainsNonShareZip();
    void verifiesBlobHashAfterZipChecks();
    void rejectsArchivesOverLimits();
    void rejectsUnsafeOutputPaths();
};

void TestSaveArchive::roundTripAndAtomicOverwrite()
{
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    QVERIFY(QDir(dir.path()).mkdir(QStringLiteral("my exports")));
    const auto path = dir.filePath(QStringLiteral("my exports/my save.zip"));
    const auto original = QByteArray("previous file");
    QVERIFY(putBytes(path, original));
    const auto expected = fixture();
    QList<QPair<qint64, qint64>> written;
    QString error = QStringLiteral("old error");
    QVERIFY2(SaveArchive::write(path, expected, [&](qint64 done, qint64 total) {
        QCOMPARE(fileBytes(path), original);
        written.append({done, total});
    }, &error), qPrintable(error));
    QVERIFY(error.isEmpty());
    const auto size = QFileInfo(path).size();
    verifyProgress(written, size);

    QList<QPair<qint64, qint64>> read;
    error = QStringLiteral("old error");
    const auto actual = SaveArchive::read(path, [&](qint64 done, qint64 total) { read.append({done, total}); }, &error);
    QVERIFY2(actual, qPrintable(error));
    QVERIFY(error.isEmpty());
    verifyProgress(read, size);
    QCOMPARE(actual->sourceRunner, expected.sourceRunner);
    QCOMPARE(actual->installedGameVersion, expected.installedGameVersion);
    QCOMPARE(actual->snapshot.name, expected.snapshot.name);
    QCOMPARE(actual->snapshot.display, expected.snapshot.display);
    QCOMPARE(actual->snapshot.modified, expected.snapshot.modified);
    QCOMPARE(actual->snapshot.blobs, expected.snapshot.blobs);
    const QStringList exported{QStringLiteral("my save.zip")};
    QCOMPARE(QDir(QFileInfo(path).absolutePath()).entryList(QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden), exported);
}

void TestSaveArchive::standardUnzip()
{
    const auto unzip = QStandardPaths::findExecutable(QStringLiteral("unzip"));
    if (unzip.isEmpty())
        QSKIP("Info-ZIP unzip is not installed");
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    const auto path = dir.filePath(QStringLiteral("synthetic.zip"));
    const auto expected = fixture();
    QString error;
    QVERIFY2(SaveArchive::write(path, expected, {}, &error), qPrintable(error));

    QProcess verify;
    verify.start(unzip, {QStringLiteral("-t"), path});
    QVERIFY(verify.waitForFinished());
    QCOMPARE(verify.exitStatus(), QProcess::NormalExit);
    QCOMPARE(verify.exitCode(), 0);
    QProcess list;
    list.start(unzip, {QStringLiteral("-Z1"), path});
    QVERIFY(list.waitForFinished());
    QCOMPARE(list.exitCode(), 0);
    QCOMPARE(list.readAllStandardOutput(), QByteArray("manifest.json\nblobs/0\nblobs/1\nblobs/2\n"));

    QProcess inspect;
    inspect.start(unzip, {QStringLiteral("-p"), path, QStringLiteral("manifest.json")});
    QVERIFY(inspect.waitForFinished());
    QCOMPARE(inspect.exitCode(), 0);
    const auto manifest = QJsonDocument::fromJson(inspect.readAllStandardOutput()).object();
    QCOMPARE(manifest.value(QStringLiteral("schema")).toString(), QStringLiteral("xsemu-save"));
    QCOMPARE(manifest.value(QStringLiteral("version")).toInt(), 1);
    QVERIFY(manifest.value(QStringLiteral("progress")).isNull());
    QVERIFY(manifest.value(QStringLiteral("gameVersion")).isNull());
    QCOMPARE(manifest.value(QStringLiteral("installedGameVersion")).toString(), expected.installedGameVersion);
    QCOMPARE(manifest.value(QStringLiteral("sourceRunner")).toString(), expected.sourceRunner);
    const auto blobs = manifest.value(QStringLiteral("blobs")).toArray();
    QCOMPARE(blobs.size(), expected.snapshot.blobs.size());
    for (const auto& item : blobs) {
        const auto record = item.toObject();
        const auto name = record.value(QStringLiteral("name")).toString();
        QVERIFY(expected.snapshot.blobs.contains(name));
        const auto bytes = expected.snapshot.blobs.value(name);
        QCOMPARE(record.value(QStringLiteral("sha256")).toString().toLatin1(),
                 QCryptographicHash::hash(bytes, QCryptographicHash::Sha256).toHex());
        QProcess extract;
        extract.start(unzip, {QStringLiteral("-p"), path, record.value(QStringLiteral("entry")).toString()});
        QVERIFY(extract.waitForFinished());
        QCOMPARE(extract.exitCode(), 0);
        QCOMPARE(extract.readAllStandardOutput(), bytes);
    }
}

void TestSaveArchive::unknownMetadata()
{
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    const auto path = dir.filePath(QStringLiteral("unknown.zip"));
    auto expected = fixture();
    expected.installedGameVersion.clear();
    expected.snapshot.modified = {};
    expected.snapshot.display.clear();
    expected.snapshot.blobs.clear();
    QString error;
    QVERIFY2(SaveArchive::write(path, expected, {}, &error), qPrintable(error));
    QVERIFY(!fileBytes(path).contains("installedGameVersion"));
    const auto actual = SaveArchive::read(path, {}, &error);
    QVERIFY2(actual, qPrintable(error));
    QVERIFY(actual->installedGameVersion.isEmpty());
    QVERIFY(!actual->snapshot.modified.isValid());
    QVERIFY(actual->snapshot.display.isEmpty());
    QVERIFY(actual->snapshot.blobs.isEmpty());
}

void TestSaveArchive::invalidArchive_data()
{
    QTest::addColumn<QString>("change");
    QTest::addRow("not a ZIP") << QStringLiteral("unrelated");
    QTest::addRow("truncated ZIP") << QStringLiteral("truncated");
    QTest::addRow("corrupt data") << QStringLiteral("corrupt");
    QTest::addRow("inconsistent central directory") << QStringLiteral("directory");
    QTest::addRow("extra data") << QStringLiteral("trailing");
}

void TestSaveArchive::invalidArchive()
{
    QFETCH(QString, change);
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    const auto path = dir.filePath(QStringLiteral("invalid.zip"));
    const auto expected = fixture();
    QString error;
    QVERIFY2(SaveArchive::write(path, expected, {}, &error), qPrintable(error));
    auto bytes = fileBytes(path);
    if (change == QLatin1String("unrelated"))
        bytes = "unrelated content";
    else if (change == QLatin1String("truncated"))
        bytes.chop(1);
    else if (change == QLatin1String("corrupt")) {
        const auto offset = bytes.indexOf(expected.snapshot.blobs.value(QStringLiteral("binary")));
        QVERIFY(offset >= 0);
        bytes[offset] = '!';
    } else if (change == QLatin1String("directory")) {
        const auto offset = bytes.indexOf(QByteArray::fromHex("504b0102"));
        QVERIFY(offset >= 0);
        bytes[offset + 1] = 0;
    } else
        bytes += "extra";
    QVERIFY(putBytes(path, bytes));
    QVERIFY(!SaveArchive::read(path, {}, &error));
    QVERIFY2(error.contains(QStringLiteral("damaged")), qPrintable(error));
    QCOMPARE(fileBytes(path), bytes);
}

void TestSaveArchive::explainsNonShareZip_data()
{
    QTest::addColumn<QByteArray>("archive");
    QTest::newRow("deflated manifest") << QByteArray::fromBase64(
        "UEsDBBQAAAAIAAAAIVw3iuCsBgAAAIAAAAANAAAAbWFuaWZlc3QuanNvbquoGFgAAFBLAQIUAxQAAAAIAAAAIVw3iuCs"
        "BgAAAIAAAAANAAAAAAAAAAAAAACAAQAAAABtYW5pZmVzdC5qc29uUEsFBgAAAAABAAEAOwAAADEAAAAAAA==");
    QTest::newRow("deflated runner export") << QByteArray::fromBase64(
        "UEsDBBQAAAAIAAAAIVzMKOSsHAAAAB0AAAAgAAAAc2F2ZXMvZml4dHVyZS9QbGF5ZXIvdjEvbWFuaWZlc3RjY2BgCMhJrEwt"
        "Ygey3DIrSkqLUlmATJfEkkQAUEsDBBQAAAAIAAAAIVwUrileFAAAABIAAAAZAAAAc2F2ZXMvZml4dHVyZS9QbGF5ZXIvdjEv"
        "MMvLL1EoSk3MUShOLEtVSEksSQQAUEsBAhQDFAAAAAgAAAAhXMwo5KwcAAAAHQAAACAAAAAAAAAAAAAAAIABAAAAAHNhdmVz"
        "L2ZpeHR1cmUvUGxheWVyL3YxL21hbmlmZXN0UEsBAhQDFAAAAAgAAAAhXBSuKV4UAAAAEgAAABkAAAAAAAAAAAAAAIABWgAA"
        "AHNhdmVzL2ZpeHR1cmUvUGxheWVyL3YxLzBQSwUGAAAAAAIAAgCVAAAApQAAAAAA");
    QTest::newRow("stored runner export") << QByteArray::fromBase64(
        "UEsDBBQAAAAAAAAAIVwsdRN5FQAAABUAAAAgAAAAc2F2ZXMvZml4dHVyZS9QbGF5ZXIvdjEvbWFuaWZlc3QGAAAAUGxheWVy"
        "BwAAAEZpeHR1cmVQSwECFAMUAAAAAAAAACFcLHUTeRUAAAAVAAAAIAAAAAAAAAAAAAAAgAEAAAAAc2F2ZXMvZml4dHVyZS9Q"
        "bGF5ZXIvdjEvbWFuaWZlc3RQSwUGAAAAAAEAAQBOAAAAUwAAAAAA");
}

void TestSaveArchive::explainsNonShareZip()
{
    QFETCH(QByteArray, archive);
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    const auto path = dir.filePath(QStringLiteral("external.zip"));
    QVERIFY(putBytes(path, archive));
    QString error;
    QVERIFY(!SaveArchive::read(path, {}, &error));
    QVERIFY2(error.contains(QStringLiteral("Share ZIP")), qPrintable(error));
    QVERIFY2(!error.contains(QStringLiteral("damaged")), qPrintable(error));
    QCOMPARE(fileBytes(path), archive);
}

void TestSaveArchive::verifiesBlobHashAfterZipChecks()
{
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    const auto originalPath = dir.filePath(QStringLiteral("original.zip"));
    const auto modifiedPath = dir.filePath(QStringLiteral("modified.zip"));
    auto sample = fixture();
    QString error;
    QVERIFY2(SaveArchive::write(originalPath, sample, {}, &error), qPrintable(error));
    sample.snapshot.blobs[QStringLiteral("binary")][0] = '!';
    QVERIFY2(SaveArchive::write(modifiedPath, sample, {}, &error), qPrintable(error));
    const auto original = fileBytes(originalPath);
    auto mixed = fileBytes(modifiedPath);
    QCOMPARE(mixed.size(), original.size());
    const auto manifestSize = qFromLittleEndian<quint32>(original.constData() + 18);
    const auto manifestLocalSize = 30 + 13 + manifestSize;
    const auto centralOffset = qFromLittleEndian<quint32>(original.constData() + original.size() - 6);
    mixed.replace(0, manifestLocalSize, original.first(manifestLocalSize));
    mixed.replace(centralOffset, 46 + 13, original.sliced(centralOffset, 46 + 13));
    QVERIFY(putBytes(modifiedPath, mixed));
    QVERIFY(!SaveArchive::read(modifiedPath, {}, &error));
    QVERIFY2(error.contains(QStringLiteral("integrity")), qPrintable(error));
}

void TestSaveArchive::rejectsArchivesOverLimits()
{
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    const auto path = dir.filePath(QStringLiteral("oversize.zip"));
    const auto original = QByteArray("previous file");
    QVERIFY(putBytes(path, original));
    auto sample = fixture();
    sample.snapshot.blobs.insert(QStringLiteral("too large"), QByteArray(16 * 1024 * 1024 + 1, 'x'));
    QString error;
    QVERIFY(!SaveArchive::write(path, sample, {}, &error));
    QVERIFY(!error.isEmpty());
    QCOMPARE(fileBytes(path), original);

    QFile oversized(path);
    QVERIFY(oversized.open(QIODevice::ReadWrite));
    QVERIFY(oversized.resize(257 * 1024 * 1024));
    oversized.close();
    bool progress = false;
    QVERIFY(!SaveArchive::read(path, [&](qint64, qint64) { progress = true; }, &error));
    QVERIFY(!progress);
    QVERIFY(!error.isEmpty());
}

void TestSaveArchive::rejectsUnsafeOutputPaths()
{
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    const auto sample = fixture();
    QString error;
    QVERIFY(!SaveArchive::write(dir.path(), sample, {}, &error));
    QVERIFY(!SaveArchive::write(dir.filePath(QStringLiteral("missing/save.zip")), sample, {}, &error));
    QVERIFY(!SaveArchive::write(dir.filePath(QStringLiteral("../save.zip")), sample, {}, &error));
#ifndef Q_OS_WIN
    const auto file = dir.filePath(QStringLiteral("target.zip"));
    const auto link = dir.filePath(QStringLiteral("shortcut.zip"));
    const auto linkedDirectory = dir.filePath(QStringLiteral("subdirectory-link"));
    const auto original = QByteArray("do not overwrite");
    QVERIFY(putBytes(file, original));
    QVERIFY(QFile::link(file, link));
    QVERIFY(QFile::link(dir.path(), linkedDirectory));
    QVERIFY(!SaveArchive::write(link, sample, {}, &error));
    QVERIFY(!SaveArchive::write(linkedDirectory + QStringLiteral("/target.zip"), sample, {}, &error));
    QCOMPARE(fileBytes(file), original);
    QVERIFY(QFileInfo(link).isSymLink());
#endif
}

QTEST_GUILESS_MAIN(TestSaveArchive)
#include "tst_savearchive.moc"

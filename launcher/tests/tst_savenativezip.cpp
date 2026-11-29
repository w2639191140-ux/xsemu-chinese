#include "SaveNativeZip.h"

#include <QDir>
#include <QDirIterator>
#include <QFile>
#include <QFileInfo>
#include <QTemporaryDir>
#include <QTest>

#include <array>

namespace {

quint32 crc32(QByteArrayView data)
{
    static constexpr auto table = [] {
        std::array<quint32, 256> values{};
        for (quint32 i = 0; i < values.size(); ++i) {
            quint32 crc = i;
            for (int bit = 0; bit < 8; ++bit)
                crc = (crc >> 1) ^ ((crc & 1) ? 0xedb88320u : 0);
            values[i] = crc;
        }
        return values;
    }();
    quint32 crc = 0xffffffffu;
    for (const char character : data)
        crc = (crc >> 8) ^ table[(crc ^ static_cast<unsigned char>(character)) & 0xff];
    return ~crc;
}

QByteArray rawDeflate(const QByteArray& source)
{
    const QByteArray zlib = qCompress(source, 6);
    return zlib.size() >= 10 ? zlib.mid(6, zlib.size() - 10) : QByteArray();
}

void append16(QByteArray& out, quint16 value)
{
    out.append(char(value & 0xff));
    out.append(char(value >> 8));
}

void append32(QByteArray& out, quint32 value)
{
    for (int i = 0; i < 4; ++i)
        out.append(char((value >> (8 * i)) & 0xff));
}

void append64(QByteArray& out, quint64 value)
{
    for (int i = 0; i < 8; ++i)
        out.append(char((value >> (8 * i)) & 0xff));
}

struct Entry {
    QByteArray name;
    QByteArray payload;
    quint16 flags = 0;
    quint16 method = 0;
    quint32 crc = 0;
    quint32 compSize = 0;
    quint32 uncompSize = 0;
    quint32 externalAttr = 0;
    quint16 versionMadeBy = 20;
    QByteArray localName;
    QByteArray localExtra;
    QByteArray centralExtra;
    bool localCrcSet = false;
    quint32 localCrc = 0;
    bool localCompSet = false;
    quint32 localComp = 0;
    bool localUncompSet = false;
    quint32 localUncomp = 0;
    bool zip64Sizes = false;
};

Entry storedEntry(const QByteArray& name, const QByteArray& data)
{
    Entry entry;
    entry.name = name;
    entry.payload = data;
    entry.crc = crc32(data);
    entry.compSize = quint32(data.size());
    entry.uncompSize = quint32(data.size());
    return entry;
}

Entry deflatedEntry(const QByteArray& name, const QByteArray& data)
{
    Entry entry = storedEntry(name, data);
    entry.method = 8;
    entry.payload = rawDeflate(data);
    entry.compSize = quint32(entry.payload.size());
    return entry;
}

QByteArray buildZip(const QList<Entry>& entries, const QByteArray& comment = QByteArray())
{
    QByteArray out;
    QList<quint32> offsets;
    for (const Entry& entry : entries) {
        offsets.append(quint32(out.size()));
        const QByteArray localName = entry.localName.isEmpty() ? entry.name : entry.localName;
        const quint32 localCrc = (entry.flags & 0x0008)
            ? (entry.localCrcSet ? entry.localCrc : 0)
            : (entry.localCrcSet ? entry.localCrc : entry.crc);
        const quint32 localComp = (entry.flags & 0x0008)
            ? (entry.localCompSet ? entry.localComp : 0)
            : (entry.localCompSet ? entry.localComp : entry.compSize);
        const quint32 localUncomp = (entry.flags & 0x0008)
            ? (entry.localUncompSet ? entry.localUncomp : 0)
            : (entry.localUncompSet ? entry.localUncomp : entry.uncompSize);
        append32(out, 0x04034b50);
        append16(out, 20);
        append16(out, entry.flags);
        append16(out, entry.method);
        append16(out, 0);
        append16(out, 0x21);
        append32(out, localCrc);
        append32(out, localComp);
        append32(out, localUncomp);
        append16(out, quint16(localName.size()));
        append16(out, quint16(entry.localExtra.size()));
        out += localName;
        out += entry.localExtra;
        out += entry.payload;
        if ((entry.flags & 0x0008) != 0) {
            append32(out, 0x08074b50);
            append32(out, entry.crc);
            append32(out, entry.compSize);
            append32(out, entry.uncompSize);
        }
    }
    const quint32 directoryOffset = quint32(out.size());
    for (qsizetype i = 0; i < entries.size(); ++i) {
        const Entry& entry = entries.at(i);
        QByteArray extra = entry.centralExtra;
        quint32 compSize = entry.compSize;
        quint32 uncompSize = entry.uncompSize;
        if (entry.zip64Sizes) {
            const quint32 sentinel = 0xffffffffu;
            compSize = sentinel;
            uncompSize = sentinel;
            extra.clear();
            append16(extra, 0x0001);
            append16(extra, 16);
            append64(extra, entry.uncompSize);
            append64(extra, entry.compSize);
        }
        append32(out, 0x02014b50);
        append16(out, entry.versionMadeBy);
        append16(out, 20);
        append16(out, entry.flags);
        append16(out, entry.method);
        append16(out, 0);
        append16(out, 0x21);
        append32(out, entry.crc);
        append32(out, compSize);
        append32(out, uncompSize);
        append16(out, quint16(entry.name.size()));
        append16(out, quint16(extra.size()));
        append16(out, 0);
        append16(out, 0);
        append16(out, 0);
        append32(out, entry.externalAttr);
        append32(out, offsets.at(i));
        out += entry.name;
        out += extra;
    }
    const quint32 directorySize = quint32(out.size()) - directoryOffset;
    append32(out, 0x06054b50);
    append16(out, 0);
    append16(out, 0);
    append16(out, quint16(entries.size()));
    append16(out, quint16(entries.size()));
    append32(out, directorySize);
    append32(out, directoryOffset);
    append16(out, quint16(comment.size()));
    out += comment;
    return out;
}

bool writeBytes(const QString& path, const QByteArray& bytes)
{
    QFile file(path);
    return file.open(QIODevice::WriteOnly) && file.write(bytes) == bytes.size();
}

QByteArray readBytes(const QString& path)
{
    QFile file(path);
    return file.open(QIODevice::ReadOnly) ? file.readAll() : QByteArray();
}

QStringList tree(const QString& root)
{
    QStringList entries;
    QDirIterator it(root, QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden | QDir::System,
                    QDirIterator::Subdirectories);
    while (it.hasNext()) {
        const QString path = it.next();
        entries.append(QDir(root).relativeFilePath(path) + (QFileInfo(path).isDir() ? QStringLiteral("/")
                                                                                    : QString()));
    }
    entries.sort();
    return entries;
}

struct Sandbox {
    QTemporaryDir temp;
    QString scratch;
    QString archive;

    Sandbox()
    {
        if (!temp.isValid())
            return;
        QDir(temp.path()).mkdir(QStringLiteral("scratch"));
        scratch = temp.filePath(QStringLiteral("scratch"));
        archive = temp.filePath(QStringLiteral("save.zip"));
    }

    bool writeZip(const QList<Entry>& entries)
    {
        return writeBytes(archive, buildZip(entries));
    }
};

bool extractFails(const QList<Entry>& entries, const QString& messagePart)
{
    Sandbox sandbox;
    if (!sandbox.temp.isValid() || !sandbox.writeZip(entries))
        return false;
    QString error;
    const bool ok = SaveNativeZip::extract(sandbox.archive, sandbox.scratch, {}, &error);
    return !ok && !error.isEmpty() && error.contains(messagePart, Qt::CaseInsensitive);
}

}

class TestSaveNativeZip : public QObject {
    Q_OBJECT
private slots:
    void crcKnownVector();
    void extractsStoredDeflatedDirectoriesAndUtf8();
    void normalizesBackslashSeparators();
    void acceptsDataDescriptors();
    void acceptsArchiveComment();
    void extractsMultiChunkDeflated();
    void acceptsEmptyArchiveAndEmptyFiles();
    void latin1FallbackForLegacyNames();
    void rejectsUnsafePaths_data();
    void rejectsUnsafePaths();
    void rejectsWindowsAliases_data();
    void rejectsWindowsAliases();
    void rejectsControlAndInvalidUtf8_data();
    void rejectsControlAndInvalidUtf8();
    void rejectsLinksAndNonRegularEntries_data();
    void rejectsLinksAndNonRegularEntries();
    void rejectsEncryptionAndUnsupportedMethods_data();
    void rejectsEncryptionAndUnsupportedMethods();
    void rejectsDuplicatesAndConflicts();
    void rejectsAliasedFolderSpellings();
    void rejectsDirectoryDataAndBadEmptyEntries();
    void rejectsBadCrc();
    void rejectsLocalHeaderDamage_data();
    void rejectsLocalHeaderDamage();
    void rejectsZip64();
    void enforcesLimits();
    void validatesScratchAndArchive();
};

void TestSaveNativeZip::crcKnownVector()
{
    QCOMPARE(crc32(QByteArrayView("123456789", 9)), 0xcbf43926u);
}

void TestSaveNativeZip::extractsStoredDeflatedDirectoriesAndUtf8()
{
    Sandbox sandbox;
    QVERIFY(sandbox.temp.isValid());
    Entry directory = deflatedEntry("SaveData/", QByteArray());
    directory.externalAttr = 0x10;
    const QByteArray deflatedData = QByteArray("hello world ").repeated(1000);
    const QString utf8Name = QStringLiteral("slot \u2603.dat");
    const QList<Entry> entries{
        directory,
        storedEntry("SaveData/profile.bin", QByteArray::fromHex("00017f80ff090a000d")),
        deflatedEntry("SaveData/" + utf8Name.toUtf8(), deflatedData),
        storedEntry("SaveData/empty.bin", QByteArray()),
        deflatedEntry("SaveData/empty-deflated.bin", QByteArray()),
    };
    QVERIFY(sandbox.writeZip(entries));

    QList<QPair<qint64, qint64>> reports;
    QString error = QStringLiteral("stale");
    QVERIFY2(SaveNativeZip::extract(sandbox.archive, sandbox.scratch,
                                    [&](qint64 done, qint64 total) { reports.append({done, total}); }, &error),
             qPrintable(error));
    QVERIFY(error.isEmpty());

    QStringList expected{QStringLiteral("SaveData/"), QStringLiteral("SaveData/empty.bin"),
                         QStringLiteral("SaveData/empty-deflated.bin"),
                         QStringLiteral("SaveData/profile.bin"), QStringLiteral("SaveData/%1").arg(utf8Name)};
    expected.sort();
    QCOMPARE(tree(sandbox.scratch), expected);
    QCOMPARE(readBytes(QDir(sandbox.scratch).filePath(QStringLiteral("SaveData/profile.bin"))),
             QByteArray::fromHex("00017f80ff090a000d"));
    QCOMPARE(readBytes(QDir(sandbox.scratch).filePath(QStringLiteral("SaveData/%1").arg(utf8Name))),
             deflatedData);
    QCOMPARE(QFileInfo(QDir(sandbox.scratch).filePath(QStringLiteral("SaveData/empty.bin"))).size(), qint64(0));
    QCOMPARE(QFileInfo(QDir(sandbox.scratch).filePath(QStringLiteral("SaveData/empty-deflated.bin"))).size(),
             qint64(0));

    const qint64 total = 9 + deflatedData.size();
    QVERIFY(reports.size() >= 2);
    const QPair<qint64, qint64> firstReport = qMakePair(qint64(0), total);
    const QPair<qint64, qint64> lastReport = qMakePair(total, total);
    QCOMPARE(reports.first(), firstReport);
    QCOMPARE(reports.last(), lastReport);
    qint64 previous = -1;
    for (const auto& report : reports) {
        QCOMPARE(report.second, total);
        QVERIFY(report.first >= previous);
        previous = report.first;
    }
}

void TestSaveNativeZip::normalizesBackslashSeparators()
{
    Sandbox sandbox;
    QVERIFY(sandbox.temp.isValid());
    QVERIFY(sandbox.writeZip({storedEntry("SaveData\\nested\\file.bin", QByteArray("data"))}));
    QString error;
    QVERIFY2(SaveNativeZip::extract(sandbox.archive, sandbox.scratch, {}, &error), qPrintable(error));
    QCOMPARE(tree(sandbox.scratch),
             (QStringList{QStringLiteral("SaveData/"), QStringLiteral("SaveData/nested/"),
                          QStringLiteral("SaveData/nested/file.bin")}));
    QCOMPARE(readBytes(QDir(sandbox.scratch).filePath(QStringLiteral("SaveData/nested/file.bin"))),
             QByteArray("data"));
}

void TestSaveNativeZip::acceptsDataDescriptors()
{
    Sandbox sandbox;
    QVERIFY(sandbox.temp.isValid());
    Entry deflated = deflatedEntry("SaveData/slot.bin", QByteArray("descriptor payload"));
    deflated.flags |= 0x0008;
    Entry stored = storedEntry("SaveData/stored.bin", QByteArray("stored payload"));
    stored.flags |= 0x0008;
    QVERIFY(sandbox.writeZip({deflated, stored}));

    QString error;
    QVERIFY2(SaveNativeZip::extract(sandbox.archive, sandbox.scratch, {}, &error), qPrintable(error));
    QCOMPARE(readBytes(QDir(sandbox.scratch).filePath(QStringLiteral("SaveData/slot.bin"))),
             QByteArray("descriptor payload"));
    QCOMPARE(readBytes(QDir(sandbox.scratch).filePath(QStringLiteral("SaveData/stored.bin"))),
             QByteArray("stored payload"));
}

void TestSaveNativeZip::acceptsArchiveComment()
{
    Sandbox sandbox;
    QVERIFY(sandbox.temp.isValid());
    QVERIFY(writeBytes(sandbox.archive,
                       buildZip({storedEntry("SaveData/slot.bin", QByteArray("payload"))},
                                QByteArray("synthetic native save archive"))));
    QString error;
    QVERIFY2(SaveNativeZip::extract(sandbox.archive, sandbox.scratch, {}, &error), qPrintable(error));
    QCOMPARE(readBytes(QDir(sandbox.scratch).filePath(QStringLiteral("SaveData/slot.bin"))),
             QByteArray("payload"));
}

void TestSaveNativeZip::extractsMultiChunkDeflated()
{
    Sandbox sandbox;
    QVERIFY(sandbox.temp.isValid());
    QByteArray data;
    data.reserve(200000);
    quint32 state = 1;
    for (int i = 0; i < 200000; ++i) {
        state = state * 1664525u + 1013904223u;
        data.append(char(state >> 16));
    }
    QVERIFY(sandbox.writeZip({deflatedEntry("SaveData/large.bin", data)}));

    QList<QPair<qint64, qint64>> reports;
    QString error;
    QVERIFY2(SaveNativeZip::extract(sandbox.archive, sandbox.scratch,
                                    [&](qint64 done, qint64 total) { reports.append({done, total}); }, &error),
             qPrintable(error));
    QCOMPARE(readBytes(QDir(sandbox.scratch).filePath(QStringLiteral("SaveData/large.bin"))), data);
    QVERIFY(reports.size() > 3);
    const QPair<qint64, qint64> first = qMakePair(qint64(0), qint64(data.size()));
    const QPair<qint64, qint64> last = qMakePair(qint64(data.size()), qint64(data.size()));
    QCOMPARE(reports.first(), first);
    QCOMPARE(reports.last(), last);
    qint64 previous = -1;
    for (const auto& report : reports) {
        QCOMPARE(report.second, qint64(data.size()));
        QVERIFY(report.first >= previous);
        previous = report.first;
    }
}

void TestSaveNativeZip::acceptsEmptyArchiveAndEmptyFiles()
{
    {
        Sandbox sandbox;
        QVERIFY(sandbox.temp.isValid());
        QVERIFY(sandbox.writeZip({}));
        QList<QPair<qint64, qint64>> reports;
        QString error;
        QVERIFY2(SaveNativeZip::extract(sandbox.archive, sandbox.scratch,
                                        [&](qint64 done, qint64 total) { reports.append({done, total}); },
                                        &error),
                 qPrintable(error));
        QCOMPARE(tree(sandbox.scratch), QStringList{});
        QList<QPair<qint64, qint64>> expectedReports;
        expectedReports.append(qMakePair(qint64(0), qint64(0)));
        QCOMPARE(reports, expectedReports);
    }
    {
        Sandbox sandbox;
        QVERIFY(sandbox.temp.isValid());
        QVERIFY(sandbox.writeZip({storedEntry("SaveData/empty.bin", QByteArray())}));
        QString error;
        QVERIFY2(SaveNativeZip::extract(sandbox.archive, sandbox.scratch, {}, &error), qPrintable(error));
        QCOMPARE(tree(sandbox.scratch), (QStringList{QStringLiteral("SaveData/"),
                                                     QStringLiteral("SaveData/empty.bin")}));
        QCOMPARE(QFileInfo(QDir(sandbox.scratch).filePath(QStringLiteral("SaveData/empty.bin"))).size(), qint64(0));
    }
}

void TestSaveNativeZip::latin1FallbackForLegacyNames()
{
    Sandbox sandbox;
    QVERIFY(sandbox.temp.isValid());
    const QByteArray rawName = QByteArray("SaveData/caf") + char(0xe9) + ".dat";
    QVERIFY(sandbox.writeZip({storedEntry(rawName, QByteArray("legacy"))}));
    QString error;
    QVERIFY2(SaveNativeZip::extract(sandbox.archive, sandbox.scratch, {}, &error), qPrintable(error));
    const QString expected = QStringLiteral("SaveData/caf\u00e9.dat");
    QCOMPARE(tree(sandbox.scratch), (QStringList{QStringLiteral("SaveData/"), expected}));
    QCOMPARE(readBytes(QDir(sandbox.scratch).filePath(expected)), QByteArray("legacy"));
}

void TestSaveNativeZip::rejectsUnsafePaths_data()
{
    QTest::addColumn<QByteArray>("name");
    QTest::newRow("parent") << QByteArray("../escape.txt");
    QTest::newRow("nested-parent") << QByteArray("a/../../escape.txt");
    QTest::newRow("absolute") << QByteArray("/escape.txt");
    QTest::newRow("drive") << QByteArray("C:/escape.txt");
    QTest::newRow("unc") << QByteArray("\\\\server\\share\\escape.txt");
    QTest::newRow("backslash-parent") << QByteArray("a\\..\\escape.txt");
    QTest::newRow("dot") << QByteArray("./a.txt");
    QTest::newRow("double-slash") << QByteArray("a//b.txt");
    QTest::newRow("dot-component") << QByteArray("a/./b.txt");
    QTest::newRow("empty") << QByteArray();
    QTest::newRow("root") << QByteArray("/");
}

void TestSaveNativeZip::rejectsUnsafePaths()
{
    QFETCH(QByteArray, name);
    QTemporaryDir dir;
    QVERIFY(dir.isValid());
    QVERIFY(QDir(dir.path()).mkdir(QStringLiteral("scratch")));
    const QString scratch = dir.filePath(QStringLiteral("scratch"));
    const QString archive = dir.filePath(QStringLiteral("save.zip"));
    const QString sentinel = dir.filePath(QStringLiteral("escape.txt"));
    QVERIFY(writeBytes(sentinel, QByteArray("keep")));
    QVERIFY(writeBytes(archive, buildZip({storedEntry(name, QByteArray("payload"))})));
    const QStringList before = QDir(dir.path()).entryList(
        QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden | QDir::System);

    QString error;
    QVERIFY2(!SaveNativeZip::extract(archive, scratch, {}, &error), name.constData());
    QVERIFY(!error.isEmpty());
    QCOMPARE(readBytes(sentinel), QByteArray("keep"));
    QCOMPARE(tree(scratch), QStringList{});
    QCOMPARE(QDir(dir.path()).entryList(QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden
                                        | QDir::System),
             before);
}

void TestSaveNativeZip::rejectsWindowsAliases_data()
{
    QTest::addColumn<QByteArray>("name");
    QTest::addColumn<QString>("message");
    QTest::newRow("con") << QByteArray("CON") << QStringLiteral("Windows device name");
    QTest::newRow("nul-extension") << QByteArray("SaveData/nul.txt") << QStringLiteral("Windows device name");
    QTest::newRow("com1") << QByteArray("SaveData/COM1") << QStringLiteral("Windows device name");
    QTest::newRow("com-superscript") << QStringLiteral("SaveData/COM\u00b9").toUtf8() << QStringLiteral("Windows device name");
    QTest::newRow("trailing-dot") << QByteArray("SaveData/trailing.") << QStringLiteral("unsafe entry path");
    QTest::newRow("trailing-space") << QByteArray("SaveData/trailing ") << QStringLiteral("unsafe entry path");
    QTest::newRow("ads") << QByteArray("SaveData/file:stream") << QStringLiteral("unsafe entry path");
    QTest::newRow("wildcard") << QByteArray("SaveData/a?b") << QStringLiteral("not portable");
    QTest::newRow("less-than") << QByteArray("SaveData/a<b") << QStringLiteral("not portable");
    QTest::newRow("clock") << QByteArray("SaveData/CLOCK$") << QStringLiteral("Windows device name");
    QTest::newRow("con-space-extension") << QByteArray("SaveData/con .txt") << QStringLiteral("Windows device name");
}

void TestSaveNativeZip::rejectsWindowsAliases()
{
    QFETCH(QByteArray, name);
    QFETCH(QString, message);
    QVERIFY(extractFails({storedEntry(name, QByteArray("x"))}, message));
}

void TestSaveNativeZip::rejectsControlAndInvalidUtf8_data()
{
    QTest::addColumn<QByteArray>("name");
    QTest::addColumn<quint16>("flags");
    QTest::newRow("newline") << QByteArray("SaveData/bad\nname") << quint16(0);
    QTest::newRow("delete") << QByteArray("SaveData/bad\x7fname") << quint16(0);
    QTest::newRow("nul") << QByteArray("SaveData/bad") + char(0) + "name" << quint16(0);
    QTest::newRow("invalid-utf8") << QByteArray("SaveData/bad") + char(0xff) + ".dat" << quint16(0x0800);
    QTest::newRow("bidi") << QStringLiteral("SaveData/bad\u202ename").toUtf8() << quint16(0x0800);
}

void TestSaveNativeZip::rejectsControlAndInvalidUtf8()
{
    QFETCH(QByteArray, name);
    QFETCH(quint16, flags);
    Entry entry = storedEntry(name, QByteArray("x"));
    entry.flags = flags;
    Sandbox sandbox;
    QVERIFY(sandbox.temp.isValid());
    QVERIFY(sandbox.writeZip({entry}));
    QString error;
    QVERIFY(!SaveNativeZip::extract(sandbox.archive, sandbox.scratch, {}, &error));
    QVERIFY(!error.isEmpty());
    QCOMPARE(tree(sandbox.scratch), QStringList{});
}

void TestSaveNativeZip::rejectsLinksAndNonRegularEntries_data()
{
    QTest::addColumn<quint32>("attributes");
    QTest::newRow("unix-symlink") << quint32(0xa1ffu << 16);
    QTest::newRow("unix-fifo") << quint32(0x11a4u << 16);
    QTest::newRow("unix-socket") << quint32(0xc1ffu << 16);
    QTest::newRow("unix-block") << quint32(0x6180u << 16);
    QTest::newRow("dos-reparse") << quint32(0x400);
    QTest::newRow("dos-device") << quint32(0x40);
}

void TestSaveNativeZip::rejectsLinksAndNonRegularEntries()
{
    QFETCH(quint32, attributes);
    Entry entry = storedEntry("SaveData/entry", QByteArray("x"));
    entry.externalAttr = attributes;
    entry.versionMadeBy = 0x031e;
    Sandbox sandbox;
    QVERIFY(sandbox.temp.isValid());
    QVERIFY(sandbox.writeZip({entry}));
    QString error;
    QVERIFY(!SaveNativeZip::extract(sandbox.archive, sandbox.scratch, {}, &error));
    QVERIFY(error.contains(QStringLiteral("link"), Qt::CaseInsensitive)
            || error.contains(QStringLiteral("Non-regular"), Qt::CaseInsensitive));
    QCOMPARE(tree(sandbox.scratch), QStringList{});
}

void TestSaveNativeZip::rejectsEncryptionAndUnsupportedMethods_data()
{
    QTest::addColumn<quint16>("flags");
    QTest::addColumn<quint16>("method");
    QTest::newRow("encrypted") << quint16(0x0001) << quint16(0);
    QTest::newRow("strong-encryption") << quint16(0x0040) << quint16(0);
    QTest::newRow("enhanced-deflate") << quint16(0x0010) << quint16(0);
    QTest::newRow("masked-header") << quint16(0x2000) << quint16(0);
    QTest::newRow("store-options") << quint16(0x0006) << quint16(0);
    QTest::newRow("bzip2") << quint16(0) << quint16(12);
    QTest::newRow("unknown") << quint16(0) << quint16(99);
}

void TestSaveNativeZip::rejectsEncryptionAndUnsupportedMethods()
{
    QFETCH(quint16, flags);
    QFETCH(quint16, method);
    Entry entry = storedEntry("SaveData/entry", QByteArray("x"));
    entry.flags = flags;
    entry.method = method;
    QVERIFY(extractFails({entry}, QString()));
}

void TestSaveNativeZip::rejectsDuplicatesAndConflicts()
{
    QVERIFY(extractFails({storedEntry("SaveData/a", QByteArray("1")),
                          storedEntry("SaveData/a", QByteArray("2"))},
                         QStringLiteral("duplicate")));
    QVERIFY(extractFails({storedEntry("SaveData/A", QByteArray("1")),
                          storedEntry("SaveData/a", QByteArray("2"))},
                         QStringLiteral("duplicate")));
    QVERIFY(extractFails({storedEntry(QStringLiteral("SaveData/caf\u00e9").toUtf8(), QByteArray("1")),
                          storedEntry(QStringLiteral("SaveData/cafe\u0301").toUtf8(), QByteArray("2"))},
                         QStringLiteral("duplicate")));
    QVERIFY(extractFails({storedEntry("SaveData/a", QByteArray("1")),
                          storedEntry("SaveData/A/b", QByteArray("2"))},
                         QStringLiteral("conflict")));
    QVERIFY(extractFails({storedEntry("SaveData/a/b", QByteArray("1")),
                          storedEntry("SaveData/a", QByteArray("2"))},
                         QStringLiteral("conflict")));
    Sandbox duplicateDirectory;
    QVERIFY(duplicateDirectory.temp.isValid());
    QVERIFY(duplicateDirectory.writeZip({storedEntry("SaveData/", QByteArray()),
                                         storedEntry("SaveData/", QByteArray())}));
    QString error;
    QVERIFY(!SaveNativeZip::extract(duplicateDirectory.archive, duplicateDirectory.scratch, {}, &error));
    QVERIFY(error.contains(QStringLiteral("duplicate"), Qt::CaseInsensitive));
}

void TestSaveNativeZip::rejectsAliasedFolderSpellings()
{
    QVERIFY(extractFails({storedEntry("SaveData/Folder/one", QByteArray("1")),
                          storedEntry("SaveData/folder/two", QByteArray("2"))},
                         QStringLiteral("folder spellings")));
    QVERIFY(extractFails({storedEntry("SaveData/folder/one", QByteArray("1")),
                          storedEntry("SaveData/Folder/two", QByteArray("2"))},
                         QStringLiteral("folder spellings")));
    Entry directory = storedEntry("SaveData/Folder/", QByteArray());
    directory.externalAttr = 0x10;
    QVERIFY(extractFails({directory, storedEntry("SaveData/folder/two", QByteArray("2"))},
                         QStringLiteral("folder spellings")));
    QVERIFY(extractFails({storedEntry("SaveData/A/B/one", QByteArray("1")),
                          storedEntry("SaveData/a/B/two", QByteArray("2"))},
                         QStringLiteral("folder spellings")));

    Sandbox consistent;
    QVERIFY(consistent.temp.isValid());
    QVERIFY(consistent.writeZip({storedEntry("SaveData/Folder/one", QByteArray("1")),
                                 storedEntry("SaveData/Folder/two", QByteArray("2"))}));
    QString error;
    QVERIFY2(SaveNativeZip::extract(consistent.archive, consistent.scratch, {}, &error), qPrintable(error));
    QCOMPARE(tree(consistent.scratch),
             (QStringList{QStringLiteral("SaveData/"), QStringLiteral("SaveData/Folder/"),
                          QStringLiteral("SaveData/Folder/one"), QStringLiteral("SaveData/Folder/two")}));
}

void TestSaveNativeZip::rejectsDirectoryDataAndBadEmptyEntries()
{
    QVERIFY(extractFails({storedEntry("SaveData/", QByteArray("x"))},
                         QStringLiteral("non-empty directory entry")));
    Entry badEmpty = storedEntry("SaveData/empty", QByteArray());
    badEmpty.crc = 1;
    QVERIFY(extractFails({badEmpty}, QStringLiteral("checksum")));
    Entry missingData = storedEntry("SaveData/empty", QByteArray());
    missingData.compSize = 0;
    missingData.uncompSize = 5;
    QVERIFY(extractFails({missingData}, QString()));
    Entry storedSizes = storedEntry("SaveData/sizes", QByteArray("abc"));
    storedSizes.uncompSize = 2;
    QVERIFY(extractFails({storedSizes}, QString()));
}

void TestSaveNativeZip::rejectsBadCrc()
{
    Sandbox sandbox;
    QVERIFY(sandbox.temp.isValid());
    Entry entry = storedEntry("SaveData/slot.bin", QByteArray("payload"));
    QByteArray zip = buildZip({entry});
    const int dataOffset = 30 + entry.name.size();
    QVERIFY(zip.size() > dataOffset);
    zip[dataOffset] = char(zip.at(dataOffset) ^ 0x5a);
    QVERIFY(writeBytes(sandbox.archive, zip));
    QString error;
    QVERIFY(!SaveNativeZip::extract(sandbox.archive, sandbox.scratch, {}, &error));
    QVERIFY(error.contains(QStringLiteral("integrity"), Qt::CaseInsensitive));
}

void TestSaveNativeZip::rejectsLocalHeaderDamage_data()
{
    QTest::addColumn<int>("mutation");
    QTest::newRow("name") << 0;
    QTest::newRow("crc") << 1;
    QTest::newRow("method") << 2;
    QTest::newRow("flags") << 3;
    QTest::newRow("truncated") << 4;
    QTest::newRow("bad-eocd") << 5;
    QTest::newRow("not-a-zip") << 6;
    QTest::newRow("trailing-data") << 7;
}

void TestSaveNativeZip::rejectsLocalHeaderDamage()
{
    QFETCH(int, mutation);
    Sandbox sandbox;
    QVERIFY(sandbox.temp.isValid());
    Entry entry = storedEntry("SaveData/slot.bin", QByteArray("payload"));
    QByteArray zip = buildZip({entry});
    switch (mutation) {
    case 0:
        entry.localName = QByteArray("SaveData/other.bin");
        zip = buildZip({entry});
        break;
    case 1:
        entry.localCrcSet = true;
        entry.localCrc = entry.crc ^ 1;
        zip = buildZip({entry});
        break;
    case 2:
        zip[8] = 12;
        break;
    case 3:
        zip[6] = 1;
        break;
    case 4:
        zip.chop(10);
        break;
    case 5:
        zip[zip.size() - 1] = 1;
        break;
    case 6:
        zip = QByteArray(100, 'x');
        break;
    case 7:
        zip.append('x');
        break;
    }
    QVERIFY(writeBytes(sandbox.archive, zip));
    QString error;
    QVERIFY(!SaveNativeZip::extract(sandbox.archive, sandbox.scratch, {}, &error));
    QVERIFY(!error.isEmpty());
    QCOMPARE(tree(sandbox.scratch), QStringList{});
}

void TestSaveNativeZip::rejectsZip64()
{
    Entry entry = storedEntry("SaveData/slot.bin", QByteArray("payload"));
    entry.zip64Sizes = true;
    QVERIFY(extractFails({entry}, QStringLiteral("ZIP64")));
}

void TestSaveNativeZip::enforcesLimits()
{
    {
        QList<Entry> entries;
        entries.reserve(4097);
        for (int i = 0; i < 4097; ++i)
            entries.append(storedEntry("SaveData/f" + QByteArray::number(i), QByteArray("x")));
        QVERIFY(extractFails(entries, QStringLiteral("too many entries")));
    }
    {
        Entry entry = deflatedEntry("SaveData/big.bin", QByteArray("x"));
        entry.uncompSize = 257u * 1024u * 1024u;
        QVERIFY(extractFails({entry}, QStringLiteral("256 MiB")));
    }
    {
        QList<Entry> entries;
        for (int i = 0; i < 3; ++i) {
            Entry entry = deflatedEntry("SaveData/part" + QByteArray::number(i), QByteArray("x"));
            entry.uncompSize = 200u * 1024u * 1024u;
            entries.append(entry);
        }
        QVERIFY(extractFails(entries, QStringLiteral("512 MiB")));
    }
}

void TestSaveNativeZip::validatesScratchAndArchive()
{
    Sandbox sandbox;
    QVERIFY(sandbox.temp.isValid());
    QVERIFY(sandbox.writeZip({storedEntry("SaveData/slot.bin", QByteArray("payload"))}));
    QString error;

    QVERIFY(!SaveNativeZip::extract(sandbox.archive, sandbox.temp.filePath(QStringLiteral("missing")), {},
                                    &error));
    QVERIFY(error.contains(QStringLiteral("scratch"), Qt::CaseInsensitive));
    QVERIFY(!SaveNativeZip::extract(sandbox.archive, QStringLiteral("relative-scratch"), {}, &error));
    QVERIFY(error.contains(QStringLiteral("absolute")));

    const QString fileScratch = sandbox.temp.filePath(QStringLiteral("file-scratch"));
    QVERIFY(writeBytes(fileScratch, QByteArray("not a directory")));
    QVERIFY(!SaveNativeZip::extract(sandbox.archive, fileScratch, {}, &error));
    QVERIFY(!error.isEmpty());

    const QString busyScratch = sandbox.temp.filePath(QStringLiteral("busy-scratch"));
    QVERIFY(QDir(sandbox.temp.path()).mkdir(QStringLiteral("busy-scratch")));
    QVERIFY(writeBytes(QDir(busyScratch).filePath(QStringLiteral("already-here")), QByteArray("x")));
    QVERIFY(!SaveNativeZip::extract(sandbox.archive, busyScratch, {}, &error));
    QVERIFY(error.contains(QStringLiteral("empty")));

#ifndef Q_OS_WIN
    const QString linkScratch = sandbox.temp.filePath(QStringLiteral("link-scratch"));
    QVERIFY(QFile::link(sandbox.scratch, linkScratch));
    QVERIFY(QFileInfo(linkScratch).isSymLink());
    QVERIFY(!SaveNativeZip::extract(sandbox.archive, linkScratch, {}, &error));
    QVERIFY(!error.isEmpty());

    const QString openScratch = sandbox.temp.filePath(QStringLiteral("open-scratch"));
    QVERIFY(QDir(sandbox.temp.path()).mkdir(QStringLiteral("open-scratch")));
    QVERIFY(QFile::setPermissions(openScratch, QFileDevice::ReadOwner | QFileDevice::WriteOwner
                                                | QFileDevice::ExeOwner | QFileDevice::ReadOther
                                                | QFileDevice::WriteOther | QFileDevice::ExeOther));
    QVERIFY(!SaveNativeZip::extract(sandbox.archive, openScratch, {}, &error));
    QVERIFY(error.contains(QStringLiteral("private"), Qt::CaseInsensitive));
#endif

    QVERIFY(!SaveNativeZip::extract(sandbox.temp.filePath(QStringLiteral("missing.zip")), sandbox.scratch,
                                    {}, &error));
    QVERIFY(!error.isEmpty());
    QVERIFY(!SaveNativeZip::extract(sandbox.temp.path(), sandbox.scratch, {}, &error));
    QVERIFY(!error.isEmpty());
}

QTEST_GUILESS_MAIN(TestSaveNativeZip)
#include "tst_savenativezip.moc"

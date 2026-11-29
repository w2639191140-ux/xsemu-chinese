#include "SaveArchive.h"

#include <QCryptographicHash>
#include <QDataStream>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QSaveFile>
#include <QSet>
#include <QTemporaryDir>
#include <QtEndian>

#include <array>
#include <cstdio>

#ifdef Q_OS_WIN
#include <windows.h>
#endif

namespace {

constexpr qsizetype kMaxBlobs = 32;
constexpr qint64 kMaxBlob = 16 * 1024 * 1024;
constexpr qint64 kMaxPayload = 256 * 1024 * 1024;
constexpr qint64 kMaxManifest = 64 * 1024;
constexpr qint64 kChunk = 256 * 1024;
constexpr qint64 kLocalSize = 30;
constexpr qint64 kCentralSize = 46;
constexpr qint64 kEndSize = 22;
constexpr qint64 kMaxArchive = kMaxPayload + kMaxManifest + (kMaxBlobs + 1) * (kLocalSize + kCentralSize + 32) + kEndSize;
const QByteArray kManifestName("manifest.json");
const QString kSchema = QStringLiteral("xsemu-save");

bool fail(QString* error, const QString& message)
{
    if (error)
        *error = message;
    return false;
}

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
    for (const unsigned char byte : data)
        crc = (crc >> 8) ^ table[(crc ^ byte) & 0xff];
    return ~crc;
}

QByteArray sha256(QByteArrayView bytes)
{
    return QCryptographicHash::hash(bytes, QCryptographicHash::Sha256).toHex();
}

QByteArray blobEntry(qsizetype index)
{
    return QByteArray("blobs/") + QByteArray::number(index);
}

struct Entry {
    QByteArray name;
    quint32 size;
    quint32 crc;
    quint32 offset;

    void commonHeader(QDataStream& zip) const
    {
        zip << quint16(10) << quint16(0) << quint16(0) << quint16(0) << quint16(0x21)
            << crc << size << size << quint16(name.size()) << quint16(0);
    }

    QByteArray localHeader() const
    {
        QByteArray bytes;
        QDataStream zip(&bytes, QIODevice::WriteOnly);
        zip.setByteOrder(QDataStream::LittleEndian);
        zip << quint32(0x04034b50);
        commonHeader(zip);
        return bytes + name;
    }

    QByteArray centralHeader() const
    {
        QByteArray bytes;
        QDataStream zip(&bytes, QIODevice::WriteOnly);
        zip.setByteOrder(QDataStream::LittleEndian);
        zip << quint32(0x02014b50) << quint16(20);
        commonHeader(zip);
        zip << quint16(0) << quint16(0) << quint16(0) << quint32(0) << offset;
        return bytes + name;
    }
};

QByteArray endRecord(quint16 count, quint32 size, quint32 offset)
{
    QByteArray bytes;
    QDataStream zip(&bytes, QIODevice::WriteOnly);
    zip.setByteOrder(QDataStream::LittleEndian);
    zip << quint32(0x06054b50) << quint16(0) << quint16(0) << count << count << size << offset << quint16(0);
    return bytes;
}

class ArchiveIo {
public:
    ArchiveIo(QIODevice& file, qint64 total, const Saves::Progress& progress)
        : m_file(file), m_total(total), m_progress(progress)
    {
        report();
    }

    qint64 done() const { return m_done; }

    bool write(QByteArrayView bytes)
    {
        while (!bytes.empty()) {
            const qint64 count = m_file.write(bytes.data(), qMin<qint64>(kChunk, bytes.size()));
            if (count <= 0)
                return false;
            bytes = bytes.sliced(count);
            m_done += count;
            report();
        }
        return true;
    }

    QByteArray read(qint64 size)
    {
        if (size > m_total - m_done)
            return {};
        QByteArray bytes(size, Qt::Uninitialized);
        qint64 offset = 0;
        while (offset < size) {
            const qint64 count = m_file.read(bytes.data() + offset, qMin(kChunk, size - offset));
            if (count <= 0)
                return {};
            offset += count;
            m_done += count;
            report();
        }
        return bytes;
    }

private:
    void report() const
    {
        if (m_progress)
            m_progress(m_done, m_total);
    }

    QIODevice& m_file;
    qint64 m_total;
    const Saves::Progress& m_progress;
    qint64 m_done = 0;
};

bool readEntry(ArchiveIo& io, const QByteArray& name, quint32 limit, QList<Entry>& entries, QByteArray& payload)
{
    const auto offset = quint32(io.done());
    const auto header = io.read(kLocalSize + name.size());
    if (header.size() != kLocalSize + name.size())
        return false;
    const Entry entry{name, qFromLittleEndian<quint32>(header.constData() + 18),
                      qFromLittleEndian<quint32>(header.constData() + 14), offset};
    if (entry.size > limit || header != entry.localHeader())
        return false;
    payload = io.read(entry.size);
    if (payload.size() != entry.size || crc32(payload) != entry.crc)
        return false;
    entries.append(entry);
    return true;
}

bool validText(const QString& value, qsizetype maxBytes, bool allowEmpty = true)
{
    return (allowEmpty || !value.isEmpty()) && value.size() <= maxBytes && value.isValidUtf16()
        && !value.contains(QChar::Null) && value.toUtf8().size() <= maxBytes;
}

bool metadataValid(const Saves::Package& package)
{
    return validText(package.sourceRunner, 256) && validText(package.installedGameVersion, 256)
        && validText(package.snapshot.name, 256, false) && validText(package.snapshot.display, 4096);
}

QString safeOutputPath(const QString& path)
{
    const QString native = QDir::fromNativeSeparators(path);
    const auto parts = native.split(QLatin1Char('/'));
    if (native.isEmpty() || !native.isValidUtf16() || native.contains(QChar::Null)
        || native.startsWith(QLatin1Char(':')) || parts.last().isEmpty() || parts.last() == QLatin1String(".")
        || parts.contains(QStringLiteral("..")))
        return {};
#ifdef Q_OS_WIN
    if (native.startsWith(QLatin1String("//./")) || native.startsWith(QLatin1String("//?/")))
        return {};
#endif
    const QString absolute = QDir::cleanPath(QFileInfo(native).absoluteFilePath());
#ifdef Q_OS_WIN
    const auto absoluteParts = absolute.split(QLatin1Char('/'), Qt::SkipEmptyParts);
    for (qsizetype i = 0; i < absoluteParts.size(); ++i) {
        const QString& part = absoluteParts[i];
        if (i == 0 && part.size() == 2 && part.at(0).isLetter() && part.at(1) == QLatin1Char(':'))
            continue;
        if (part.endsWith(QLatin1Char('.')) || part.endsWith(QLatin1Char(' ')))
            return {};
        for (const QChar c : part) {
            if (c.unicode() < 32 || QStringLiteral("<>:\"|?*").contains(c))
                return {};
        }
        const auto base = part.section(QLatin1Char('.'), 0, 0).trimmed().toUpper();
        if (base == QLatin1String("CON") || base == QLatin1String("PRN")
            || base == QLatin1String("AUX") || base == QLatin1String("NUL")
            || base == QLatin1String("CONIN$") || base == QLatin1String("CONOUT$")
            || (base.size() == 4 && (base.startsWith(QLatin1String("COM")) || base.startsWith(QLatin1String("LPT")))
                && QStringLiteral("0123456789\u00b9\u00b2\u00b3").contains(base.back())))
            return {};
    }
#endif
    const QFileInfo entry(absolute);
    if (entry.isSymLink() || entry.isJunction() || (entry.exists() && !entry.isFile()))
        return {};
    for (QString pathToCheck = entry.absolutePath();; ) {
        const QFileInfo parent(pathToCheck);
        if (parent.isSymLink() || parent.isJunction() || !parent.isDir())
            return {};
        if (QDir(pathToCheck).isRoot())
            return absolute;
        const auto next = parent.absolutePath();
        if (next == pathToCheck)
            return {};
        pathToCheck = next;
    }
}

bool replaceFile(const QString& stagedPath, const QString& target)
{
#ifdef Q_OS_WIN
    return MoveFileExW(reinterpret_cast<LPCWSTR>(QDir::toNativeSeparators(stagedPath).utf16()),
                       reinterpret_cast<LPCWSTR>(QDir::toNativeSeparators(target).utf16()),
                       MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) != 0;
#else
    return std::rename(QFile::encodeName(stagedPath).constData(), QFile::encodeName(target).constData()) == 0;
#endif
}

}

bool SaveArchive::write(const QString& zipPath, const Saves::Package& package, const Saves::Progress& progress, QString* error)
{
    if (error)
        error->clear();
    const auto path = safeOutputPath(zipPath);
    if (path.isEmpty())
        return fail(error, QStringLiteral("请选择现有目录中的普通压缩包文件，且该目录不含链接。"));
    const auto& snapshot = package.snapshot;
    if (!metadataValid(package) || snapshot.blobs.size() > kMaxBlobs)
        return fail(error, QStringLiteral("存档元数据无效或包含过多的 blob。"));

    const auto mtime = snapshot.modified.toUTC().toString(Qt::ISODateWithMs);
    if (snapshot.modified.isValid() && mtime.isEmpty())
        return fail(error, QStringLiteral("存档时间戳超出范围。"));
    const QJsonObject container{{QStringLiteral("name"), snapshot.name}, {QStringLiteral("display"), snapshot.display},
                                {QStringLiteral("mtime"), mtime.isEmpty() ? QJsonValue::Null : QJsonValue(mtime)}};
    QJsonObject manifest{{QStringLiteral("schema"), kSchema}, {QStringLiteral("version"), 1},
                         {QStringLiteral("sourceRunner"), package.sourceRunner}, {QStringLiteral("gameVersion"), QJsonValue::Null},
                         {QStringLiteral("progress"), QJsonValue::Null}, {QStringLiteral("container"), container}};
    if (!package.installedGameVersion.isEmpty())
        manifest.insert(QStringLiteral("installedGameVersion"), package.installedGameVersion);
    QJsonArray blobs;
    QList<QByteArray> payloads{QByteArray()};
    qint64 payloadTotal = 0;
    for (auto it = snapshot.blobs.cbegin(); it != snapshot.blobs.cend(); ++it) {
        const auto& bytes = it.value();
        if (!validText(it.key(), 1024, false) || bytes.size() > qMin(kMaxBlob, kMaxPayload - payloadTotal))
            return fail(error, QStringLiteral("某个存档 blob 名称无效或超出存档大小限制。"));
        payloadTotal += bytes.size();
        blobs.append(QJsonObject{{QStringLiteral("name"), it.key()},
                                 {QStringLiteral("entry"), QString::fromLatin1(blobEntry(blobs.size()))},
                                 {QStringLiteral("sha256"), QString::fromLatin1(sha256(bytes))}});
        payloads.append(bytes);
    }
    manifest.insert(QStringLiteral("blobs"), blobs);
    payloads[0] = QJsonDocument(manifest).toJson(QJsonDocument::Compact);
    if (payloads[0].size() > kMaxManifest)
        return fail(error, QStringLiteral("压缩包清单过大。"));

    QList<Entry> entries;
    quint32 offset = 0;
    QByteArray central;
    for (qsizetype i = 0; i < payloads.size(); ++i) {
        const auto& bytes = payloads[i];
        const Entry entry{i == 0 ? kManifestName : blobEntry(i - 1), quint32(bytes.size()), crc32(bytes), offset};
        entries.append(entry);
        offset += quint32(kLocalSize + entry.name.size() + bytes.size());
        central += entry.centralHeader();
    }
    const auto end = endRecord(quint16(entries.size()), quint32(central.size()), offset);
    const QTemporaryDir staging(QFileInfo(path).absoluteDir().filePath(QStringLiteral(".xsemu-save-XXXXXX")));
    if (!staging.isValid())
        return fail(error, staging.errorString());
    const auto stagedPath = staging.filePath(QStringLiteral("archive.zip"));
    QSaveFile file(stagedPath);
    file.setDirectWriteFallback(false);
    if (!file.open(QIODevice::WriteOnly))
        return fail(error, file.errorString());
    ArchiveIo io(file, offset + central.size() + end.size(), progress);
    for (qsizetype i = 0; i < entries.size(); ++i) {
        if (!io.write(entries[i].localHeader()) || !io.write(payloads[i]))
            return fail(error, file.errorString());
    }
    if (!io.write(central) || !io.write(end) || !file.commit())
        return fail(error, file.errorString());
    if (safeOutputPath(path) != path || !replaceFile(stagedPath, path))
        return fail(error, QStringLiteral("无法替换所选路径处的压缩包。"));
    return true;
}

std::optional<Saves::Package> SaveArchive::read(const QString& zipPath, const Saves::Progress& progress, QString* error)
{
    if (error)
        error->clear();
    const auto reject = [error](const QString& message) -> std::optional<Saves::Package> {
        fail(error, message);
        return std::nullopt;
    };
    const auto badZip = QStringLiteral("存档压缩包已损坏或使用了不受支持的 ZIP 格式。");
    const auto badManifest = QStringLiteral("存档压缩包元数据无效或使用了不受支持的架构。");
    QFile file(zipPath);
    if (!QFileInfo(file).isFile())
        return reject(QStringLiteral("请选择普通压缩包文件。"));
    if (!file.open(QIODevice::ReadOnly))
        return reject(file.errorString());
    const auto total = file.size();
    if (total <= 0 || total > kMaxArchive)
        return reject(QStringLiteral("存档压缩包为空或超过大小限制。"));

    const auto first = file.peek(kLocalSize + kManifestName.size());
    if (first.size() >= kLocalSize && qFromLittleEndian<quint32>(first.constData()) == 0x04034b50) {
        const auto nameSize = qFromLittleEndian<quint16>(first.constData() + 26);
        const auto extraSize = qFromLittleEndian<quint16>(first.constData() + 28);
        if (nameSize > 0 && kLocalSize + nameSize + extraSize <= total
            && (qFromLittleEndian<quint16>(first.constData() + 8) != 0
                || nameSize != kManifestName.size() || first.sliced(kLocalSize) != kManifestName))
            return reject(QStringLiteral("This ZIP is not in the XSEmu Share ZIP format. Import a ZIP made with Share ZIP, "
                                         "or use Transfer to copy a save from a runner installed here."));
    }

    ArchiveIo io(file, total, progress);
    QList<Entry> entries;
    QByteArray payload;
    if (!readEntry(io, kManifestName, kMaxManifest, entries, payload))
        return reject(badZip);
    const auto manifest = QJsonDocument::fromJson(payload).object();
    if (manifest.value(QStringLiteral("schema")) != QJsonValue(kSchema)
        || manifest.value(QStringLiteral("version")) != QJsonValue(1)
        || !manifest.value(QStringLiteral("gameVersion")).isNull()
        || !manifest.value(QStringLiteral("progress")).isNull())
        return reject(badManifest);

    const auto runner = manifest.value(QStringLiteral("sourceRunner"));
    const auto installed = manifest.value(QStringLiteral("installedGameVersion"));
    const auto container = manifest.value(QStringLiteral("container")).toObject();
    const auto name = container.value(QStringLiteral("name"));
    const auto display = container.value(QStringLiteral("display"));
    const auto mtime = container.value(QStringLiteral("mtime"));
    const auto blobs = manifest.value(QStringLiteral("blobs"));
    if (!runner.isString() || (!installed.isUndefined() && !installed.isString())
        || !name.isString() || !display.isString() || (!mtime.isNull() && !mtime.isString()) || !blobs.isArray())
        return reject(badManifest);
    const auto blobArray = blobs.toArray();
    const auto date = QDateTime::fromString(mtime.toString(), Qt::ISODateWithMs).toUTC();
    Saves::Package package{runner.toString(), installed.toString(), {name.toString(), display.toString(), date, {}}};
    if (!metadataValid(package) || blobArray.size() > kMaxBlobs
        || (mtime.isString() && (!date.isValid() || date.toString(Qt::ISODateWithMs) != mtime.toString())))
        return reject(badManifest);

    qint64 payloadTotal = 0;
    for (qsizetype i = 0; i < blobArray.size(); ++i) {
        const auto blob = blobArray.at(i).toObject();
        const auto blobName = blob.value(QStringLiteral("name")).toString();
        const auto entry = blobEntry(i);
        const auto digest = blob.value(QStringLiteral("sha256")).toString();
        if (!validText(blobName, 1024, false) || package.snapshot.blobs.contains(blobName)
            || blob.value(QStringLiteral("entry")) != QJsonValue(QString::fromLatin1(entry)) || digest.size() != 64)
            return reject(badManifest);
        if (!readEntry(io, entry, quint32(qMin(kMaxBlob, kMaxPayload - payloadTotal)), entries, payload))
            return reject(badZip);
        if (digest != QString::fromLatin1(sha256(payload)))
            return reject(QStringLiteral("某个存档 blob 未通过完整性校验。"));
        payloadTotal += payload.size();
        package.snapshot.blobs.insert(blobName, std::move(payload));
    }
    const auto centralOffset = quint32(io.done());
    for (const auto& entry : entries) {
        const auto header = entry.centralHeader();
        if (io.read(header.size()) != header)
            return reject(badZip);
    }
    const auto end = endRecord(quint16(entries.size()), quint32(io.done()) - centralOffset, centralOffset);
    if (io.read(end.size()) != end || io.done() != total || file.size() != total)
        return reject(badZip);
    return package;
}

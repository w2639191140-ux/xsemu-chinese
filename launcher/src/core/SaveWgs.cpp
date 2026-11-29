#include "SaveWgs.h"

#include <QByteArrayView>
#include <QDateTime>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QMap>
#include <QSet>
#include <QStringDecoder>
#include <QStringList>
#include <QTimeZone>
#include <QtEndian>

#ifdef Q_OS_WIN
#include <qt_windows.h>
#endif

#include <cstring>

using namespace Qt::StringLiterals;

namespace SaveWgs {
namespace {

constexpr quint32 kIndexVersion = 14;
constexpr quint32 kContainerVersion = 4;
constexpr qsizetype kMaxContainers = 4096;
constexpr qsizetype kMaxBlobs = 1024;
constexpr qsizetype kMaxTotalBlobs = 65536;
constexpr qint64 kMaxIndexBytes = 16 * 1024 * 1024;
constexpr qint64 kMaxContainerTableBytes = 8 + kMaxBlobs * 160;
constexpr qint64 kMaxSaveBytes = 256 * 1024 * 1024;
constexpr qsizetype kMaxHeaderText = 1024;
constexpr qsizetype kMaxContainerName = 255;
constexpr qsizetype kMaxEntryName = 127;
constexpr qsizetype kMaxCloudTag = 256;
constexpr qsizetype kMaxBlobName = 64;
constexpr qsizetype kMaxWarningDetails = 8;

std::nullopt_t fail(QString& error, const QString& reason)
{
    error = reason;
    return std::nullopt;
}

struct Guid {
    quint8 bytes[16] = {};

    bool isZero() const
    {
        for (quint8 byte : bytes) {
            if (byte != 0)
                return false;
        }
        return true;
    }

    QString compact() const;
    QString braced() const;
};

QString hexPart(quint32 value, int width)
{
    return QString::number(value, 16).rightJustified(width, u'0').toUpper();
}

QString Guid::compact() const
{
    QString text = hexPart(qFromLittleEndian<quint32>(bytes), 8);
    text += hexPart(qFromLittleEndian<quint16>(bytes + 4), 4);
    text += hexPart(qFromLittleEndian<quint16>(bytes + 6), 4);
    for (int i = 8; i < 16; ++i)
        text += hexPart(bytes[i], 2);
    return text;
}

QString Guid::braced() const
{
    const auto text = compact();
    return u"{%1-%2-%3-%4-%5}"_s.arg(text.left(8), text.mid(8, 4), text.mid(12, 4),
                                    text.mid(16, 4), text.mid(20, 12));
}

bool validUtf16(const char* data, qsizetype units)
{
    for (qsizetype i = 0; i < units; ++i) {
        const quint16 unit = qFromLittleEndian<quint16>(data + i * 2);
        if (unit >= 0xD800 && unit <= 0xDBFF) {
            if (i + 1 >= units)
                return false;
            const quint16 next = qFromLittleEndian<quint16>(data + (i + 1) * 2);
            if (next < 0xDC00 || next > 0xDFFF)
                return false;
            ++i;
        } else if (unit >= 0xDC00 && unit <= 0xDFFF) {
            return false;
        }
    }
    return true;
}

std::optional<QString> decodeUtf16(const char* data, qsizetype units)
{
    if (!validUtf16(data, units))
        return std::nullopt;
    QStringDecoder decoder(QStringDecoder::Utf16LE);
    const auto text = decoder.decode(QByteArrayView(data, units * 2));
    if (decoder.hasError())
        return std::nullopt;
    return text;
}

class Reader {
public:
    explicit Reader(const QByteArray& data)
        : m_data(data)
    {
    }

    bool u8(quint8& value)
    {
        if (remaining() < 1)
            return fail(u"A field runs past the end of the file."_s);
        value = static_cast<quint8>(static_cast<unsigned char>(m_data.at(m_offset)));
        ++m_offset;
        return true;
    }

    bool u32(quint32& value)
    {
        if (remaining() < 4)
            return fail(u"A field runs past the end of the file."_s);
        value = qFromLittleEndian<quint32>(m_data.constData() + m_offset);
        m_offset += 4;
        return true;
    }

    bool u64(quint64& value)
    {
        if (remaining() < 8)
            return fail(u"A field runs past the end of the file."_s);
        value = qFromLittleEndian<quint64>(m_data.constData() + m_offset);
        m_offset += 8;
        return true;
    }

    bool guid(Guid& value)
    {
        return raw(reinterpret_cast<char*>(value.bytes), 16);
    }

    bool skip(qsizetype count)
    {
        if (count < 0 || count > remaining())
            return fail(u"A field runs past the end of the file."_s);
        m_offset += count;
        return true;
    }

    bool text(qsizetype maxChars, QString& value)
    {
        quint32 chars = 0;
        if (!u32(chars))
            return false;
        if (chars > quint64(maxChars))
            return fail(u"A text field is longer than the format allows."_s);
        const quint64 bytes = quint64(chars) * 2;
        if (bytes > quint64(remaining()))
            return fail(u"A text field runs past the end of the file."_s);
        const auto decoded = decodeUtf16(m_data.constData() + m_offset, chars);
        if (!decoded)
            return fail(u"A text field is not valid UTF-16."_s);
        if (decoded->contains(QChar::Null))
            return fail(u"A text field contains a null character."_s);
        value = *decoded;
        m_offset += qsizetype(bytes);
        return true;
    }

    bool fixedText(qsizetype bytes, QString& value)
    {
        if (bytes < 0 || bytes % 2 != 0 || bytes > remaining())
            return fail(u"A fixed text field is truncated."_s);
        const char* data = m_data.constData() + m_offset;
        const qsizetype units = bytes / 2;
        qsizetype length = units;
        for (qsizetype i = 0; i < units; ++i) {
            if (qFromLittleEndian<quint16>(data + i * 2) == 0) {
                length = i;
                break;
            }
        }
        for (qsizetype i = length; i < units; ++i) {
            if (qFromLittleEndian<quint16>(data + i * 2) != 0)
                return fail(u"A fixed text field has non-zero padding."_s);
        }
        const auto decoded = decodeUtf16(data, length);
        if (!decoded)
            return fail(u"A fixed text field is not valid UTF-16."_s);
        value = *decoded;
        m_offset += bytes;
        return true;
    }

    qsizetype remaining() const { return m_data.size() - m_offset; }
    bool done() const { return m_offset == m_data.size(); }
    const QString& reason() const { return m_reason; }

private:
    bool raw(char* out, qsizetype count)
    {
        if (count < 0 || count > remaining())
            return fail(u"A field runs past the end of the file."_s);
        std::memcpy(out, m_data.constData() + m_offset, size_t(count));
        m_offset += count;
        return true;
    }

    bool fail(const QString& reason)
    {
        m_reason = reason;
        return false;
    }

    const QByteArray& m_data;
    qsizetype m_offset = 0;
    QString m_reason;
};

QDateTime fileTime(quint64 value)
{
    if (value == 0)
        return {};
    constexpr qint64 kEpochOffsetSeconds = 11644473600LL;
    const qint64 msecs = qint64(value / 10000) - kEpochOffsetSeconds * 1000;
    const auto time = QDateTime::fromMSecsSinceEpoch(msecs, QTimeZone::utc());
    return time.isValid() ? time : QDateTime{};
}

bool linked(const QFileInfo& file)
{
    if (file.isSymLink() || file.isJunction())
        return true;
#ifdef Q_OS_WIN
    auto path = QDir::toNativeSeparators(file.absoluteFilePath());
    if (path.startsWith(u"\\\\?\\"_s))
        return true;
    path = path.startsWith(u"\\\\"_s) ? u"\\\\?\\UNC\\"_s + path.mid(2) : u"\\\\?\\"_s + path;
    const auto attributes = GetFileAttributesW(reinterpret_cast<LPCWSTR>(path.utf16()));
    return attributes != INVALID_FILE_ATTRIBUTES && (attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
#else
    return false;
#endif
}

bool accessibleDir(const QFileInfo& file)
{
    return file.isDir() && file.isReadable()
#ifdef Q_OS_UNIX
        && file.isExecutable()
#endif
        ;
}

bool checkedPath(const QString& path, QString& error)
{
    const QFileInfo file(path);
    const auto parent = file.absolutePath();
    if (parent != path && !QDir(path).isRoot() && !checkedPath(parent, error))
        return false;
    if (linked(file) || (file.exists() && !accessibleDir(file))) {
        error = u"The save provider path contains a link or an inaccessible directory."_s;
        return false;
    }
    return true;
}

std::optional<QString> checkedRoot(const QString& providerDirectory, QString& error)
{
    const auto normalized = QDir::fromNativeSeparators(providerDirectory);
    if (normalized.isEmpty() || normalized.contains(QChar::Null) || normalized.startsWith(u':'))
        return fail(error, u"Invalid save provider directory."_s);
#ifdef Q_OS_WIN
    if (normalized.startsWith(u"//?/"_s) || normalized.startsWith(u"//./"_s)
        || normalized.indexOf(u':', 2) >= 0)
        return fail(error, u"Invalid save provider directory."_s);
#endif
    if (normalized.split(u'/').contains(u".."_s))
        return fail(error, u"The save provider directory must not contain parent traversal."_s);
    const auto path = QDir::cleanPath(QDir(normalized).absolutePath());
    if (!checkedPath(path, error))
        return std::nullopt;
    return path;
}

std::optional<QByteArray> readFile(const QFileInfo& info, qint64 maxBytes, QString& error)
{
    const QFileInfo current(info.absoluteFilePath());
    if (linked(current) || !current.isFile()) {
        error = u"The file is missing, linked or not a regular file."_s;
        return std::nullopt;
    }
    QFile file(current.absoluteFilePath());
    if (!file.open(QIODevice::ReadOnly)) {
        error = u"The file could not be opened for reading."_s;
        return std::nullopt;
    }
    const qint64 size = file.size();
    if (size < 0 || size > maxBytes) {
        error = u"The file exceeds the supported size."_s;
        return std::nullopt;
    }
    const QByteArray bytes = file.read(size + 1);
    if (file.error() != QFileDevice::NoError || bytes.size() != size) {
        error = u"The file could not be read completely."_s;
        return std::nullopt;
    }
    return bytes;
}

enum class Found { Missing, Ok, Invalid };

Found resolve(const QFileInfo& directory, const Guid& guid, bool wantDirectory, QFileInfo& result,
              QString& error)
{
    const QString names[] = {guid.compact(), guid.braced()};
    QFileInfo first;
    int count = 0;
    for (const auto& name : names) {
        const QFileInfo candidate(QDir(directory.absoluteFilePath()).filePath(name));
        if (candidate.exists() || candidate.isSymLink() || candidate.isJunction()) {
            ++count;
            if (count == 1)
                first = candidate;
        }
    }
    if (count > 1) {
        error = u"Both GUID filename forms exist for the same ID."_s;
        return Found::Invalid;
    }
    if (count == 0)
        return Found::Missing;
    if (linked(first)) {
        error = u"The GUID path is a link or a reparse point."_s;
        return Found::Invalid;
    }
    if (wantDirectory ? !accessibleDir(first) : !first.isFile()) {
        error = wantDirectory ? u"The GUID path is not an accessible directory."_s
                              : u"The GUID path is not a regular file."_s;
        return Found::Invalid;
    }
    result = first;
    return Found::Ok;
}

struct IndexEntry {
    QString first;
    QString second;
    quint8 number = 0;
    quint32 state = 0;
    Guid folder;
    QDateTime modified;
    quint64 size = 0;
};

std::optional<QList<IndexEntry>> parseIndex(const QByteArray& bytes, QString& error)
{
    Reader reader(bytes);
    quint32 version = 0;
    if (!reader.u32(version))
        return fail(error, u"The header is truncated."_s);
    if (version != kIndexVersion)
        return fail(error, u"Unsupported containers.index format %1; only the documented format 14 is read."_s.arg(version));
    quint32 count = 0;
    if (!reader.u32(count))
        return fail(error, reader.reason());
    if (count > kMaxContainers)
        return fail(error, u"The index lists too many containers."_s);

    QString text;
    if (!reader.text(kMaxHeaderText, text) || !reader.text(kMaxHeaderText, text))
        return fail(error, reader.reason());
    if (!reader.skip(8) || !reader.skip(4))
        return fail(error, reader.reason());
    if (!reader.text(kMaxHeaderText, text) || !reader.skip(8))
        return fail(error, reader.reason());

    QList<IndexEntry> entries;
    entries.reserve(count);
    for (quint32 i = 0; i < count; ++i) {
        IndexEntry entry;
        if (!reader.text(kMaxContainerName, entry.first) || !reader.text(kMaxEntryName, entry.second)
            || !reader.text(kMaxCloudTag, text)) {
            return fail(error, reader.reason());
        }
        if (!reader.u8(entry.number) || !reader.u32(entry.state) || !reader.guid(entry.folder))
            return fail(error, reader.reason());
        quint64 stamp = 0;
        if (!reader.u64(stamp))
            return fail(error, reader.reason());
        entry.modified = fileTime(stamp);
        if (!reader.skip(8) || !reader.u64(entry.size))
            return fail(error, reader.reason());
        if (entry.size > quint64(kMaxSaveBytes))
            return fail(error, u"A container declares more bytes than the format allows."_s);
        entries.append(entry);
    }
    if (!reader.done())
        return fail(error, u"The index has trailing bytes after its last container."_s);
    return entries;
}

struct BlobEntry {
    QString name;
    Guid local;
};

std::optional<QList<BlobEntry>> parseContainer(const QByteArray& bytes, QString& error)
{
    Reader reader(bytes);
    quint32 version = 0;
    if (!reader.u32(version))
        return fail(error, u"The container table is truncated."_s);
    if (version != kContainerVersion)
        return fail(error, u"Unsupported container table version %1."_s.arg(version));
    quint32 count = 0;
    if (!reader.u32(count))
        return fail(error, reader.reason());
    if (count > kMaxBlobs)
        return fail(error, u"The container lists too many blobs."_s);
    if (quint64(bytes.size()) != 8 + quint64(count) * 160)
        return fail(error, u"The container table has the wrong size for its blob count."_s);

    QList<BlobEntry> blobs;
    blobs.reserve(count);
    QSet<QString> names;
    QSet<QByteArray> files;
    for (quint32 i = 0; i < count; ++i) {
        BlobEntry blob;
        Guid cloud;
        if (!reader.fixedText(kMaxBlobName * 2, blob.name) || !reader.guid(cloud)
            || !reader.guid(blob.local))
            return fail(error, reader.reason());
        if (blob.name.isEmpty())
            return fail(error, u"A blob has an empty name."_s);
        if (blob.local.isZero())
            return fail(error, u"The blob \"%1\" has no local copy."_s.arg(blob.name));
        const auto nameKey = blob.name.toCaseFolded();
        if (names.contains(nameKey))
            return fail(error, u"The container has duplicate blob names."_s);
        names.insert(nameKey);
        const QByteArray fileKey(reinterpret_cast<const char*>(blob.local.bytes), 16);
        if (files.contains(fileKey))
            return fail(error, u"Two blobs use the same local file."_s);
        files.insert(fileKey);
        blobs.append(blob);
    }
    if (!reader.done())
        return fail(error, u"The container table has trailing bytes."_s);
    return blobs;
}

void warn(QStringList& warnings, const QString& name, const QString& reason)
{
    warnings.append(u"\"%1\": %2"_s.arg(name, reason));
}

QString warningText(const QStringList& warnings)
{
    const auto shown = warnings.mid(0, kMaxWarningDetails);
    QString text = u"Skipped %1 %2: %3"_s
                       .arg(qlonglong(warnings.size()))
                       .arg(warnings.size() == 1 ? u"container"_s : u"containers"_s)
                       .arg(shown.join(u"; "_s));
    if (warnings.size() > shown.size())
        text += u"; and %1 more"_s.arg(qlonglong(warnings.size() - shown.size()));
    return text + u'.';
}

}

std::optional<QList<Saves::Snapshot>> read(const QString& providerDirectory, QString* error)
{
    QString localError;
    QString& why = error ? *error : localError;
    why.clear();

    const auto root = checkedRoot(providerDirectory, why);
    if (!root)
        return std::nullopt;

    QString fileError;
    const QFileInfo indexInfo(QDir(*root).filePath(u"containers.index"_s));
    const auto indexBytes = readFile(indexInfo, kMaxIndexBytes, fileError);
    if (!indexBytes)
        return fail(why, u"containers.index: "_s + fileError);

    QString parseError;
    const auto entries = parseIndex(*indexBytes, parseError);
    if (!entries)
        return fail(why, u"containers.index: "_s + parseError);

    QList<Saves::Snapshot> snapshots;
    QStringList warnings;
    QSet<QString> names;
    QSet<QByteArray> folders;
    qint64 remainingBytes = kMaxSaveBytes;
    qsizetype totalBlobs = 0;
    const QFileInfo rootInfo(*root);

    for (const auto& entry : *entries) {
        if (entry.state == 3)
            continue;
        if (entry.first.isEmpty()) {
            warn(warnings, u"<unnamed container>"_s, u"the index gives it no name"_s);
            continue;
        }
        const auto nameKey = entry.first.toCaseFolded();
        const QByteArray folderKey(reinterpret_cast<const char*>(entry.folder.bytes), 16);
        if (names.contains(nameKey)) {
            warn(warnings, entry.first, u"another container uses the same name"_s);
            continue;
        }
        if (folders.contains(folderKey)) {
            warn(warnings, entry.first, u"another container uses the same folder ID"_s);
            continue;
        }

        QFileInfo folder;
        QString resolveError;
        const auto folderFound = resolve(rootInfo, entry.folder, true, folder, resolveError);
        if (folderFound == Found::Invalid) {
            warn(warnings, entry.first, resolveError);
            continue;
        }
        if (folderFound == Found::Missing) {
            warn(warnings, entry.first, u"its folder is not on this PC"_s);
            continue;
        }

        const QFileInfo tableInfo(QDir(folder.absoluteFilePath()).filePath(u"container."_s + QString::number(entry.number)));
        if (linked(tableInfo) || !tableInfo.exists() || !tableInfo.isFile()) {
            warn(warnings, entry.first, u"container.%1 is missing or linked"_s.arg(int(entry.number)));
            continue;
        }

        QString tableError;
        const auto tableBytes = readFile(tableInfo, kMaxContainerTableBytes, tableError);
        if (!tableBytes) {
            warn(warnings, entry.first, u"container.%1: %2"_s.arg(int(entry.number)).arg(tableError));
            continue;
        }
        QString containerError;
        const auto blobs = parseContainer(*tableBytes, containerError);
        if (!blobs) {
            warn(warnings, entry.first, u"container.%1: %2"_s.arg(int(entry.number)).arg(containerError));
            continue;
        }
        if (totalBlobs + blobs->size() > kMaxTotalBlobs) {
            warn(warnings, entry.first, u"the save has too many blobs to read"_s);
            continue;
        }

        struct ResolvedBlob {
            QFileInfo file;
            qint64 size = 0;
        };
        QList<ResolvedBlob> files;
        files.reserve(blobs->size());
        qint64 containerBytes = 0;
        bool skipped = false;
        for (const auto& blob : *blobs) {
            QFileInfo file;
            QString blobError;
            const auto found = resolve(folder, blob.local, false, file, blobError);
            if (found == Found::Invalid) {
                warn(warnings, entry.first, u"blob \"%1\": %2"_s.arg(blob.name, blobError));
                skipped = true;
                break;
            }
            if (found == Found::Missing) {
                warn(warnings, entry.first, u"blob \"%1\" is not on this PC"_s.arg(blob.name));
                skipped = true;
                break;
            }
            const qint64 size = file.size();
            if (size < 0 || size > remainingBytes - containerBytes) {
                warn(warnings, entry.first, u"blob \"%1\" exceeds the supported save size"_s.arg(blob.name));
                skipped = true;
                break;
            }
            containerBytes += size;
            files.append({file, size});
        }
        if (skipped)
            continue;

        QMap<QString, QByteArray> payload;
        for (qsizetype i = 0; i < blobs->size(); ++i) {
            QString blobError;
            auto bytes = readFile(files[i].file, files[i].size, blobError);
            if (!bytes || bytes->size() != files[i].size) {
                warn(warnings, entry.first,
                     u"blob \"%1\": %2"_s.arg(blobs->at(i).name,
                                              bytes ? u"the file changed while reading"_s : blobError));
                skipped = true;
                break;
            }
            QByteArray& slot = payload[blobs->at(i).name];
            slot = std::move(*bytes);
        }
        if (skipped)
            continue;
        names.insert(nameKey);
        folders.insert(folderKey);

        remainingBytes -= containerBytes;
        totalBlobs += blobs->size();
        Saves::Snapshot snapshot;
        snapshot.name = entry.first;
        snapshot.display = entry.second.isEmpty() ? entry.first : entry.second;
        snapshot.modified = entry.modified;
        snapshot.blobs = std::move(payload);
        snapshots.append(std::move(snapshot));
    }

    if (!warnings.isEmpty())
        why = warningText(warnings);
    return snapshots;
}

}

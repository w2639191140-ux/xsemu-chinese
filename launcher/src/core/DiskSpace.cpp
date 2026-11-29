#include "DiskSpace.h"

#include "Format.h"

#include <QDir>
#include <QFileInfo>
#include <QStorageInfo>

namespace DiskSpace {

namespace {

FreeBytes& override()
{
    static FreeBytes f;
    return f;
}

QString existingAncestor(const QString& path)
{
    QString p = QDir::cleanPath(QDir::fromNativeSeparators(path));
    while (!p.isEmpty() && !QFileInfo(p).isDir()) {
        const QString up = QFileInfo(p).path();
        if (up == p)
            break;
        p = up;
    }
    return p;
}

}

qint64 freeBytes(const QString& path)
{
    if (override())
        return override()(path);
    const QStorageInfo info(existingAncestor(path));
    return info.isValid() ? info.bytesAvailable() : -1;
}

void setFreeBytesFunction(FreeBytes f) { override() = std::move(f); }

Check checkRunnerFolder(const QString& dir)
{
    Check c;
    c.freeBytes = freeBytes(dir);
    const QStorageInfo info(existingAncestor(dir));
    c.drive = QDir::toNativeSeparators(info.isValid() ? info.rootPath() : QDir::rootPath());
    if (c.freeBytes < 0) {
        c.text = QStringLiteral("%1 上的可用空间未知。").arg(c.drive);
        return c;
    }
    c.low = c.freeBytes < kRunnerLowBytes;
    c.text = c.low ? QStringLiteral("%2 上只有 %1 可用空间。源码构建会将 Rust、源码和构建输出保留在此处；可用空间低于 %3 时，构建可能中途空间不足。")
                         .arg(Format::bytes(c.freeBytes), c.drive, Format::bytes(kRunnerLowBytes))
                   : QStringLiteral("%2 上剩余 %1").arg(Format::bytes(c.freeBytes), c.drive);
    return c;
}

}

#pragma once
#include <QByteArray>
#include <QDateTime>
#include <QMap>
#include <QString>
#include <functional>
namespace Saves {
using Progress = std::function<void(qint64 done, qint64 total)>;
struct Snapshot {
    QString name;
    QString display;
    QDateTime modified;
    QMap<QString, QByteArray> blobs;
};
struct Package {
    QString sourceRunner;
    QString installedGameVersion;
    Snapshot snapshot;
};
}

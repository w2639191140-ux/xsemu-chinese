#pragma once

#include "SaveStore.h"

class AppSettings;

namespace SaveTransfer {

struct Target {
    QString runner;
    QString root;
    std::optional<SaveStore::Format> format;
};

struct Backup {
    QString path;
    QDateTime modified;
    QString slot;
};

const QString& titleId();
QList<Target> targets(const AppSettings& settings);
QList<Backup> backups(const Target& target, const QString& launcherData);
bool install(const Target& target, const Saves::Snapshot& snapshot, const QString& launcherData,
             const Saves::Progress& progress, QString* error);
bool restore(const Target& target, const Backup& backup, const QString& launcherData,
             const Saves::Progress& progress, QString* error);

}

#pragma once

#include "SaveData.h"

#include <QList>
#include <optional>

namespace SaveImport {

std::optional<QList<Saves::Snapshot>> read(const QString& path, const Saves::Progress& progress, QString* error);

}

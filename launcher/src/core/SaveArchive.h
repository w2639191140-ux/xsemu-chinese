#pragma once

#include "SaveData.h"

#include <optional>

namespace SaveArchive {

bool write(const QString& zipPath, const Saves::Package& package, const Saves::Progress& progress, QString* error);
std::optional<Saves::Package> read(const QString& zipPath, const Saves::Progress& progress, QString* error);

}

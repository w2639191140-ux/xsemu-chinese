#pragma once

#include "SaveData.h"

#include <QList>
#include <QString>
#include <optional>

namespace SaveWgs {

// Reads one WGS profile directory: the folder that holds containers.index and its GUID container
// folders. The read is local and read-only. Blobs are opened only from that directory, and nothing
// is written, fetched, decrypted or repaired.
//
// Each returned Snapshot is one complete container, in containers.index order:
//   name      the index's first container name
//   display   the second container name when it is non-empty, otherwise the first
//   modified  the container FILETIME from the index, in UTC (invalid when the file stores zero)
//   blobs     the container's logical blob names mapped to their exact local bytes
//
// Returns std::nullopt when the directory, containers.index or its documented version-14 layout is
// invalid. When the index is valid but individual containers cannot be read in full, for example a
// cloud-only container or a container with a missing blob, those containers are omitted and *error
// describes what was skipped. A returned list with an empty *error is a complete read.
std::optional<QList<Saves::Snapshot>> read(const QString& providerDirectory, QString* error);

}

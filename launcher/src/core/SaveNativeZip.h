#pragma once

#include "SaveData.h"

namespace SaveNativeZip {

// Extracts a native save ZIP (the kind a runner's save folder is zipped into) below
// emptyScratchDirectory. The caller must pass an existing, empty, private directory that it owns;
// nothing is written anywhere else. Stored and Deflated entries, directory records and UTF-8 names
// are accepted; names that are not valid UTF-8 are read as single-byte Latin-1, and ZIP64 archives
// are rejected. Entries are validated before the first write: paths are normalised and confined,
// Windows device names, links, non-regular entries, encryption and duplicates are rejected, and
// CRCs, entry count, per-entry size and total size are bounded (4096 entries, 256 MiB per file,
// 512 MiB total and archive). progress counts uncompressed bytes written. On failure the scratch
// directory may hold partial output and the caller should delete it.
bool extract(const QString& archivePath, const QString& emptyScratchDirectory,
             const Saves::Progress& progress, QString* error);

}

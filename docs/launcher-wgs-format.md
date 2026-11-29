# Xbox connected-storage import format

`SaveWgs::read` decodes the connected-storage directory that the Xbox app and PC Game Pass keep
under `%LOCALAPPDATA%\Packages\<package>\SystemAppData\wgs\<profile>\`: `containers.index`, one
`<GUID>` folder per container, `container.<N>` in each folder, and the blob files named by GUID.
It is a local, read-only decoder. It never writes, fetches from the cloud, decrypts, repairs or
invents a blob.

## Sources used

- Fr33dan/GPSaveConverter, wiki page *Xbox Save Format* (read 2026-11-28):
  https://github.com/Fr33dan/GPSaveConverter/wiki/Xbox-Save-Format
  The header, per-container entry, `container.N` table, string and FILETIME encodings, GUID byte
  order, sync-state meanings, and the rule that `N` is a write counter.
- Xbox One Research Wiki, *Savegames* (read 2026-11-28):
  https://xboxoneresearch.github.io/wiki/games/savegames/
  Used as a cross-check for the `containers.index` and `container.N` field families, the Blob,
  Json and Config blob types, and the connected-storage location on a console. Its offset table is
  older and less precise than the sources below (it omits one header field and describes the final
  size as `uint32 size + uint32 unknown`); it was not used to invent an offset.
- Independent parsers, all read 2026-11-28:
  - LukeFZ/XblContainerReader, `LibXblContainer/Models/ContainerIndexMetaData.cs`,
    `ContainerIndexEntry.cs`, `BlobRecord.cs`, and the Windows/Xbox filename formats.
    https://github.com/LukeFZ/XblContainerReader
  - zencq/libNOM.io, `libNOM.io/PlatformMicrosoft/PlatformMicrosoft_Initialize.cs` and
    `PlatformMicrosoft_Write.cs` (format 14, 0x10000000 footer, 128-byte blob identifier).
    https://github.com/zencq/libNOM.io
  - Z1ni/XGP-save-extractor, `main.py` (header, entry, blob-record and missing-file handling).
    https://github.com/Z1ni/XGP-save-extractor
  - lcacheux/GamePassSaveConverter, Kotlin `ContainersIndexParser.kt` and `ContainerParser.kt`.
    https://github.com/lcacheux/GamePassSaveConverter
  - CrystalFerrai/AbioticSavePlatformConverter, `Xbox/XBoxContainerIndex.cs` and
    `Xbox/XBoxContainer.cs` (format 14, GUID names, 8-byte size).
    https://github.com/CrystalFerrai/AbioticSavePlatformConverter

The container-and-blob model itself is Microsoft's XGameSave API. The 256 MiB title quota used as
the byte bound is documented by the Xbox GDK game-save pages.

The header's final `0x10000000` field is read to reach the entries but is not required to hold that
value. It is a quota constant, not a layout discriminator, and the entry count plus the exact end
of the file are what validate the parse.

## Layout implemented

All integers are little-endian. A text is a `uint32` count of UTF-16 code units followed by exactly
that many UTF-16LE code units. A time is a Windows FILETIME: `uint64` 100-nanosecond steps since
1601-01-01 UTC.

`containers.index`, version 14:

| Field | Type |
| --- | --- |
| Format number, 14 | `uint32` |
| Number of containers | `uint32` |
| Process identifier | text |
| Package / AUMID | text |
| Save last-change time | FILETIME |
| Save sync state | `uint32` |
| Root ID | text (a GUID in most saves; not validated) |
| Constant `0x10000000` | `uint64` |

Each container entry:

| Field | Type |
| --- | --- |
| Name 1 | text |
| Name 2 | text |
| Cloud tag / ETag | text |
| `container.N` number | `uint8` |
| Container sync state | `uint32` |
| Container folder GUID | 16 bytes |
| Container last-change time | FILETIME |
| Unknown, zero | 8 bytes |
| Declared blob size | `uint64` |

In the returned `Saves::Snapshot`, `name` is Name 1, `display` is Name 2 when it is non-empty and
Name 1 otherwise, and `modified` is the entry's FILETIME. `blobs` maps each 128-byte logical name to
the exact bytes of its local file.

`container.N`:

| Field | Type |
| --- | --- |
| Table version, 4 | `uint32` |
| Number of blobs | `uint32` |
| Per blob: name | 128 bytes, UTF-16LE, zero-padded |
| Per blob: cloud copy GUID | 16 bytes |
| Per blob: local copy GUID | 16 bytes |

A GUID is stored in Windows order. The first `uint32`, then two `uint16` groups, are little-endian;
the last eight bytes are in order. This is the order .NET's `new Guid(byte[])` and Python's
`uuid.UUID(bytes_le=...)` read. The Windows folder and blob names are the uppercase 32-digit
`N` form; a console-style name is the uppercase braced `D` form. The decoder accepts either form and
rejects the container if both exist for one ID.

The second GUID in a blob record is the local copy and is the only one resolved to a file. The
first is the cloud copy. If the local GUID is zero or its file is absent, the container is skipped;
the decoder does not fall back to the cloud GUID.

## Variants and limits

- Only `containers.index` format 14 is read. The independent XblContainerReader has version gates
  for formats 7-13, but the other sources do not confirm the older entry layouts, so those formats
  are rejected instead of guessed.
- Both container-folder and blob-file naming forms are accepted: `32HEXUPPER` and
  `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`. This covers Windows WGS directories and decrypted
  console-style exports that use the same index version.
- Container sync state 3 is treated as a deleted tombstone and skipped. Other state values do not
  change the layout or whether a local container is read.
- Only complete containers are returned. A container with a missing folder, a missing or linked
  blob file, a malformed `container.N`, an unsupported table version, duplicate names, or a size
  beyond the bounds is omitted and reported in `*error`. A returned snapshot therefore always holds
  exact local bytes for every blob listed by its container.
- Bounds: index 16 MiB, container table 8 + 1024 * 160 bytes, 4096 containers, 1024 blobs per
  container, 65536 blobs per read, 256 MiB of blob bytes, 255/127/256 UTF-16 code units for the
  container's three texts, and a 64-code-unit blob name.
- Symlinks, junctions and Windows reparse points are rejected on the provider path, container
  folders and blob files. GUID-derived names are the only paths joined to the provider directory;
  logical names are never used as filesystem paths.
- A zero FILETIME becomes an invalid `QDateTime`. Blob content is returned as stored, including
  game-encrypted content; the decoder does not try to recognise or decrypt it.

## Known differences from other exports

- A retail console keeps connected storage inside the encrypted `ConnectedStorage-retail` XVD.
  Getting plain files out of that volume is a separate problem. A decrypted console tree may use
  the braced GUID names and the same `container.N` table, but if it uses a different
  `containers.index` version, omits the index, or uses the `u_<user>_<title>` dump layout without a
  matching index, this decoder cannot read it and says why.
- The Xbox One Research Wiki describes the last entry fields as an unknown `uint64` followed by a
  32-bit size and an unknown `uint32`. Format 14 parsers read an unknown `uint64` followed by a
  64-bit size. With the 256 MiB bound, the high 32 bits of that size are zero in every entry this
  decoder accepts, so the wiki's size-plus-padding description and the 64-bit description agree in
  practice.
- Sources disagree on the names of sync states 2, 4 and 5 (GPSaveConverter and libNOM call 5
  created; XblContainerReader's enum calls 4 created and 5 modified). Only state 3 (deleted) is
  acted on, because every source agrees on it and it is the only value that changes which
  containers should be read.
- The cloud tag is parsed only to advance the entry. Updates to the index, upload state and any
  write-back rules are deliberately out of scope.

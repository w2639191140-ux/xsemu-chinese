# miniz

Vendored copy of [miniz](https://github.com/richgel999/miniz), used by the launcher to read the
native save ZIP a runner produced and to decompress its Deflate entries.

| | |
|---|---|
| Upstream | https://github.com/richgel999/miniz |
| Version | 3.1.2 |
| Commit | `77d0dce8627735138c51770d1799a1ef48f2117d` (2026-07-01, "Increment version and update changelog") |
| Licence | MIT (upstream `LICENSE`, copied beside this file). The header also carries an Unlicense/public-domain dedication; either is compatible with GPL-3.0-or-later. |
| Files | `miniz.c`, `miniz.h`, `LICENSE` |

`miniz.c` and `miniz.h` are the upstream amalgamation, not hand-edited. They were produced from the
tag above with upstream's own build option:

```sh
git clone --depth 1 --branch 3.1.2 https://github.com/richgel999/miniz
cmake -S miniz -B miniz/_build -DAMALGAMATE_SOURCES=ON -DBUILD_TESTING=OFF
cp miniz/_build/amalgamation/miniz.c miniz/_build/amalgamation/miniz.h launcher/third_party/miniz/
```

SHA-256 of the files in this directory:

```text
e2c1aeb66eef9191d8c3feb164db2def2335a61d039bf04ed849f6b042433b30  miniz.c
b53b62ed122e559b8f679e3cb787a0b0035fe87a58f909da0e44931678f4e85f  miniz.h
0115478d567121238cf6cc1c0c361926cf07a49d9e4c9e66da97fac6a01646b3  LICENSE
```

No local changes are carried in the vendored sources. `launcher/CMakeLists.txt` builds them as a
private static library with `MINIZ_NO_STDIO`, `MINIZ_NO_TIME`, `MINIZ_NO_DEFLATE_APIS` and
`MINIZ_NO_ZLIB_COMPATIBLE_NAMES`: the launcher reads its archive through Qt file I/O (so Unicode
Windows paths work), keeps no ZIP timestamps, and never compresses.

# Local platform decoder shim (M3-05)

A standalone local executable for Peekaboo's optional codec host route. It speaks
the same `ping` / `info` / `decode` line-JSON protocol as `packs/codec`, and the
CLI/MCP prefer it over the pure-Rust `codec` pack when installed (platform
decoders are preferred where they exist). It performs **no network access**,
ships **no model weights**, and writes a bounded PNG proxy only.

- **macOS 11+:** `bash packs/platform-codec/build.sh` builds
  `peekaboo-platform-codec.swift` against the system ImageIO framework. `ping`
  probes `CGImageSourceCopyTypeIdentifiers()` and reports only the formats the OS
  actually declares (HEIC, AVIF, RAW, WebP, GIF, TIFF, BMP, ICO, PSD, …).
- **Windows 10/11:** `powershell -File packs\platform-codec\build.ps1` compiles
  `peekaboo-wic.cs` against the system .NET Framework and Windows WIC. `ping`
  probes the installed WIC decoders (HEIF/HEVC, AV1, JPEG XL and Raw Image
  extensions are optional Store additions); a missing extension is omitted from
  the capability list so the viewer degrades to `unsupported_format`.
- **Linux:** no single system decoder for these families; use
  `bash packs/codec/build.sh` instead.

The host route is also usable with any custom local executable via
`PEEKABOO_CODEC_BIN`. See `docs/CODECS.md` for the protocol, budget and licence
isolation rules.

# hisiflash (library) Changelog

All notable changes to the `hisiflash` library crate are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this crate follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Added data-driven `ChipProfile` records for WS63, WS53, HI21xx, HI3322,
  HI3372, NB17/NB18, SOCMN2, SW21, and BS20/BS21/BS22/BS26/BS27A variants.
  Profiles carry protocol, serial/readback/USB availability, validation status,
  AT reset metadata, and recommended baud rates.
- Added `FlashOptions` with four erase modes (`Normal`, `EraseAll`, `NoErase`,
  `Maintenance`), 1024/2048/4096/8192-byte YMODEM send packets, a validated
  1–30 ms control interval, and `Auto`/`Always`/`Never` pre-handshake reset
  policies.
- Added safe FWPKG command planning for ordinary flash, ROM, eMMC, factory,
  NV, version, and OTP/eFuse partitions. OTP/eFuse programming is denied unless
  `allow_irreversible` is explicitly enabled.
- Added WS63 `UploadData (0xB4)` and a streaming YMODEM-1K receiver with CRC,
  duplicate-block handling, retransmission, exact-length trimming, timeout,
  cancellation, EOT, and final empty-block handling.
- During the SEBOOT handshake, profiles with an AT reset command now make
  best-effort attempts at the profile-specific baud. `Auto` falls back to the
  handshake/manual-reset flow; `Always` fails when no safe command is configured.
- Added typed `Error::CommandRejected { result, status }` so callers can
  distinguish a CRC-valid device rejection from transport and framing failures.
- Library FWPKG flashing now verifies the package header/table CRC by default
  before LoaderBoot transfer. Explicit unchecked workflows can disable this
  through `FlashOptions::verify_fwpkg_crc`; the CLI maps `--skip-verify` to it.

### Changed
- BS25 now fails fast as unavailable because it requires an unimplemented
  TypeSix backend; it is no longer routed through the WS63 SEBOOT backend.
- USB DFU availability is explicitly `Unavailable` for every current profile.
- Capability availability and validation status are separate. WS63 is
  `ProtocolTested`; other selectable shared-SEBOOT profiles are `Configured`.
  Neither status claims hardware-in-the-loop validation.

### Fixed
- Accept CRC-valid WS63 handshake acknowledgements whose device status byte is
  non-zero (including the captured `0xA5` ROM response) when the result byte is
  successful.
- Continue Boot ROM handshakes immediately after AT reset, retry AT roughly once
  per second while disconnected, and use a temporary 10 ms serial read timeout
  so the reset handshake window is not lost to the normal one-second timeout.
- Preserve partial handshake acknowledgements across serial reads and retain
  trailing LoaderBoot input, including acknowledgements interleaved with AT
  echo or boot output.
- Automatically lower the active transfer baud rate and retry non-interrupted
  partition downloads when a YMODEM/SEBOOT transfer fails, improving reliability
  on unstable USB-serial links.
- In `--late-baud` mode, declare the default 115200 baud in the Boot ROM
  handshake and defer the target baud until LoaderBoot is running. Previously
  the device switched early while the host stayed at 115200, losing YMODEM's
  initial `C` request.

### Compatibility
- Breaking: `SebootFrame::download_flash_image` now accepts `FlashFormat`
  instead of a boolean ROM flag, and `SebootFrame::download_nv` accepts `NvFlag`
  instead of a boolean erase flag. This preserves all documented wire values,
  including ROM (`2`), eMMC (`3`), and maintenance NV (`2`).
- Breaking safety hardening: `ImageType` no longer implements the fail-open
  `From<u32>` conversion. Use `ImageType::try_from`; values `0..=17` are mapped
  explicitly and every other value is rejected.
- Breaking safety hardening: `ChipFamily::from_name` now accepts only broad
  family names. Resolve exact products such as `bs21` with `find_chip_profile`
  so product-specific AT-reset metadata is not discarded.
- Additive: `FlashFormat`, `NvFlag`, and `ImageType` are re-exported from both
  `hisiflash::protocol` and the crate root.

## [0.4.0] - 2026-04-28

### Added
- Experimental shared-serial flashing support for BS2X and BS25 targets via the common SEBOOT transport.
- `MonitorSession::from_serialport(port, baud_rate)` — builds a monitor session from an already-open serial handle; sets baud rate, timeout, and flushes buffers.
- `Port::into_monitor_session(self, baud_rate)` — surrenders the underlying transport to a `MonitorSession` without closing and reopening the file descriptor. `NativePort` provides a real implementation; other ports return `Err(Unsupported)` by default.
- `Flasher::into_monitor(self: Box<Self>, baud_rate)` — consumes the flasher and yields a `MonitorSession`, enabling zero-gap `flash → monitor` transitions. `Ws63Flasher` provides a real implementation; other flashers return `Err(Unsupported)` by default.

### Changed
- SEBOOT stage transitions now preserve prefetched serial bytes across LoaderBoot and partition downloads.
- Post-transfer device readiness handling now waits for the next SEBOOT ACK before continuing on BS2X-style flows.

### Fixed
- Fixed BS21E flashing failures caused by mixed ACK and C responses during YMODEM session shutdown.
- Fixed loss of trailing SEBOOT response bytes when the finish-block ACK and next frame arrived in the same serial read.

### Compatibility
- Additive: new trait methods have default implementations; existing code compiles unchanged.

## [0.3.0] - 2026-03-06

### Added
- Host discovery APIs:
  - `discover_ports`
  - `discover_hisilicon_ports`
  - `auto_detect_port`
- Native monitor primitives:
  - `MonitorSession`
  - `split_utf8`
  - `drain_utf8_lossy`
  - `clean_monitor_text`
  - `format_monitor_output`
- Explicit cancellation context with interrupt propagation mechanism:
  - `set_interrupt_flag` / `clear_interrupt_flag` / `was_interrupted`
  - Support for Ctrl+C interruption during long-running operations

### Changed
- `format_monitor_output` now normalizes standalone `\r`/`\n` line endings more consistently.
- Non-timestamp formatting path now keeps `at_line_start` state aligned with emitted output.
- Monitor text-processing flow was hardened for mixed UTF-8/invalid-byte streams in long-running sessions.
- `Port` trait's `read_cts` and `read_dsr` methods now accept mutable reference to satisfy `serialport` crate requirements.

### Compatibility
- Changes are additive with behavior refinements in monitor text formatting/output helpers.

## Historical Notes

- Prior history was tracked in workspace root `CHANGELOG.md` and mixed CLI/lib changes.

## Release Workflow Template

When preparing a library release, use this consistent workflow:

1. Move finished entries from `Unreleased` into a new version section:

  ```markdown
  ## [0.2.1] - YYYY-MM-DD

  ### Added
  - ...
  ```

2. Keep `Unreleased` at the top and empty (or only future items).
3. Ensure `hisiflash/Cargo.toml` version matches the new section.
4. Call out API-compatibility impact explicitly (`Compatibility` section).
5. Add/refresh compare links at the bottom when tags are created.

# Changelog Index

This workspace now keeps changelogs **per crate**:

- CLI crate changelog: [hisiflash-cli/CHANGELOG.md](hisiflash-cli/CHANGELOG.md)
- Library crate changelog: [hisiflash/CHANGELOG.md](hisiflash/CHANGELOG.md)

## Unreleased P0/P1 summary

- Data-driven concrete chip profiles now separate protocol selection, serial/readback/USB availability, reset metadata, recommended baud, and validation status.
- WS63-style FWPKG flashing now supports four erase modes, 1/2/4/8 KiB YMODEM send packets, a 1–30 ms control interval, explicit reset policies, and a default-deny OTP/eFuse write gate.
- The CLI adds bounded WS63 flash readback with exact-length YMODEM-1K receive and atomic no-clobber output publication.
- BS25 is recognized but deliberately unavailable until a TypeSix backend exists. USB DFU is unavailable for every current profile.

Validation status in this release is evidence-bounded: `ProtocolTested` means host-side protocol/CLI tests, not hardware-in-the-loop validation. No profile is documented here as `HardwareValidated`.

## Notes

- `v1.0.0` has **not** been published yet.
- The CLI is currently on pre-release versions (`1.0.0-alpha.x`).
- Historical entries previously mixed CLI and library changes in this root file;
	ongoing updates are now maintained separately for clearer SemVer tracking.

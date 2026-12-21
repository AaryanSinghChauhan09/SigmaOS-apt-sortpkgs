# Changelog

## Unreleased

### Added

- ship changelog.Debian.gz in .deb payload (2026-12-20, `932cab6`)
- dpkg-deb packaging for the SigmaOS Debian overlay (2026-12-19, `e5205e7`)
- faithful port of apt 2.8.x apt-sortpkgs (2026-12-10, `c285ef7`)
- real apt-sortpkgs CLI over sort_packages() (2026-12-04, `9091578`)

### Fixed

- strip ELF payload and repair changelog test (2026-12-20, `28cc271`)
- reference common-licenses/GPL-3 in copyright (2026-12-20, `f3e1370`)
- complete hammerhead-title parity fixes, forbid(unsafe_code), clippy, and integration tests (2026-12-09, `fa8de1c`)
- close Debian parity & test gaps and update STATUS.md (2026-12-09, `ecb4502`)

### Changed

- make deb_version_cmp pub + fix '-0' revision edge (2026-12-09, `1881c56`)
- drop unused Ordering import (2026-12-09, `8806af9`)
- apt-sortpkgs: sort versions per deb-version(7), not lexicographically (2026-12-09, `03f8fa1`)
- Remove wiki staging files (docs live in GitHub Wiki) (2026-11-21, `4f0e9c6`)

# SigmaOS-apt-sortpkgs — Status, Connections & AI Agent Development Rules

> **Last Inspected:** 2026-12-08 | **Component ID:** `sigmaos-apt-sortpkgs` | **License:** `GPL-3.0-or-later`

## 1. Current Working Status

- **Description:** Debian Packages-file deb822 stanza parser and deterministic sorter (apt-sortpkgs-inspired).
- **Working State:** **Implemented & Tested**
- **Component Metadata:** Name `SigmaOS-apt-sortpkgs` · Version `0.1.0` · Kind `package_manager` · Category `Package Management`
- **Declared Maturity:** `Implemented` | **Active Registry (`COMPONENTS-ACTIVE.toml`):** No
- **Test Evidence:** Compiles and passes AAA unit tests
- **Next Milestone:** Hardware and runtime integration
- **Primary Language & Build:** `Rust` (`Cargo.toml`)
- **Codebase Footprint:** 4 source file(s), 2204 non-empty LOC, 1 dedicated test file(s), Unit/Inline Tests: Yes
- **Rust Safety Guard:** Enforces `#![forbid(unsafe_code)]`
- **Cargo Crates:** `thiserror`
- **CI Workflows:** `ci.yml`, `component-ci.yml`
- **Git State:** Branch `main` · Remote `https://github.com/AaryanSinghChauhan09/SigmaOS-apt-sortpkgs.git` · Last Commit: `488b3ab (2026-12-09) chore: regenerate agent status` · Dirty Paths: 2

## 2. Connection Status (SigmaOS Fleet Interconnectivity)

- **Provides:** apt-sortpkgs, sigmaos-apt-sortpkgs
- **Consolidation / Suite Status:** Consolidated into suite `apt` (`SigmaOS-daemon-apt`)
- **Fleet Control Plane (`SigmaOS`):** `tools-sigmaos.sh` Present · `AGENTS.md` Present · `COMPONENTS.toml` Registered
- **GitHub Wiki Staging (`wiki/`):** Present & Clean
- **Reverse Dependents (0):** None
- **Declared Dependencies (0, 0 unresolved):**
- None declared (`depends_on = []`).

## 3. AI Agent Rules for Future Development

### 3.1 Core SigmaOS Engineering Rules (Mandatory)

- **No Demo & No Stub:** Every scaffold or placeholder must be upgraded to real, tested, production-ready code. Never leave `todo!()`, `unimplemented!()`, or dummy outputs.
- **SigmaOS Identity Only:** Shipped code, comments, UI strings, and docs must carry SigmaOS identity only — never reference upstream/external project names in shipped code or UI.
- **Verification Gate:** Before marking any change done:
  - Enforce `#![forbid(unsafe_code)]` in crate root (`src/lib.rs` / `src/main.rs`).
  - Run `cargo fmt --all -- --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo build`, and `cargo test`.
- **Testing Standard (AAA + FIRST):** Write Fast, Isolated, Repeatable, Self-Validating, Timely tests using Arrange-Act-Assert, including deterministic failure-path tests.
- **Security & Git Hygiene:** Single `main` branch (feature branches only for tested work, merged after tests pass). Never commit secrets/keys/tokens; use env vars or SigmaOS secret manager. Maintain `GPL-3.0-or-later` licensing and SOLID/DRY/KISS/YAGNI principles.
- **Registry Sync:** Keep `COMPONENT.toml` truthful and run `make verify` in `SigmaOS` when changing `[contract]` `provides` or `depends_on`.

### 3.2 Domain-Specific Rules (Package Management, Build Systems & ISO/Installer)

Architectural and reliability patterns inspired by mature open-source components in this domain:

- **Comparable Open-Source Inspirations:** pacman & libalpm (atomic package transactions & lockfiles); Nix & Cargo (reproducible, content-addressed build graphs); archiso & Calamares (live-ISO pipelines & defensive installers).

- Guard all destructive disk/package operations behind explicit `--dry-run` / confirmation checks and transaction lockfiles.
- Verify cryptographic signatures/checksums before extracting or installing artifacts; fail closed on mismatch.
- Keep builds reproducible and chroot-clean without relying on host-mutable global state.
- Validate shell pipelines with `bash -n`, `set -euo pipefail`, and QEMU/container smoke tests where applicable.

## 4. Future Development Plan (Open-Source Inspired Roadmap)

### 4.1 Immediate Actions (Stabilize & Verify)

- [x] Add `#![forbid(unsafe_code)]` to the crate root and verify `cargo clippy -- -D warnings` passes.
- [ ] Deliver declared next milestone: Hardware and runtime integration.

### 4.2 Architecture & Feature Roadmap (Package Management, Build Systems & ISO/Installer)

1. Implement atomic, lockfile-guarded transactions with pre/post-transaction hooks and rollback snapshots (pacman/Nix pattern).
2. Enforce cryptographic signature + SHA-256/BLAKE3 manifest verification across all build and install pipelines.
3. Wire reproducible chroot/container builds and QEMU boot/install smoke tests into CI.

## Debian-track readiness (agent guide)

This component ships as a `sigmaos-*` `.deb` in the `trixie-sigmaos` apt
overlay: `scripts/build-deb.sh` builds it, `tests/build-deb.sh` verifies
control fields/payload, and the `deb-lintian` CI job gates on lintian
errors. Open release gates before it is "ready to use" on installed
systems:

1. **Signed publish** — the `.deb` must be ingested into the
   `trixie-sigmaos` reprepro suite by `SigmaOS-pkgs-deb`
   (`publish-deb.sh`) with a maintainer-held GPG signing key
   (`SIGMAOS_DEB_SIGN_KEY` from CI secrets, never committed).
2. **Repo hosting** — the suite must be served over HTTPS and referenced
   via `SIGMAOS_DEB_REPO_URL` when building the Debian live image.
3. **Installed-system verification** — `apt install sigmaos-*` on a
   clean trixie system; `piuparts` install/upgrade and `autopkgtest`
   smoke (`--help`, exit codes) are still TODO in CI.
4. **Parity upkeep** — keep differential tests vs the reference tool
   current as Debian point releases land; bump `COMPONENT.toml`
   `next_milestone` when a gate flips.

<!-- sigmaos-whats-next:begin -->

## What's next

- **Declared maturity:** `Implemented`
- **Next milestone:** Hardware and runtime integration
- **Test evidence:** cargo test; tests/build-deb.sh: dpkg-deb pack + --help; **differential sweep 84/84** vs `apt-sortpkgs 2.8.4` — all 42 system `Packages` indices byte-identical in both binary and `-s` source mode (stdout+stderr+rc), plus edge cases (missing fields, CRLF rejection, empty Package, stdin `-`, multi-file, `-c`/`-o` passthrough, error paths rc=100)
- Declared next milestone: Hardware and runtime integration
- Differential parity vs the reference is verified; remaining work is wiring the component into the ISO image / dependent suites and re-running the sweep on apt point releases.
- Agent entry points: `AGENTS.md` (rules), `STATUS.md` (current state + fleet connections), `COMPONENT.toml` (contract), `wiki/` (full docs).

<!-- sigmaos-whats-next:end -->

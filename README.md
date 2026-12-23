# SigmaOS-apt-sortpkgs

`apt-sortpkgs`-compatible Packages/Sources stanza sorter for SigmaOS — deterministic deb822 stanza ordering for index files.

- **Category:** Package Management
- **Engine:** package_manager
- **Language:** Rust

## Usage

```sh
apt-sortpkgs [options] < Packages > sorted   # sort stanzas
apt-sortpkgs -s|--source < Sources > sorted
```

Byte-oriented stdin→stdout filter (no unsafe code); `-s/--source` selects source-index ordering rules.

## Build & Test

```sh
cargo build
cargo test
cargo clippy -- -D warnings
cargo fmt --check
```

Tests follow AAA pattern; where the component mirrors a standard Debian
tool, output is verified byte-identical against the reference
implementation.

## Packaging

`scripts/build-deb.sh` builds the binary with cargo and packs it as
`sigmaos-apt-sortpkgs_<ver>_<arch>.deb` via `dpkg-deb` for the SigmaOS Debian
overlay (`SigmaOS-pkgs-deb`, suite `trixie-sigmaos`). The binary
installs as `/usr/bin/sigmaos-apt-sortpkgs` — deliberately **not** the
upstream archive name — so it cannot collide with the corresponding
Debian package. `tests/build-deb.sh` verifies the package. Flags:
`--debug`, `--output=DIR`, `--version=VER` (default `0.1.0-1` from
`Cargo.toml`).

## Debian-track readiness

Ships as `sigmaos-apt-sortpkgs` in the `trixie-sigmaos` apt overlay — open
release gates (signed publish, HTTPS hosting, installed-system
verification) are tracked in `STATUS.md` "Debian-track readiness".

## What's next

- Declared next milestone: Hardware and runtime integration
- Differential parity vs the reference `apt-sortpkgs` is verified
  (84/84 real `Packages` indices byte-identical, both sort modes);
  remaining work is ISO/dependent-suite wiring and re-verification on
  apt point releases.
- Agent entry points: `AGENTS.md` (rules), `STATUS.md` (current state + fleet connections), `COMPONENT.toml` (contract), `wiki/` (full docs).

## See Also

- [SigmaOS-pkgs-deb](https://github.com/AaryanSinghChauhan09/SigmaOS-pkgs-deb) — overlay publish pipeline
- [SigmaOS-apt](https://github.com/AaryanSinghChauhan09/SigmaOS-apt) — apt front-end
- [SigmaOS-dpkg](https://github.com/AaryanSinghChauhan09/SigmaOS-dpkg) — dpkg core

# AGENTS.md — SigmaOS-apt-sortpkgs

## Build & Test

```sh
cargo build
cargo test
cargo clippy -- -D warnings
cargo fmt --check
```

## Rules

- No unsafe code (`#![forbid(unsafe_code)]`).
- No hardcoded secrets — env vars or secret manager only.
- GPL-3.0-or-later. SigmaOS identity only; no upstream project references.
- Single `main` branch; feature branches only for work needing tests.
- Tests follow AAA pattern.
- Component manifest: `COMPONENT.toml`. Interconnect: `tools-sigmaos.sh`.

## Component notes

- `apt-sortpkgs(1)`-compatible Packages/Sources index sorter: binary
  mode sorts by Package/Version/Architecture, `-s` by Source/Package/
  Version, preserving stanza field order and rejecting malformed input
  with the same diagnostics/exit codes as the reference.
- Differential-verified vs `apt-sortpkgs 2.8.4`: 84/84 real `Packages`
  indices byte-identical (stdout+stderr+rc) in both modes, plus edge
  cases (missing fields, CRLF, empty Package, stdin `-`, `-c`/`-o`).
  Re-run the sweep on apt point releases.

## Repository Skill

- Read `.agents/skills/sigmaos-apt-sortpkgs-maintenance/SKILL.md` before changing code, tests, manifests, or documentation.
- Also load `~/.agents/skills/sigmaos-universal-component-maintenance/SKILL.md` (universal rules for all SigmaOS repos).
- Also load `~/.agents/skills/sigmaos-engineering-principles-extended/SKILL.md` (domain-specific rules).
- Also load `.agents/skills/sigmaos-debian-mint-parity/SKILL.md`, `.agents/skills/sigmaos-testing-and-verification/SKILL.md`, and `.agents/skills/sigmaos-docs-wiki-and-security/SKILL.md`.

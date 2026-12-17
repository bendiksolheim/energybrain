# energybrain — working rules for Claude Code

## Where things are documented

- [README.md](README.md): what energybrain is, how it decides, and an index of everything
  below.
- `crates/<crate>/README.md`: what each crate does, how it works and why it's built that way.
  Detail for a module goes in its `//!` docs.
- `docs/`: guides that span crates.
  - [running.md](docs/running.md)
  - [development.md](docs/development.md): commands, tests, coverage gotchas, lints, toolchain,
    dependencies, releases
  - [house-plan.md](docs/house-plan.md)
  - [architecture/](docs/architecture/README.md)
- [`docs/config.example.toml`](docs/config.example.toml): every config key, with made-up
  example devices, topics and tariff.
- [ROADMAP.md](ROADMAP.md): what isn't built, and assumptions not yet verified.

Read the READMEs of the crates a task touches before changing them.

## Commands

- `just check`: fmt check, clippy (`-D warnings`), all tests, the coverage gate and the wasm32
  checks. Must be green before every commit.
- `just test`, `just cov`: tests only; the coverage gate only.
- `just arch`: render `docs/architecture/` and show it (kitty graphics, a new Rex tab inside
  Rex).

## Non-negotiables

- **100 % line coverage, enforced.** Only `main.rs` files and `crates/web/` are excluded. No
  coverage-exclusion attributes and no `cfg(coverage)`: if something can't be tested,
  refactor it.
- **`energybrain-core` is pure:** no tokio, no I/O, no reading the system clock. Time always
  comes in as an argument.
- **Units:** physical quantities use the unit newtypes (`Kw`, `Kwh`, `Celsius`, …), never a
  bare `f64`, across module boundaries.
- **Time:** timestamps are stored in UTC. Local time (`Europe/Oslo` by default) is used only
  through `LocalCalendar`, for hour and day bucketing. Test DST days explicitly.
- **No `_ =>` catch-all arms** on `Input`, `Output`, `ProposalKind` or `Device`.
- **Never write in `Observe` or `Off` mode.** One exception, agreed with the user: leaving
  `Active` (and shutting down) first restores every device we changed, as the last act of
  `Active`; a heat pump's restore is then sent once more, as every heat pump command is.
  Every setpoint decision carries reasons.
- **Code rules:** `unsafe_code = "forbid"`, and library crates use `thiserror`. No
  `unwrap()`/`expect()` in non-test code unless the invariant is documented in a comment
  right next to it.
- **Dependencies:** add one only with a reason, recorded in the README of the crate that uses
  it.
- **Nothing about the user's house is in the repo,** not in code, tests or docs:
  - its rooms, devices, topics, measured values, tariff, addresses and credentials live only
    in the gitignored config;
  - examples and test fixtures are made up and generic, never this house in disguise;
  - HAN fixtures carry a fake meter serial;
  - the real house plan lives in the database.

## Documentation rules

- **A change updates the docs that describe it in the same commit:** the crate README, module
  docs, `docs/config.example.toml`, a guide, the architecture diagrams.
- **Architecture diagrams.** When crates, `Input`/`Output` kinds, the engine pipeline or
  external systems change, update `system.d2`/`engine.d2`, run `just arch`, and commit the
  `.d2` and `.svg` files together.
- **Docs describe the present.** No history ("was", "now", "replaces", "no longer"), no
  milestone ids, no links to plans. Git history keeps the past.
- **The "why" sits next to the "what"**, in the README of the crate it concerns. A reason
  that spans crates goes in `docs/development.md`.
- **One home per fact.** Defaults live in `docs/config.example.toml`. Elsewhere, name the key
  and link to the fact rather than copying it.
- **Be exact.** Check every claim against the code, and leave out anything that isn't needed.

## Workflow

- **New features** are planned with the user in the conversation (plan mode) or the PR. Only
  the resulting code and docs are committed; there is no plan file.
- **Commit** each green step with a descriptive message.
- **Unknown facts about the house** (topics, payloads, hardware behaviour): ask the user.
  A fact about a kind of device (how a Z-TRM3 reports, what an IR remote accepts) goes in
  the README of the crate that talks to the device. A fact about this house goes in the
  user's own config, not in the repo.
- **The dev machine also runs the production stack** (7 GB RAM). Cap build jobs, and never
  touch the production containers.

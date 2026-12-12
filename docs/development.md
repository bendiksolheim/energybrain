# Developing energybrain

The design is spread over the crates' READMEs (start with
[energybrain-core](../crates/core/README.md)); the [architecture diagrams](architecture/README.md)
show how they fit. To run energybrain on your machine against a simulated house, see
[dev.md](dev.md).

## Commands

| Command | Does |
|---|---|
| `just check` | fmt check, clippy (`-D warnings`), all tests, the coverage gate and the wasm32 checks. Must be green before every commit; CI runs the same. |
| `just test` | `cargo test --workspace --all-features` |
| `just cov` / `just cov-html` | The coverage gate / an HTML report in `target/llvm-cov/html` |
| `just site` | `cargo leptos build`: the server binary and the web app's bundle in `target/site` |
| `just run [config]` | `just site`, then energybrain with `config/example.toml` (this connects to the real broker) |
| `just dev` | energybrain against the simulated house ([dev.md](dev.md)) |
| `just arch` | Render the architecture diagrams and show them ([architecture](architecture/README.md)) |
| `just icons` | Render the web app's icon PNGs from `crates/web/public/icon.svg` |
| `just skill` | Zip the house-plan skill to `target/skill/house-plan.zip` ([house-plan.md](house-plan.md)) |
| `just docker` | Build the image locally |

On a machine short of memory, cap the parallel compile jobs: `CARGO_BUILD_JOBS=3`, or
`--build-arg JOBS=3` for `docker build`. `[profile.dev] debug = "line-tables-only"` keeps
debug builds small for the same reason.

## Shape of the code

**Functional core, imperative shell.** Every decision is made in the pure, synchronous
`energybrain-core`, which is driven by an explicit clock. Adapters translate the outside world
into typed `Input`s, and `Output`s back into effects. The same split repeats inside crates:

- pure translation or parsing, unit-tested exhaustively (`mqtt::translate`, `easee::api`,
  `han`, `house`, `view`);
- a thin I/O layer, tested against real or fake services.

Core depends on no adapter, and only the app crate knows all the others.

Adding a device kind is a compile error everywhere it must be handled, because nothing
matches `Input`, `Output`, `ProposalKind` or `Device` with `_ =>`.

## Tests

- **Tests live inside each crate**, in `#[cfg(test)]` modules (`src/tests.rs` for larger
  ones), not in `tests/` directories. An integration-test binary links a second instrumented
  copy of the crate, and llvm-cov then reports the functions only one binary calls as
  uncovered.
- **No external services.**
  - MQTT tests run an embedded `rumqttd` broker on a free port, with auth.
  - SQLite tests use in-memory or temporary files.
  - HTTP tests use `tower::ServiceExt::oneshot`.
  - Easee tests run a fake cloud on `axum`.
  - MCP tests run rmcp's own client against the router.
- **Kinds of tests:**
  - unit tests next to the code;
  - `proptest` properties (arbiter bounds, shed permission, hour accounting, DST calendars);
  - core's closed-loop scenarios (`crates/core/src/scenarios.rs`);
  - `insta` snapshots for JSON shapes and the scenarios' decision logs.
- **Snapshots:** run with `INSTA_UPDATE=new`, review each `.snap.new`, then rename it over
  the `.snap`. `cargo-insta` isn't needed.
- **HAN fixtures** are real frames with the meter serial replaced (see
  [han](../crates/han/README.md)). Never commit a real serial, or credentials of any kind.

## Coverage

The gate is `cargo llvm-cov --workspace --all-features --fail-under-lines 100`, ignoring
`main.rs` files (process plumbing only, kept free of branches) and `crates/web/` (markup only;
its logic lives in `energybrain-view` and `energybrain-http`). No coverage-exclusion
attributes and no `cfg(coverage)`: code that can't be tested gets refactored.

The gate checks llvm-cov's *summary*, which adds up each function's own line coverage, so
it can fail where the HTML report shows nothing missed. To find such lines, export
`cargo llvm-cov report --json` and look for functions with zero-count regions. Known causes:

- **A line holding only a `?`** after a closure, e.g. `})?;` closing a `query_map` closure.
  Make the closure a named function, so the `?` shares a line with covered code.
- **A `map_err` closure that never runs.** Use a function path instead (`String::from`).
- **A generic function** is instantiated once per type it is called with, and each instance
  counts separately: a branch only one caller's instance takes shows as missed. Make the
  body non-generic (e.g. box the argument).
- **Stale test binaries** from an older rustc get merged into the report as hundreds of
  missed lines. After switching toolchains, run `cargo llvm-cov clean` (the whole cache, not
  `--workspace`).

## Lints and conventions

- **Lints:** `unsafe_code = "forbid"`, and clippy `pedantic` with a short allow-list
  (workspace `Cargo.toml`).
- **`unwrap()`/`expect()`** are lint errors outside tests. A documented invariant may use
  one, with a local `#[allow]` and the reason in a comment next to it.
- **Time:** `clippy.toml` disallows `Timestamp::now`, `ZonedDateTime::now` and
  `SystemTime::now`. Time comes from a `Clock`, and only `SystemClock` opts out.
- **Errors:** library crates use `thiserror`.
- **Units:** physical quantities cross module boundaries as core's unit newtypes, never as a
  bare `f64`.
- **Empty collections:** assert them as `assert_eq!(x, Vec::<T>::new())`, because
  `clippy::assert_is_empty` rejects the alternatives.

## Toolchain

`rust-toolchain.toml` pins an exact Rust version (with the wasm32 target). CI installs it
with `rustup toolchain install`, and `deploy/Dockerfile` builds on the matching `rust:X.Y`
image.

**Bump all three together, deliberately.** A floating `stable` once let CI pick up a newer
clippy than the local one, so `just check` failed only on CI. `rust-version` in `Cargo.toml`
is the MSRV, which is separate. Every crate stays on the same `jiff` major.

cargo-leptos is pinned too (version and checksum in `deploy/Dockerfile`; see
[web](../crates/web/README.md)).

## Dependencies

| Purpose | Crates |
|---|---|
| Runtime | `tokio`, `futures-util` |
| MQTT | `rumqttc` (tests: `rumqttd`), without TLS |
| HTTPS client (Easee) | `reqwest` with `rustls` and `json` |
| HTTP server | `axum` (tests: `tower`) |
| Web app | `leptos`, `leptos_router`, `leptos_axum`, `wasm-bindgen`, `web-sys`; tool: `cargo-leptos` |
| MCP | `rmcp` |
| Time | `jiff` (with `tzdb-bundle-always`, so `Europe/Oslo` resolves in distroless) |
| Data | `serde`, `serde_json`, `toml`, `rusqlite` (`bundled`) |
| Logging | `tracing`, `tracing-subscriber` |
| Errors | `thiserror` |
| Tests | `proptest`, `insta`, `tempfile` |
| Tools | `cargo-llvm-cov`, `just`, `d2` (diagrams) |

Add a dependency only with a reason, and write that reason in the README of the crate that
uses it. Small things are written by hand instead:

- the HDLC CRC-16;
- the simulator's random number generator;
- the Prometheus text;
- the fake Easee (no mocking crate).

The web app's font is vendored as a file, not added as a dependency.

## Releases

Publishing a GitHub release runs `.github/workflows/release.yml`:

1. It rejects any tag name other than `vN` or `vN-<suffix>`.
2. It runs the CI workflow (`ci.yml`, which includes `just check`) as a gate.
3. It builds `deploy/Dockerfile` (amd64) and pushes it to Docker Hub as
   `<DOCKER_USERNAME>/energybrain`.

| Tag | Pushed as |
|---|---|
| `vN` (one higher than the last; the `v` is optional) | `N` and `latest` |
| `vN-rc.1`, marked as a pre-release | `N-rc.1` only |

It needs these repository secrets, under *Settings → Secrets and variables → Actions*:

- `DOCKER_USERNAME`: the Docker Hub account;
- `DOCKER_PASSWORD`: a Docker Hub access token with *Read & Write* scope.

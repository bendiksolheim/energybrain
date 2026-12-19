set shell := ["bash", "-euo", "pipefail", "-c"]

default: check

# fmt check, clippy, tests and the 100 % line-coverage gate
check:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --all-features -- -D warnings
    cargo test --workspace --all-features
    just cov
    just wasm-check

# The browser half must keep compiling (and linting) for wasm32
wasm-check:
    cargo check --target wasm32-unknown-unknown -p energybrain-view
    cargo clippy --target wasm32-unknown-unknown -p energybrain-web --features hydrate -- -D warnings

# The web app's browser bundle in target/site (and a debug server binary): `cargo leptos build`
site *args:
    cargo leptos build {{args}}

fmt:
    cargo fmt --all

test:
    cargo test --workspace --all-features

# crates/web is the one crate outside the gate
cov:
    cargo llvm-cov --workspace --all-features --fail-under-lines 100 --ignore-filename-regex '(^|/)main\.rs$|(^|/)crates/web/'

# HTML coverage report in target/llvm-cov/html
cov-html:
    cargo llvm-cov --workspace --all-features --ignore-filename-regex '(^|/)main\.rs$|(^|/)crates/web/' --html

run config="config.toml": site
    cargo run -p energybrain -- {{config}}

docker:
    docker build -f deploy/Dockerfile -t energybrain .

# Wait for main's CI on HEAD, tag and push the next vN, follow the release (docs/development.md)
release suffix="":
    scripts/release.sh {{suffix}}

# Commits on HEAD since the latest release (the highest plain vN tag)
unreleased:
    #!/usr/bin/env bash
    set -euo pipefail
    git fetch -q origin --tags
    last="$(git tag -l 'v*' | grep -E '^v[0-9]+$' | sort -V | tail -1)"
    if [[ -z "$last" ]]; then git log --oneline; exit; fi
    n="$(git rev-list --count "$last..HEAD")"
    echo "$n commit(s) since $last:"
    git log --oneline --no-decorate "$last..HEAD"

# The house-plan skill for the Claude app as target/skill/house-plan.zip: upload it
# under Settings → Capabilities → Skills. The example house is copied in from docs/.
skill:
    rm -rf target/skill && mkdir -p target/skill/house-plan/examples
    cp -r skills/house-plan/. target/skill/house-plan/
    cp docs/house.example.toml target/skill/house-plan/examples/
    find target/skill -name __pycache__ -prune -exec rm -rf {} +
    cd target/skill && python3 -c "import shutil; shutil.make_archive('house-plan', 'zip', '.', 'house-plan')"
    @echo "target/skill/house-plan.zip"

# Architecture diagrams (docs/architecture): render, then show with kitty graphics, in a new Rex
# tab when inside Rex. `just arch engine` shows one view.
arch *views="system engine crates": arch-render
    #!/usr/bin/env bash
    set -euo pipefail
    pngs=(); for v in {{views}}; do pngs+=("target/arch/$v.png"); done
    if [ -n "${REX_SESSION:-}" ]; then
      rex window new -s "$REX_SESSION" Architecture -c "{{justfile_directory()}}" --keep-open -- scripts/kitty-show.sh "${pngs[@]}" >/dev/null
    else
      scripts/kitty-show.sh "${pngs[@]}"
    fi

# Regenerate the crate view from `cargo metadata`; render every view to SVG (committed) and PNG
arch-render:
    scripts/arch-crates.sh > docs/architecture/crates.d2
    mkdir -p target/arch
    for v in system engine crates; do \
      d2 --layout=elk --dark-theme=200 docs/architecture/$v.d2 docs/architecture/$v.svg 2>&1 | grep -v '^success' || true; \
      d2 --layout=elk docs/architecture/$v.d2 target/arch/$v.png 2>&1 | grep -v '^success' || true; \
    done

# Render the app icon's PNGs from crates/web/public/icon.svg (headless Chromium in Docker,
# `EB_RUNTIME=container` on macOS). Commit the PNGs with the SVG.
icons:
    scripts/icons.sh

# Live browser preview while editing a view: `just arch-edit engine`
arch-edit view="system":
    d2 --watch --layout=elk docs/architecture/{{view}}.d2 target/arch/{{view}}.svg

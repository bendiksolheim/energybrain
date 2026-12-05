#!/usr/bin/env bash
# Renders the app icon's PNGs (PLAN.md §14) from crates/web/public/icon.svg with headless
# Chromium in a container (no image tools needed on the host). Commit the PNGs with the SVG.
set -euo pipefail
cd "$(dirname "$0")/.."
runtime=${EB_RUNTIME:-docker}
public=crates/web/public
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$public/icon.svg" "$work/"
chmod 777 "$work"
for size in 180 192 512; do
  cat > "$work/$size.html" <<HTML
<!doctype html><html><body style="margin:0"><img src="icon.svg" width="$size" height="$size" style="display:block"></body></html>
HTML
  "$runtime" run --rm -v "$work:/work" zenika/alpine-chrome --no-sandbox --hide-scrollbars \
    --window-size="$size,$size" --screenshot="/work/$size.png" "file:///work/$size.html" 2>/dev/null
done
cp "$work/180.png" "$public/apple-touch-icon.png"
cp "$work/192.png" "$public/icon-192.png"
cp "$work/512.png" "$public/icon-512.png"
ls -l "$public"/*.png

#!/usr/bin/env bash
# Cuts a release: waits for main's CI on HEAD to go green, then tags and pushes the next vN,
# which runs .github/workflows/release.yml. Run through `just release`; see
# docs/development.md#releases.
#
#   scripts/release.sh          next plain release, e.g. v16
#   scripts/release.sh rc.1     pre-release on the same number, e.g. v16-rc.1
#
# DRY_RUN=1 checks everything and prints the tag, but neither waits for CI nor pushes.
set -euo pipefail

suffix="${1:-}"
die() { echo "release: $*" >&2; exit 1; }

command -v gh >/dev/null || die "needs the GitHub CLI (gh), logged in"

[[ -z "$(git status --porcelain)" ]] || die "the working tree is not clean"
git fetch -q origin main --tags
sha="$(git rev-parse HEAD)"
[[ "$sha" == "$(git rev-parse origin/main)" ]] || die "HEAD is not origin/main (push or pull first)"
existing="$(git tag --points-at HEAD -l 'v*')"
[[ -z "$existing" ]] || die "HEAD is already tagged: $existing"

# The highest plain vN; pre-release tags don't count, so v16-rc.1 is followed by v16.
last="$(git tag -l 'v*' | grep -E '^v[0-9]+$' | sed 's/^v//' | sort -n | tail -1)"
tag="v$(( ${last:-0} + 1 ))${suffix:+-$suffix}"
# Same pattern as the `tag` job in release.yml.
[[ "$tag" =~ ^v[0-9]+(-[0-9A-Za-z.]+)?$ ]] || die "'$tag' is not a valid tag (suffix: letters, digits, dots)"

echo "release: $tag at ${sha:0:7} ($(git log -1 --format=%s))"
if [[ -n "${DRY_RUN:-}" ]]; then echo "release: dry run, stopping here"; exit 0; fi

# Find a workflow's run for this commit. Right after a push the run takes a few seconds to
# appear, so retry for about a minute.
find_run() {
  local workflow="$1" event="$2" id
  for _ in $(seq 30); do
    id="$(gh run list -w "$workflow" -e "$event" -c "$sha" -L1 --json databaseId -q '.[0].databaseId')"
    if [[ -n "$id" ]]; then echo "$id"; return; fi
    sleep 2
  done
  return 1
}

ci="$(find_run ci.yml push)" || die "no ci run on main for ${sha:0:7}"
echo "release: waiting for ci (run $ci)"
gh run watch "$ci" --exit-status \
  || die "ci is not green for ${sha:0:7}: $(gh run view "$ci" --json url -q .url)"
echo "release: ci is green"

git tag -a "$tag" -m "$tag"
git push -q origin "$tag"
echo "release: pushed $tag"

# Following the release run is a convenience: Ctrl-C stops watching, not the release.
run="$(find_run release.yml push)" || die "pushed $tag, but found no release run to follow"
echo "release: following the release workflow (run $run)"
gh run watch "$run" --exit-status \
  || die "the release workflow failed: $(gh run view "$run" --json url -q .url)"
echo "release: $tag is out ($(gh release view "$tag" --json url -q .url))"

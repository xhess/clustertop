#!/bin/sh
# Cut a release: compute next tag, set Cargo version, prepend RELEASES.md entry, commit, tag.
# Usage: scripts/release.sh [--yes] [--tag vYYYY.MM.major.minor]
#   default: dry run (prints what would happen, changes nothing)
#   --yes:   apply; never pushes.
# Rules: docs/versioning.md, ADR 0009.
set -eu
cd "$(git rev-parse --show-toplevel)"

apply=0; tag=
while [ $# -gt 0 ]; do
  case $1 in
    --yes) apply=1 ;;
    --tag) tag=$2; shift ;;
    -h|--help) sed -n '2,6p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

[ -n "$tag" ] || tag=$(scripts/next-version.sh)
[ -n "$tag" ] || { echo "No releasable commits since last tag (only doc/chore/refactor/test/ci/style)."; exit 0; }
printf '%s\n' "$tag" | grep -Eq '^v[0-9]{4}\.[0-9]{2}\.[0-9]+\.[0-9]+$' || { echo "bad tag: $tag" >&2; exit 2; }
git rev-parse -q --verify "refs/tags/$tag" >/dev/null && { echo "tag $tag already exists" >&2; exit 2; }

v=${tag#v}; y=${v%%.*}; r=${v#*.}; m=${r%%.*}; r=${r#*.}; maj=${r%%.*}; min=${r#*.}
cargo_version="$y.$((1$m - 100)).$((maj * 1000 + min))"

last=$(git describe --tags --abbrev=0 --match 'v[0-9]*' 2>/dev/null || true)
range=${last:+$last..}HEAD
today=$(date +%Y-%m-%d)

section() { # $1 = heading, $2 = regex on subject
  lines=$(git log --format='%s' "$range" | grep -E "$2" | sed 's/^/- /' || true)
  [ -z "$lines" ] || printf '### %s\n%s\n\n' "$1" "$lines"
}
breaking() { # subjects with `!` or a BREAKING CHANGE footer
  lines=$( { git log --format='%s' "$range" | grep -E '^[a-z]+(\([^)]*\))?!:' || true
             git log -E --grep='^BREAKING[ -]CHANGE:' --format='%s' "$range"; } | sort -u | sed 's/^/- /')
  [ -z "$lines" ] || printf '### Breaking\n%s\n\n' "$lines"
}
entry=$(
  printf '## %s (%s)\n\n' "$tag" "$today"
  breaking
  section "Features" '^feat(\([^)]*\))?:'
  section "Fixes" '^fix(\([^)]*\))?:'
  section "Performance" '^perf(\([^)]*\))?:'
)

echo "Last tag:      ${last:-<none>}"
echo "New tag:       $tag"
echo "Cargo version: $cargo_version"
echo "RELEASES.md entry:"
echo "-----"; printf '%s\n' "$entry"; echo "-----"

[ "$apply" -eq 1 ] || { echo "Dry run. Re-run with --yes to apply."; exit 0; }

[ -z "$(git status --porcelain)" ] || { echo "working tree not clean; commit or stash first" >&2; exit 1; }

# Cargo.toml: only the [workspace.package] version line.
sed -i "/^\[workspace.package\]/,/^\[/ s/^version = \".*\"/version = \"$cargo_version\"/" Cargo.toml
cargo update --workspace --offline >/dev/null 2>&1 || cargo metadata --format-version 1 >/dev/null

# RELEASES.md: insert entry after the first line ("# Releases") and its blank line.
tmp=$(mktemp)
{ sed -n '1,2p' RELEASES.md; printf '%s\n\n' "$entry"; sed -n '3,$p' RELEASES.md; } > "$tmp"
mv "$tmp" RELEASES.md

git add Cargo.toml Cargo.lock RELEASES.md
git commit -q -m "chore(release): $tag"
git tag -a "$tag" -m "$tag"
echo "Committed and tagged $tag (not pushed)."

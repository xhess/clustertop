#!/bin/sh
# Mark a tag for publishing on GitHub (ADR 0015): create the empty commit
# "chore(publish): vX" that starts the release workflow when it is pushed. Never pushes.
# Usage: scripts/publish.sh [vYYYY.MM.major.minor]   (default: newest tag)
set -eu

die() { echo "publish.sh: $*" >&2; exit 1; }

[ $# -le 1 ] || die "usage: scripts/publish.sh [tag]"
cd "$(dirname "$0")/.."

tag=${1:-$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)}
printf '%s\n' "$tag" | grep -Eq '^v[0-9]{4}\.[0-9]{2}\.[0-9]+\.[0-9]+$' || die "bad tag: '$tag'"
git rev-parse -q --verify "refs/tags/$tag^{commit}" >/dev/null || die "no such tag: $tag"
[ "$(git symbolic-ref --short -q HEAD)" = main ] || die "not on branch main"
[ -z "$(git status --porcelain)" ] || die "working tree is not clean"
git merge-base --is-ancestor "$tag^{commit}" HEAD || die "$tag is not part of main"

git commit -q --allow-empty -m "chore(publish): $tag"
echo "Created 'chore(publish): $tag'. Push it now, before any other commit:"
echo "  git push github main --follow-tags"

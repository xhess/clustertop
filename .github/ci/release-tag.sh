#!/bin/sh
# Print the tag the release workflow builds: INPUT_TAG (manual start), otherwise the one
# named by the "chore(publish): vX" commit at HEAD.
# Usage: release-tag.sh
set -eu

die() { echo "release-tag.sh: $*" >&2; exit 1; }

tag=${INPUT_TAG:-}
if [ -z "$tag" ]; then
  subject=$(git log -1 --format=%s HEAD)
  case $subject in
    "chore(publish): "*) tag=${subject#"chore(publish): "} ;;
    *) die "HEAD is not a publish commit: $subject" ;;
  esac
fi
# A line break would let grep accept one good line of several.
case $tag in *"
"*) die "bad tag" ;; esac
printf '%s\n' "$tag" | grep -Eq '^v[0-9]{4}\.[0-9]{2}\.[0-9]+\.[0-9]+$' || die "bad tag: '$tag'"
git rev-parse -q --verify "refs/tags/$tag^{commit}" >/dev/null ||
  die "tag $tag is not on the remote (push with --follow-tags)"
printf '%s\n' "$tag"

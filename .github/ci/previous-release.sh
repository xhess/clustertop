#!/bin/sh
# Print the tag of the last published release, or nothing if there is none. Any other
# API error fails, so that the release notes are not cut short unnoticed.
# Usage: previous-release.sh OWNER/REPO   (needs gh and GH_TOKEN)
set -eu

err=$(mktemp)
trap 'rm -f "$err"' EXIT
if tag=$(gh api "repos/$1/releases/latest" --jq .tag_name 2>"$err"); then
  printf '%s\n' "$tag"
elif ! grep -q 'HTTP 404' "$err"; then
  cat "$err" >&2
  exit 1
fi

#!/bin/sh
# Print the RELEASES.md entry of a tag.
# Usage: release-notes.sh TAG
set -eu

notes=$(awk -v tag="$1" '/^## /{ on = ($2 == tag); next } on' "$(dirname "$0")/../../RELEASES.md")
[ -n "$notes" ] || { echo "no RELEASES.md entry for $1" >&2; exit 1; }
printf '%s\n' "$notes"

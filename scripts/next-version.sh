#!/bin/sh
# Print next vYYYY.MM.major.minor tag based on commits since last tag; print nothing if no bump due.
# Rules: docs/versioning.md, ADR 0009. Env CT_NOW=YYYY.MM overrides the current month (for tests).
set -eu
now=${CT_NOW:-$(date +%Y.%m)}
last=$(git describe --tags --abbrev=0 --match 'v[0-9]*' 2>/dev/null || true)
[ -n "$last" ] || { echo "v$now.0.1"; exit 0; }
range="$last..HEAD"
[ -n "$(git log --format=%H "$range")" ] || exit 0
breaking=$(git log --format='%s' "$range" | grep -Ec '^[a-z]+(\([^)]*\))?!:' || true)
bf=$(git log --format='%b' "$range" | grep -Ec '^BREAKING[ -]CHANGE:' || true)
bump=$(git log --format='%s' "$range" | grep -Ec '^(feat|fix|perf)(\([^)]*\))?!?:' || true)
[ "$breaking" -gt 0 ] || [ "$bf" -gt 0 ] || [ "$bump" -gt 0 ] || exit 0
v=${last#v}; ym=${v%.*.*}; rest=${v#"$ym".}; maj=${rest%.*}; min=${rest#*.}
if [ "$breaking" -gt 0 ] || [ "$bf" -gt 0 ]; then
  if [ "$now" = "$ym" ]; then echo "v$ym.$((maj+1)).0"; else echo "v$now.1.0"; fi
else
  if [ "$now" = "$ym" ]; then echo "v$ym.$maj.$((min+1))"; else echo "v$now.0.1"; fi
fi

#!/bin/sh
# Print next vYYYY.MM.major.minor tag based on commits since last tag; print nothing if no bump due.
set -eu
last=$(git describe --tags --abbrev=0 --match 'v[0-9]*' 2>/dev/null || true)
[ -n "$last" ] || { echo "v$(date +%Y.%m).0.1"; exit 0; }
range="$last..HEAD"
msgs=$(git log --format='%s%n%b%n--END--' "$range")
[ -n "$(git log --format=%H "$range")" ] || exit 0
breaking=$(git log --format='%s' "$range" | grep -Ec '^[a-z]+(\([^)]*\))?!:' || true)
bf=$(git log --format='%b' "$range" | grep -c '^BREAKING CHANGE:' || true)
bump=$(git log --format='%s' "$range" | grep -Ec '^(feat|fix|bug|perf)(\([^)]*\))?!?:' || true)
[ "$breaking" -gt 0 ] || [ "$bf" -gt 0 ] || [ "$bump" -gt 0 ] || exit 0
v=${last#v}; ym=${v%.*.*}; rest=${v#"$ym".}; maj=${rest%.*}; min=${rest#*.}
now=$(date +%Y.%m)
if [ "$breaking" -gt 0 ] || [ "$bf" -gt 0 ]; then
  [ "$now" = "$ym" ] && echo "v$ym.$((maj+1)).0" || echo "v$now.1.0"
else
  [ "$now" = "$ym" ] && echo "v$ym.$maj.$((min+1))" || echo "v$now.0.1"
fi

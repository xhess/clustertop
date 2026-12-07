#!/bin/sh
# Print the RELEASES.md entries of TAG and of the tags since PREVIOUS (exclusive), which is
# the last published release. Without a PREVIOUS older than TAG: the entry of TAG only.
# Usage: release-notes.sh TAG [PREVIOUS]
set -eu

notes=$(awk -v tag="$1" -v previous="${2:-}" '
  /^## / {
    if ($2 !~ /^v/) on = 0
    if ($2 == previous) { seen = 1; if (on) older = 1; on = 0 }
    if ($2 == tag) on = 1
    if (on) entries++
  }
  on { all[++n] = $0; if (entries == 1) own = n }
  END {
    if (previous != "" && !seen)
      print "release-notes.sh: no entry for " previous ", only " tag > "/dev/stderr"
    last = older ? n : own
    for (i = 1; i <= last; i++) print all[i]
  }
' "$(dirname "$0")/../../RELEASES.md")
[ -n "$notes" ] || { echo "no RELEASES.md entry for $1" >&2; exit 1; }
printf '%s\n' "$notes"

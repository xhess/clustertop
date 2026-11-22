#!/bin/sh
set -eu

# Capture a plain-text (or ANSI) terminal screenshot of clustertop via tmux.

NODE="localhost"
WAIT_SECS="6"
OUT_FILE="screenshot.txt"
COLS="190"
ROWS="43"
THEME="btop-default"
ANSI_FLAG=""

usage() {
    cat <<'EOF'
Usage: scripts/screenshot.sh [options]
  -n NODE    Target node (default: localhost)
  -w SECS    Seconds to wait after start before capturing (default: 6)
  -o FILE    Output text file (default: screenshot.txt)
  -W COLS    Terminal width (default: 190)
  -H ROWS    Terminal height (default: 43)
  -t THEME   Theme name (default: btop-default)
  -a         Include ANSI escape sequences (-e)
  -h         Show this help
EOF
}

while getopts "n:w:o:W:H:t:ah" opt; do
    case "$opt" in
        n) NODE="$OPTARG" ;;
        w) WAIT_SECS="$OPTARG" ;;
        o) OUT_FILE="$OPTARG" ;;
        W) COLS="$OPTARG" ;;
        H) ROWS="$OPTARG" ;;
        t) THEME="$OPTARG" ;;
        a) ANSI_FLAG="-e" ;;
        h) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done

if ! command -v tmux >/dev/null 2>&1; then
    echo "error: tmux is required for scripts/screenshot.sh" >&2
    exit 1
fi

REPO_ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$REPO_ROOT"

cargo build -p clustertop --quiet

SESSION="ct-shot-$$"
SOCKET="/tmp/ct-shot-$$.sock"
cleanup() {
    tmux -S "$SOCKET" kill-session -t "$SESSION" >/dev/null 2>&1 || true
    rm -f "$SOCKET"
}
trap cleanup EXIT INT TERM

tmux -S "$SOCKET" new-session -d -s "$SESSION" -x "$COLS" -y "$ROWS" \
    "$REPO_ROOT/target/debug/clustertop" -n "$NODE" --theme "$THEME"

sleep "$WAIT_SECS"

if [ -n "$ANSI_FLAG" ]; then
    tmux -S "$SOCKET" capture-pane -p -e -t "$SESSION" > "$OUT_FILE"
else
    tmux -S "$SOCKET" capture-pane -p -t "$SESSION" > "$OUT_FILE"
fi

echo "Saved screenshot to $OUT_FILE (${COLS}x${ROWS}, waited ${WAIT_SECS}s)"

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
KEYS=""
KEY_WAIT="2"
EXTRA_ARGS=""

usage() {
    cat <<'EOT'
Usage: scripts/screenshot.sh [options]
  -n NODE    Target node (default: localhost)
  -w SECS    Seconds to wait after start before capturing (default: 6)
  -k KEYS    Space-separated tmux keys to send after the wait (e.g. "3" or "p T")
  -K SECS    Seconds to wait after sending keys (default: 2)
  -o FILE    Output text file (default: screenshot.txt)
  -W COLS    Terminal width (default: 190)
  -H ROWS    Terminal height (default: 43)
  -t THEME   Theme name (default: btop-default)
  -x ARGS    Extra clustertop arguments (e.g. "--interval 0.5")
  -a         Include ANSI escape sequences (-e)
  -h         Show this help
EOT
}

while getopts "n:w:k:K:o:W:H:t:x:ah" opt; do
    case "$opt" in
        n) NODE="$OPTARG" ;;
        w) WAIT_SECS="$OPTARG" ;;
        k) KEYS="$OPTARG" ;;
        K) KEY_WAIT="$OPTARG" ;;
        o) OUT_FILE="$OPTARG" ;;
        W) COLS="$OPTARG" ;;
        H) ROWS="$OPTARG" ;;
        t) THEME="$OPTARG" ;;
        x) EXTRA_ARGS="$OPTARG" ;;
        a) ANSI_FLAG="-e" ;;
        h) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
done

if ! command -v tmux >/dev/null 2>&1; then
    echo "error: tmux is required for scripts/screenshot.sh" >&2
    exit 1
fi

# Make the output path absolute before changing directory.
case "$OUT_FILE" in
    /*) ;;
    *) OUT_FILE="$PWD/$OUT_FILE" ;;
esac

REPO_ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$REPO_ROOT"

cargo build -p clustertop --quiet

TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
case "$TARGET_DIR" in
    /*) ;;
    *) TARGET_DIR="$REPO_ROOT/$TARGET_DIR" ;;
esac
BIN="$TARGET_DIR/debug/clustertop"

SESSION="ct-shot-$$"
SOCKET="/tmp/ct-shot-$$.sock"
TMP_OUT="$OUT_FILE.tmp.$$"
cleanup() {
    tmux -S "$SOCKET" kill-session -t "$SESSION" >/dev/null 2>&1 || true
    rm -f "$SOCKET" "$TMP_OUT"
}
trap cleanup EXIT INT TERM

# shellcheck disable=SC2086
tmux -S "$SOCKET" new-session -d -s "$SESSION" -x "$COLS" -y "$ROWS" \
    "$BIN" -n "$NODE" --theme "$THEME" $EXTRA_ARGS
# Keep the pane after exit so an early failure leaves its output readable.
tmux -S "$SOCKET" set-option -t "$SESSION" remain-on-exit on

fail_dump() {
    echo "error: $1" >&2
    if tmux -S "$SOCKET" has-session -t "$SESSION" >/dev/null 2>&1; then
        status=$(tmux -S "$SOCKET" display-message -p -t "$SESSION" '#{pane_dead_status}' 2>/dev/null || true)
        echo "exit status: ${status:-unknown}" >&2
        echo "--- pane contents ---" >&2
        tmux -S "$SOCKET" capture-pane -p -t "$SESSION" >&2 || true
    fi
    exit 1
}

pane_alive() {
    tmux -S "$SOCKET" has-session -t "$SESSION" >/dev/null 2>&1 &&
        [ "$(tmux -S "$SOCKET" display-message -p -t "$SESSION" '#{pane_dead}' 2>/dev/null)" = "0" ]
}

sleep "$WAIT_SECS"
pane_alive || fail_dump "clustertop exited before capture"

if [ -n "$KEYS" ]; then
    # shellcheck disable=SC2086
    tmux -S "$SOCKET" send-keys -t "$SESSION" $KEYS
    sleep "$KEY_WAIT"
    pane_alive || fail_dump "clustertop exited after sending keys"
fi

# shellcheck disable=SC2086
if ! tmux -S "$SOCKET" capture-pane -p $ANSI_FLAG -t "$SESSION" > "$TMP_OUT"; then
    fail_dump "capture-pane failed"
fi
mv "$TMP_OUT" "$OUT_FILE"

echo "Saved screenshot to $OUT_FILE (${COLS}x${ROWS}, waited ${WAIT_SECS}s)"

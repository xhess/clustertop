#!/bin/sh
# Run workspace formatting, lints, tests, and shell checks.
set -eu

cd "$(dirname "$0")/.."

echo "==> cargo fmt --all --check"
cargo fmt --all --check

echo "==> cargo clippy --workspace --all-targets -- -D warnings"
cargo clippy --workspace --all-targets -- -D warnings

echo "==> cargo test --workspace"
cargo test --workspace

has_dash=0
if command -v dash >/dev/null 2>&1; then
    has_dash=1
fi

check_sh_syntax() {
    sh -n "$1"
    if [ "$has_dash" -eq 1 ]; then
        dash -n "$1"
    fi
}

# Dependency licenses against the allow list in deny.toml.
if command -v cargo-deny >/dev/null 2>&1; then
    echo "==> cargo deny check licenses"
    # Metadata limited to the Linux targets: offline, the crates of other platforms
    # need not have been downloaded. cargo-deny may still log that it cannot
    # fetch those; its exit status is that of the license check.
    metadata=$(mktemp)
    trap 'rm -f "$metadata"' EXIT
    set --
    for target in x86_64-unknown-linux-gnu x86_64-unknown-linux-musl \
        aarch64-unknown-linux-gnu aarch64-unknown-linux-musl; do
        set -- "$@" --filter-platform "$target"
    done
    cargo metadata --offline --locked --format-version 1 "$@" > "$metadata"
    cargo deny --offline --metadata-path "$metadata" check licenses
else
    echo "==> cargo deny check licenses (skipped: cargo-deny not installed)"
fi

echo "==> sh syntax check"
for f in scripts/*.sh .githooks/* .github/ci/*.sh; do
    [ -f "$f" ] || continue
    check_sh_syntax "$f"
done

probe_files=$(find crates -type f -name '*.sh' 2>/dev/null || true)
if [ -n "$probe_files" ]; then
    printf '%s\n' "$probe_files" | while IFS= read -r f; do
        [ -n "$f" ] || continue
        check_sh_syntax "$f"
    done
fi

if command -v shellcheck >/dev/null 2>&1; then
    echo "==> shellcheck"
    for f in scripts/*.sh .githooks/* .github/ci/*.sh; do
        [ -f "$f" ] || continue
        shellcheck "$f"
    done
else
    echo "==> shellcheck (skipped: not installed)"
fi

echo "All checks passed."

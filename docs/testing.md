# Testing

## Commands
```
./scripts/check.sh          # fmt, clippy -D warnings, tests, shell checks
cargo test --workspace
```

## Render snapshots (`insta`)
`crates/ct-tui/tests/view_snapshots.rs` renders every view with ratatui's `TestBackend` from fixed fixture data (fixed timestamps, no `/proc`, no clock) and compares the buffer, as plain text, with the files in `crates/ct-tui/tests/snapshots/`. Colours are not part of a snapshot; the release number is replaced by `X.Y.Z`.

Covered: overview, node tab, processes, tree, containers, config and help, with one and two nodes, at 190x43 and 100x30, plus node-state labels.

### Workflow
1. Change the UI (all drawing goes through `crates/ct-tui/src/ui_kit.rs`, see ADR 0010).
2. `cargo test -p ct-tui --test view_snapshots` fails and prints a diff for every snapshot that changed.
3. `cargo insta review` (install once with `cargo install cargo-insta`) shows each diff; accept (`a`) the intended ones, reject (`r`) the rest. Without the tool: `INSTA_UPDATE=always cargo test -p ct-tui --test view_snapshots` rewrites the files and `git diff crates/ct-tui/tests/snapshots` is the review.
4. Commit the updated `.snap` files together with the code change. Never commit `.snap.new` files.

Read the diff as a screenshot diff: a snapshot change you did not intend is a regression, and two views that show the same fact must show it the same way.

CI runs with `INSTA_UPDATE=no` (the default when `CI` is set), so a missing or stale snapshot fails the build.

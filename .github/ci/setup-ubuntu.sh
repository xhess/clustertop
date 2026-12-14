#!/bin/sh
# Install what check.sh and package.sh need on an Ubuntu runner (ADR 0014).
# Usage: setup-ubuntu.sh check|package   (needs RUST_VERSION; sudo unless root;
# rustup is installed if the runner image has none, as Forgejo runner images often do)
set -eu

case ${1:-} in
  check) apt="dash shellcheck busybox"; components=clippy,rustfmt; target=; tool=cargo-deny@0.22.2 ;;
  package) apt="musl musl-tools git jq curl ca-certificates"; components=rust-src; target=x86_64-unknown-linux-musl; tool=cargo-deb@3.8.0 ;;
  *) echo "usage: setup-ubuntu.sh check|package" >&2; exit 2 ;;
esac

sudo=
[ "$(id -u)" -eq 0 ] || sudo=sudo
$sudo apt-get update -q
# shellcheck disable=SC2086 # a list of package names
$sudo apt-get install -qy --no-install-recommends $apt
if ! command -v rustup >/dev/null 2>&1; then
  $sudo apt-get install -qy --no-install-recommends curl ca-certificates gcc libc6-dev
  curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
  PATH=$HOME/.cargo/bin:$PATH
  [ -z "${GITHUB_PATH:-}" ] || echo "$HOME/.cargo/bin" >> "$GITHUB_PATH"
fi
rustup toolchain install "$RUST_VERSION" --profile minimal --component "$components" \
  ${target:+--target "$target"}
rustup default "$RUST_VERSION"
cargo install --locked "$tool"

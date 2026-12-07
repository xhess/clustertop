#!/bin/sh
# Install what check.sh and package.sh need on an Ubuntu runner (ADR 0014).
# Usage: setup-ubuntu.sh check|package   (needs rustup, RUST_VERSION and sudo)
set -eu

case ${1:-} in
  check) apt="dash shellcheck busybox"; components=clippy,rustfmt; target=; tool=cargo-deny@0.22.2 ;;
  package) apt="musl musl-tools"; components=rust-src; target=x86_64-unknown-linux-musl; tool=cargo-deb@3.8.0 ;;
  *) echo "usage: setup-ubuntu.sh check|package" >&2; exit 2 ;;
esac

sudo apt-get update -q
# shellcheck disable=SC2086 # a list of package names
sudo apt-get install -qy --no-install-recommends $apt
rustup toolchain install "$RUST_VERSION" --profile minimal --component "$components" \
  ${target:+--target "$target"}
rustup default "$RUST_VERSION"
cargo install --locked "$tool"

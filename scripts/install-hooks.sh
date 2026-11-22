#!/bin/sh
# Point git at the versioned hooks in .githooks/ (local repo config only).
set -eu
cd "$(git rev-parse --show-toplevel)"
chmod +x .githooks/*
git config core.hooksPath .githooks
echo "core.hooksPath = .githooks"

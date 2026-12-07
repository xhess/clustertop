#!/bin/sh
# Build the Arch packages from the recipe of package.sh. Runs as root in a throwaway
# Arch system; the packages are written into DIR.
# Usage: build-arch.sh DIR
set -eu

# The container image does not unpack /usr/share/doc, where Arch's Rust keeps the license
# texts that THIRD-PARTY-LICENSES needs.
sed -i '/^NoExtract.*usr\/share\/doc\//d' /etc/pacman.conf
pacman -Syu --noconfirm --needed base-devel rust rust-src python
useradd -m build
cp -r "$1" /home/build/recipe
chown -R build /home/build/recipe
su build -c 'cd /home/build/recipe && makepkg --force'
for pkg in /home/build/recipe/*.pkg.tar.zst; do
  cp "$pkg" "$1/"
done
pacman -U --noconfirm "$1"/clustertop-[0-9]*.pkg.tar.zst
clustertop --version

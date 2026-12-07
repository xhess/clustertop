#!/bin/sh
# Install, run and remove the .deb packages. Runs as root in a throwaway Debian system.
# Usage: test-deb.sh DIR VERSION
set -eu

apt-get update -q
apt-get install -qy --no-install-recommends "$1"/clustertop_*.deb "$1"/clustertop-ct-alias_*.deb
clustertop --version
ct --version | grep -F "$(clustertop --version)"
clustertop --once --json -n localhost >/dev/null
apt-get remove -qy clustertop-ct-alias clustertop
test ! -e /usr/bin/clustertop
echo "deb packages $2 install, run and remove"

#!/bin/sh
# Build the release artifacts of ADR 0008 from a tag. Never installs or uploads anything.
# Usage: scripts/package.sh [options] [vYYYY.MM.major.minor]   (default: newest tag)
#   --arch x86_64|aarch64   build only this architecture (repeatable; default: both)
#   --out DIR               output directory (default: dist/<tag>)
#   --allow-missing         skip architectures without an installed Rust musl target
#   --makepkg               also build the Arch packages for this host with makepkg
#   --maintainer 'N <A>'    package maintainer, name and address (or env CT_MAINTAINER)
# Needs: git, cargo with the <arch>-unknown-linux-musl target(s), cargo-deb, readelf,
# ar, xz, python3 (3.11+), sha256sum; for the license texts the Rust library
# sources (rust-src) and musl's copyright file. A missing license text aborts.
# Program, units, README and licenses come from the tag; the recipes in
# packaging/ (man, deb, arch, third-party-licenses.py) come from this checkout.
set -eu
umask 022

die() { echo "package.sh: $*" >&2; exit 1; }
note() { echo "==> $*"; }

# Make a string safe as the replacement text of sed "s|...|...|".
sed_repl() { printf '%s' "$1" | sed 's/[\\&|]/\\&/g'; }
# Escape a string for use inside a TOML basic string.
toml_str() { printf '%s' "$1" | sed 's/[\\"]/\\&/g'; }
one_line() { [ "$(printf '%s' "$1" | tr -d '\n\r')" = "$1" ]; }
# deb_tar DIR FILE: deterministic, xz compressed tar of a .deb member.
deb_tar() {
  tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$SOURCE_DATE_EPOCH" \
    --format=gnu -C "$1" -cf - . | xz -9 > "$2"
}
# check_maintainer_scripts CONTROL_DIR SOURCE_DIR: the package must hold exactly
# the maintainer scripts of the source directory, byte for byte (issue 0029).
check_maintainer_scripts() {
  for s in preinst postinst prerm postrm config; do
    if [ -f "$2/$s" ]; then
      cmp -s "$2/$s" "$1/$s" || die "packaged maintainer script differs from its source: $s"
    else
      [ ! -e "$1/$s" ] || die "unexpected maintainer script in package: $s"
    fi
  done
}

tag=; out=; arches=; allow_missing=0; run_makepkg=0
maintainer=${CT_MAINTAINER:-}
while [ $# -gt 0 ]; do
  case $1 in
    --arch) [ $# -ge 2 ] || die "--arch needs a value"; arches="$arches $2"; shift ;;
    --out) [ $# -ge 2 ] || die "--out needs a value"; out=$2; shift ;;
    --allow-missing) allow_missing=1 ;;
    --makepkg) run_makepkg=1 ;;
    --maintainer) [ $# -ge 2 ] || die "--maintainer needs a value"; maintainer=$2; shift ;;
    -h|--help) sed -n '2,13p' "$0"; exit 0 ;;
    -*) die "unknown option: $1" ;;
    *) [ -z "$tag" ] || die "only one tag allowed"; tag=$1 ;;
  esac
  shift
done
[ -n "$arches" ] || arches="x86_64 aarch64"
if [ -n "$maintainer" ]; then
  if ! one_line "$maintainer" ||
    ! printf '%s\n' "$maintainer" | grep -Eq '^[^<>]+ <[^<>@ ]+@[^<>@ ]+>$'; then
    die "maintainer must have the form 'Full Name <address>'"
  fi
fi

caller_dir=$PWD
cd "$(dirname "$0")/.."
repo=$PWD
recipes=$repo/packaging

for tool in git cargo rustc sha256sum gzip tar sed ar xz python3; do
  command -v "$tool" >/dev/null 2>&1 || die "missing tool: $tool"
done
command -v cargo-deb >/dev/null 2>&1 || die "missing tool: cargo-deb"
[ "$run_makepkg" -eq 0 ] || command -v makepkg >/dev/null 2>&1 || die "missing tool: makepkg"
readelf=$(command -v readelf || command -v llvm-readelf) || die "missing tool: readelf"

[ -n "$tag" ] || tag=$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)
printf '%s\n' "$tag" | grep -Eq '^v[0-9]{4}\.[0-9]{2}\.[0-9]+\.[0-9]+$' || die "bad tag: '$tag'"
git rev-parse -q --verify "refs/tags/$tag^{commit}" >/dev/null || die "no such tag: $tag"
version=${tag#v}

# Tag -> Cargo version (docs/versioning.md).
y=${version%%.*}; r=${version#*.}; m=${r%%.*}; r=${r#*.}; maj=${r%%.*}; min=${r#*.}
cargo_version="$y.$((1$m - 100)).$((maj * 1000 + min))"

# Decide what can be built before doing any work.
build=
for arch in $arches; do
  case $arch in x86_64|aarch64) ;; *) die "unsupported architecture: $arch" ;; esac
  target=$arch-unknown-linux-musl
  if [ -d "$(rustc --print target-libdir --target "$target")" ]; then
    build="$build $arch"
  elif [ "$allow_missing" -eq 1 ]; then
    echo "package.sh: skipping $arch: Rust target $target is not installed" >&2
  else
    die "Rust target $target is not installed (install it, or use --arch/--allow-missing)"
  fi
done
[ -n "$build" ] || die "nothing to build"

[ -n "$out" ] || out=$repo/dist/$tag
case $out in /*) ;; *) out=$caller_dir/$out ;; esac
mkdir -p "$out"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' INT TERM
one_line "$work$repo" || die "paths must not contain line breaks"
# Everything is built here and moved to $out at the end, so an aborted run leaves
# $out as it was.
stage_out=$work/out
mkdir "$stage_out"

SOURCE_DATE_EPOCH=$(git log -1 --format=%ct "$tag^{commit}")
export SOURCE_DATE_EPOCH
date=$(date -u -d "@$SOURCE_DATE_EPOCH" +%Y-%m-%d)

note "exporting $tag"
git archive --format=tar --prefix="clustertop-$version/" "$tag^{commit}" > "$work/source.tar"
tar -xf "$work/source.tar" -C "$work"
src=$work/clustertop-$version
grep -qx "version = \"$cargo_version\"" "$src/Cargo.toml" ||
  die "Cargo.toml at $tag does not have version $cargo_version"
sed "s/@VERSION@/$version/; s/@DATE@/$date/" "$recipes/man/clustertop.1" > "$work/clustertop.1"

deb_maintainer=$maintainer
if [ -z "$deb_maintainer" ]; then
  deb_maintainer=$(sed -n 's/^authors = \["\([^"]*\)".*/\1/p' "$src/Cargo.toml")
  [ -n "$deb_maintainer" ] || die "no authors in Cargo.toml; use --maintainer"
  echo "package.sh: no --maintainer/CT_MAINTAINER: the .deb Maintainer field has no address" >&2
fi

# The alias package is architecture independent and holds only the symlink and the
# copyright file. cargo-deb cannot build "Architecture: all", so it is assembled here.
alias_deb=clustertop-ct-alias_${version}-1_all.deb
note "$alias_deb"
alias_dir=$work/alias-deb
alias_doc=$alias_dir/data/usr/share/doc/clustertop-ct-alias
mkdir -p "$alias_dir/control" "$alias_dir/data/usr/bin" "$alias_doc"
ln -s clustertop "$alias_dir/data/usr/bin/ct"
install -m644 "$recipes/deb/ct-alias.copyright" "$alias_doc/copyright"
sed "s|@VERSION@|$version-1|g; s|@MAINTAINER@|$(sed_repl "$deb_maintainer")|" \
  "$recipes/deb/ct-alias.control" > "$alias_dir/control/control"
deb_tar "$alias_dir/control" "$alias_dir/control.tar.xz"
deb_tar "$alias_dir/data" "$alias_dir/data.tar.xz"
echo 2.0 > "$alias_dir/debian-binary"
(cd "$alias_dir" && ar rcD alias.deb debian-binary control.tar.xz data.tar.xz)
install -m644 "$alias_dir/alias.deb" "$stage_out/$alias_deb"

# Binaries must not carry paths of the build host.
cargo_home=${CARGO_HOME:-$HOME/.cargo}
CARGO_ENCODED_RUSTFLAGS=$(printf '%s\037%s' \
  "--remap-path-prefix=$src=." "--remap-path-prefix=$cargo_home=/cargo")
export CARGO_ENCODED_RUSTFLAGS
export CARGO_PROFILE_RELEASE_STRIP=symbols
export CARGO_TARGET_DIR="$work/target"

artifacts=$alias_deb
for arch in $build; do
  target=$arch-unknown-linux-musl
  case $arch in
    x86_64) deb_arch=amd64 ;;
    aarch64) deb_arch=arm64 ;;
  esac

  note "building $target"
  (
    cd "$src"
    # Cross builds link with rust-lld unless the caller chose a linker.
    if [ "$arch" != "$(uname -m)" ]; then
      var=CARGO_TARGET_$(printf '%s' "$target" | tr 'a-z-' 'A-Z_')_LINKER
      eval ": \"\${$var:=rust-lld}\""
      eval "export $var"
    fi
    # All of the lockfile for this target: the license script reads the metadata offline.
    cargo fetch --locked --target "$target"
    cargo build --locked --release --target "$target" -p clustertop
  )
  bin=$CARGO_TARGET_DIR/$target/release/clustertop

  if LC_ALL=C "$readelf" -l -d "$bin" | grep -Eq 'INTERP|NEEDED'; then
    die "$arch binary is not statically linked"
  fi
  runner=
  if [ "$arch" != "$(uname -m)" ]; then
    runner=$(command -v "qemu-$arch" || true)
    [ -n "$runner" ] || runner=skip
  fi
  if [ "$runner" = skip ]; then
    echo "package.sh: cannot run the $arch binary here; version not checked" >&2
  else
    got=$(${runner:+"$runner"} "$bin" --version)
    [ "$got" = "clustertop $cargo_version" ] ||
      die "binary reports '$got', expected 'clustertop $cargo_version' for $tag"
  fi

  third_party=$work/THIRD-PARTY-LICENSES-$arch
  python3 -I "$recipes/third-party-licenses.py" --manifest-path "$src/Cargo.toml" \
    --target "$target" --out "$third_party"

  name=clustertop-$version-$arch-linux
  stage=$work/stage-$arch/$name
  install -Dm755 "$bin" "$stage/usr/bin/clustertop"
  for unit in clustertop-agent.socket clustertop-agent.service; do
    install -Dm644 "$src/packaging/systemd/$unit" "$stage/usr/lib/systemd/system/$unit"
  done
  install -Dm644 "$src/packaging/systemd/sysusers.d/clustertop.conf" \
    "$stage/usr/lib/sysusers.d/clustertop.conf"
  install -Dm644 "$work/clustertop.1" "$stage/usr/share/man/man1/clustertop.1"
  install -Dm644 "$src/README.md" "$stage/usr/share/doc/clustertop/README.md"
  for f in LICENSE-MIT LICENSE-APACHE NOTICE; do
    install -Dm644 "$src/$f" "$stage/usr/share/licenses/clustertop/$f"
  done
  install -Dm644 "$third_party" "$stage/usr/share/licenses/clustertop/THIRD-PARTY-LICENSES"

  note "tarball $name.tar.gz"
  tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$SOURCE_DATE_EPOCH" \
    -C "$work/stage-$arch" -cf "$work/$name.tar" "$name"
  gzip -9n < "$work/$name.tar" > "$stage_out/$name.tar.gz"
  artifacts="$artifacts $name.tar.gz"

  manifest=$src/crates/ct/Cargo.toml
  cp "$manifest" "$work/Cargo.toml.orig"
  deb=clustertop_${version}-1_${deb_arch}.deb
  note "$deb"
  stage_repl=$(sed_repl "$(toml_str "$stage")")
  recipes_repl=$(sed_repl "$(toml_str "$recipes")")
  {
    cat "$work/Cargo.toml.orig"
    echo
    sed "s|@STAGE@|$stage_repl|g; s|@RECIPES@|$recipes_repl|g" "$recipes/deb/package.toml"
  } > "$manifest"
  (cd "$src" && cargo deb --no-build --no-strip --locked -p clustertop --target "$target" \
    --deb-version "$version-1" ${maintainer:+--maintainer "$maintainer"} \
    --compress-type xz --output "$stage_out/$deb")
  # cargo-deb writes an empty "Depends:" line for a static binary; drop it.
  fix=$work/fix-$arch
  mkdir -p "$fix/control"
  (cd "$fix" && ar x "$stage_out/$deb")
  tar -xpJf "$fix/control.tar.xz" -C "$fix/control"
  sed -i '/^Depends:[[:space:]]*$/d' "$fix/control/control"
  check_maintainer_scripts "$fix/control" "$recipes/deb/scripts"
  deb_tar "$fix/control" "$fix/control.tar.xz"
  rm -f "$stage_out/$deb"
  (cd "$fix" && ar rcD fixed.deb debian-binary control.tar.xz data.tar.xz)
  install -m644 "$fix/fixed.deb" "$stage_out/$deb"
  artifacts="$artifacts $deb"
  cp "$work/Cargo.toml.orig" "$manifest"
done

note "Arch recipe"
arch_out=$stage_out/arch
mkdir -p "$arch_out"
gzip -9n < "$work/source.tar" > "$arch_out/clustertop-$version.tar.gz"
cp "$work/clustertop.1" "$arch_out/clustertop.1"
cp "$recipes/arch/clustertop.install" "$arch_out/clustertop.install"
cp "$recipes/third-party-licenses.py" "$arch_out/third-party-licenses.py"
sum() { sha256sum < "$1" | cut -d' ' -f1; }
if [ -n "$maintainer" ]; then
  maintainer_line="s|@MAINTAINER@|$(sed_repl "$maintainer")|"
else
  maintainer_line='/@MAINTAINER@/d'
fi
sed "$maintainer_line
     s/@PKGVER@/$version/
     s/@SHA256_SOURCE@/$(sum "$arch_out/clustertop-$version.tar.gz")/
     s/@SHA256_MAN@/$(sum "$arch_out/clustertop.1")/
     s/@SHA256_THIRD_PARTY@/$(sum "$arch_out/third-party-licenses.py")/" \
  "$recipes/arch/PKGBUILD.in" > "$arch_out/PKGBUILD"
artifacts="$artifacts arch/PKGBUILD arch/clustertop-$version.tar.gz arch/clustertop.1 arch/clustertop.install arch/third-party-licenses.py"

if [ "$run_makepkg" -eq 1 ]; then
  note "makepkg"
  (
    # The musl build settings above must not leak into the Arch build.
    unset CARGO_ENCODED_RUSTFLAGS CARGO_PROFILE_RELEASE_STRIP CARGO_TARGET_DIR
    cd "$arch_out"
    BUILDDIR="$work/makepkg" PKGDEST="$arch_out" SRCDEST="$arch_out" makepkg --force
  )
  for f in "$arch_out"/*-"$version"-1-*.pkg.tar.*; do
    artifacts="$artifacts arch/${f##*/}"
  done
fi

# shellcheck disable=SC2086 # artifact names contain no spaces
(cd "$stage_out" && sha256sum $artifacts > SHA256SUMS)

# The old SHA256SUMS goes first and the new one comes last: an interrupted move
# never leaves checksums that do not belong to the files.
rm -f "$out/SHA256SUMS"
mkdir -p "$out/arch"
for f in $artifacts SHA256SUMS; do
  mv -f "$stage_out/$f" "$out/$f"
done

note "done: $out"
cat "$out/SHA256SUMS"

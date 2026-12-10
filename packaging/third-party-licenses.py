#!/usr/bin/env python3
"""Write THIRD-PARTY-LICENSES for one clustertop build (stdlib only, offline).

Packaging only. Covers every crate reachable over normal dependencies for the
target (from `cargo metadata`), the Rust standard library with the third-party
code built into it and, for musl targets, musl and LLVM libunwind. All texts
come from the sources and files of the toolchain in use; any missing text is an
error. Needs Python 3.11 and the Rust library sources (rust-src).
"""

import argparse
import html
import json
import os
import re
import subprocess
import sys
import tomllib

# File names carrying license terms; COPYRIGHT and NOTICE files are only additions.
TERMS = re.compile(r"(?i)^(un)?licen[cs]e|^copying")
NOTICES = re.compile(r"(?i)^(copyright|notice)")
RULE = "=" * 78


# Directories of the library sources that must carry their own license files.
STD_COMPONENTS = (
    "backtrace", "compiler-builtins", "compiler-builtins/libm", "portable-simd", "stdarch",
)


def die(message):
    print(f"third-party-licenses: {message}", file=sys.stderr)
    sys.exit(1)


def read(path):
    with open(path, encoding="utf-8", errors="replace") as handle:
        return handle.read().replace("\r\n", "\n").strip("\n")


def license_files(root, label, declared=None):
    """(name relative to root, path, carries license terms) of one directory."""
    found = {}
    for entry in sorted(os.listdir(root)):
        path = os.path.join(root, entry)
        terms = bool(TERMS.match(entry))
        if not (terms or NOTICES.match(entry)):
            continue
        if os.path.isfile(path):
            found[os.path.realpath(path)] = (entry, path, terms)
        elif os.path.isdir(path):  # e.g. LICENSES/
            for name in sorted(os.listdir(path)):
                inner = os.path.join(path, name)
                if os.path.isfile(inner):
                    found[os.path.realpath(inner)] = (f"{entry}/{name}", inner, terms)
    if declared:
        path = os.path.join(root, declared)
        if not os.path.isfile(path):
            die(f"{label}: license-file is missing")
        found[os.path.realpath(path)] = (os.path.basename(path), path, True)
    return sorted(found.values())


def has_terms(files):
    return any(terms and read(path) for _, path, terms in files)


def file_blocks(files):
    return [f"--- {name} ---\n\n{read(path)}" for name, path, _ in files]


def crate_section(title, package, root):
    """Section of one crate, or None if it ships no license text."""
    files = license_files(root, title, package.get("license_file") or package.get("license-file"))
    if not has_terms(files):
        return None
    head = f"License: {package.get('license') or 'see the license file'}"
    if package.get("repository"):
        head += f"\nSource: {package['repository']}"
    return section(title, "\n\n".join([head] + file_blocks(files)))


def third_party_crates(manifest, target):
    command = [
        os.environ.get("CARGO", "cargo"), "metadata", "--format-version", "1",
        "--locked", "--offline", "--manifest-path", manifest,
        "--filter-platform", target,
    ]
    data = json.loads(subprocess.run(command, check=True, stdout=subprocess.PIPE).stdout)
    packages = {p["id"]: p for p in data["packages"]}
    nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
    roots = [i for i in data["workspace_members"] if packages[i]["name"] == "clustertop"]
    if not roots:
        die("no workspace member named clustertop")
    seen, todo = set(), roots
    while todo:
        current = todo.pop()
        if current in seen:
            continue
        seen.add(current)
        for dep in nodes[current]["deps"]:
            # kind null = normal dependency; build and dev dependencies are not shipped.
            if any(k["kind"] is None for k in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    own = set(data["workspace_members"])
    return sorted((packages[i] for i in seen - own), key=lambda p: (p["name"], p["version"]))


def html_text(page):
    page = re.sub(r"(?is)<(head|style|script)\b.*?</\1>", "", page)
    text = html.unescape(re.sub(r"<[^>]+>", "", page))
    return re.sub(r"\n\s*\n+", "\n\n", text).strip()


def rustc_print(*what):
    rustc = os.environ.get("RUSTC", "rustc")
    return subprocess.run(
        [rustc, "--print", *what], check=True, stdout=subprocess.PIPE, text=True
    ).stdout.strip()


def std_notice(sysroot):
    """The standard library notice of the toolchain, with the texts it refers to.

    Returns (text, covers_in_tree_components). The second value is True when
    the notice is a Debian package copyright file covering the whole rustc
    source tree (including library/ components whose duplicate license files
    Debian strips from rust-src).
    """
    # (copyright file, directory with license texts)
    places = [(f"{sysroot}/share/doc/rust/COPYRIGHT-library.html",
               f"{sysroot}/share/doc/rust/licenses")]
    if os.path.realpath(sysroot) == "/usr":  # distribution toolchains
        places += [
            ("/usr/share/licenses/rust/COPYRIGHT-library.html.rustc",
             "/usr/share/doc/rustc/licenses"),
            ("/usr/share/doc/libstd-rust-dev/copyright", None),
            ("/usr/share/doc/rustc/copyright", None),
        ]
    for notice, texts in places:
        if not os.path.isfile(notice):
            continue
        body = read(notice)
        if not texts:  # Debian copyright file, texts included
            return body, True
        body = html_text(body)
        # Every license of the in-tree files needs its text.
        in_tree = body.rsplit("Out-of-tree dependencies", 1)[0]
        wanted = set()
        for expression in re.findall(r"(?m)^\s*License:(.+)$", in_tree):
            wanted.update(re.findall(r"[A-Za-z0-9.+-]+", expression))
        wanted -= {"AND", "OR", "WITH"}
        have = {}
        if os.path.isdir(texts):
            have = {os.path.splitext(n)[0]: os.path.join(texts, n) for n in os.listdir(texts)}
        if not wanted or wanted - have.keys():
            missing = ", ".join(sorted(wanted - have.keys())) or "no license named"
            die(f"Rust standard library notice {notice}: texts missing in {texts}: {missing}")
        parts = [body]
        # Only the licenses the library notice refers to.
        for name in sorted(have):
            if name in wanted or name in body:
                parts.append(f"--- {name} ---\n\n{read(have[name])}")
        return "\n\n".join(parts), False
    die("no Rust standard library notice found")


def locked_std_packages(lock):
    """Packages the sysroot crate depends on, according to the library's Cargo.lock."""
    with open(lock, "rb") as handle:
        packages = tomllib.load(handle)["package"]
    by_name = {}
    for package in packages:
        by_name.setdefault(package["name"], []).append(package)
    seen, todo = {}, ["sysroot"]
    while todo:
        # "name", "name version" or "name version (source)"
        name, *version = todo.pop().split(" ")[:2]
        for package in by_name.get(name, []):
            key = (name, package["version"])
            if key in seen or (version and package["version"] != version[0]):
                continue
            seen[key] = package
            todo.extend(package.get("dependencies", []))
    return [seen[key] for key in sorted(seen)]


def check_source_versions(libdir, rlibs, crates):
    """Stop if the toolchain's libraries name other crate versions than the sources."""
    binary = b""
    for path in rlibs:
        with open(os.path.join(libdir, path), "rb") as handle:
            binary += handle.read()
    versions = {}
    for package in crates:
        versions.setdefault(package["name"], []).append(package["version"])
    for name, known in versions.items():
        prefix = f"vendor/{name}-".encode()
        if re.search(re.escape(prefix) + rb"\d", binary) and not any(
            prefix + version.encode() in binary for version in known
        ):
            die(f"Rust library sources do not match the toolchain: other version of {name}")


def std_sources(sysroot, target, covers_in_tree_components=False):
    """Sections for the code in the standard library that is not the Rust project's own."""
    source = f"{sysroot}/lib/rustlib/src/rust"
    library = f"{source}/library"
    lock = f"{library}/Cargo.lock"
    if not os.path.isfile(lock):
        die(f"Rust library sources not found in {library} (distribution package or "
            "rustup component rust-src)")

    # The crates the toolchain actually ships for this target.
    libdir = rustc_print("target-libdir", "--target", target)
    rlibs = {}
    for entry in os.listdir(libdir) if os.path.isdir(libdir) else []:
        match = re.fullmatch(r"lib(\w+)-[0-9a-f]+\.rlib", entry)
        if match:
            rlibs[match[1]] = entry
    if "std" not in rlibs:
        die(f"no standard library for {target} in {libdir}")
    # Crates without "source" are part of the Rust source tree.
    crates = [p for p in locked_std_packages(lock)
              if "source" in p and p["name"].replace("-", "_") in rlibs]
    check_source_versions(libdir, rlibs.values(), crates)

    out = []
    components = set(STD_COMPONENTS)
    for entry in os.listdir(library):
        path = os.path.join(library, entry)
        if entry != "vendor" and os.path.isdir(path) and license_files(path, entry):
            components.add(entry)
    for component in sorted(components):
        path = os.path.join(library, component)
        files = license_files(path, component) if os.path.isdir(path) else []
        if not has_terms(files):
            if covers_in_tree_components:
                continue
            die(f"no license text in {path}")
        out.append(section(f"Rust standard library: library/{component}",
                           "\n\n".join(file_blocks(files))))

    missing = []
    for crate in crates:
        label = f"{crate['name']} {crate['version']}"
        root = f"{library}/vendor/{crate['name']}-{crate['version']}"
        text = None
        if os.path.isfile(f"{root}/Cargo.toml"):
            with open(f"{root}/Cargo.toml", "rb") as handle:
                package = tomllib.load(handle)["package"]
            text = crate_section(f"Rust standard library dependency: {label}", package, root)
        if text is None:
            missing.append(label)
        else:
            out.append(text)
    if missing:
        die("no license text for standard library dependencies: " + ", ".join(missing))

    if "-musl" in target:  # unwinder linked into static musl binaries
        path = f"{source}/src/llvm-project/libunwind/LICENSE.TXT"
        if not os.path.isfile(path):
            die(f"LLVM libunwind license not found: {path}")
        out.append(section("LLVM libunwind", read(path)))
    return out


def musl_notice():
    explicit = os.environ.get("CT_MUSL_COPYRIGHT")
    if explicit:
        if not os.path.isfile(explicit):
            die("CT_MUSL_COPYRIGHT does not name a file")
        return read(explicit)
    for path in ("/usr/share/licenses/musl/COPYRIGHT", "/usr/share/doc/musl/copyright"):
        if os.path.isfile(path):
            return read(path)
    die("musl copyright file not found (install musl or set CT_MUSL_COPYRIGHT)")


def section(title, body):
    return f"{RULE}\n{title}\n{RULE}\n\n{body}\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--manifest-path", default="Cargo.toml")
    parser.add_argument("--target", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    out = [
        f"Third-party software in the clustertop binary for {args.target}.\n"
        "clustertop's own terms are in LICENSE-MIT, LICENSE-APACHE and NOTICE.\n"
    ]
    missing = []
    for package in third_party_crates(args.manifest_path, args.target):
        label = f"{package['name']} {package['version']}"
        text = crate_section(label, package, os.path.dirname(package["manifest_path"]))
        if text is None:
            missing.append(label)
        else:
            out.append(text)
    if missing:
        die("no license text in: " + ", ".join(missing))

    sysroot = rustc_print("sysroot")
    notice, covers_in_tree = std_notice(sysroot)
    out.append(section("Rust standard library", notice))
    out.extend(std_sources(sysroot, args.target, covers_in_tree_components=covers_in_tree))
    if "-musl" in args.target:
        out.append(section("musl libc", musl_notice()))

    with open(args.out, "w", encoding="utf-8") as handle:
        handle.write("\n".join(out))


if __name__ == "__main__":
    main()

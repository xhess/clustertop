#!/usr/bin/env python3
"""Write THIRD-PARTY-LICENSES for one clustertop build (stdlib only, offline).

Covers every crate reachable over normal dependencies for the target (from
`cargo metadata`), the Rust standard library and, for musl targets, musl.
A crate without a license text is an error. Toolchain notices are taken from
this system; what is missing there is reported and stated in the output.
"""

import argparse
import html
import json
import os
import re
import subprocess
import sys

# File names carrying license terms; COPYRIGHT and NOTICE files are only additions.
TERMS = re.compile(r"(?i)^(un)?licen[cs]e|^copying")
NOTICES = re.compile(r"(?i)^(copyright|notice)")
RULE = "=" * 78


def warn(message):
    print(f"third-party-licenses: {message}", file=sys.stderr)


def die(message):
    warn(message)
    sys.exit(1)


def read(path):
    with open(path, encoding="utf-8", errors="replace") as handle:
        return handle.read().replace("\r\n", "\n").strip("\n")


def crate_files(package):
    """(name relative to the crate, path, carries license terms) of one crate."""
    root = os.path.dirname(package["manifest_path"])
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
    declared = package.get("license_file")
    if declared:
        path = os.path.join(root, declared)
        if not os.path.isfile(path):
            die(f"{package['name']} {package['version']}: license-file is missing")
        found[os.path.realpath(path)] = (os.path.basename(path), path, True)
    return sorted(found.values())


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


def std_notices():
    """Notices of the Rust standard library as shipped with the toolchain in use."""
    rustc = os.environ.get("RUSTC", "rustc")
    sysroot = subprocess.run(
        [rustc, "--print", "sysroot"], check=True, stdout=subprocess.PIPE, text=True
    ).stdout.strip()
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
        if notice.endswith((".html", ".rustc")):
            body = html_text(body)
        parts = [body]
        if texts and os.path.isdir(texts):
            for name in sorted(os.listdir(texts)):
                # Only the licenses the library notice refers to.
                if os.path.splitext(name)[0] in body:
                    parts.append(f"--- {name} ---\n\n{read(os.path.join(texts, name))}")
        return "\n\n".join(parts)
    return None


def musl_notice():
    explicit = os.environ.get("CT_MUSL_COPYRIGHT")
    if explicit:
        if not os.path.isfile(explicit):
            die("CT_MUSL_COPYRIGHT does not name a file")
        return read(explicit)
    for path in ("/usr/share/licenses/musl/COPYRIGHT", "/usr/share/doc/musl/copyright"):
        if os.path.isfile(path):
            return read(path)
    return None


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
        files = crate_files(package)
        if not any(terms and read(path).strip() for _, path, terms in files):
            missing.append(label)
            continue
        head = f"License: {package['license'] or 'see the license file'}"
        if package.get("repository"):
            head += f"\nSource: {package['repository']}"
        body = [head] + [f"--- {name} ---\n\n{read(path)}" for name, path, _ in files]
        out.append(section(label, "\n\n".join(body)))
    if missing:
        die("no license text in: " + ", ".join(missing))

    toolchain = [("Rust standard library", std_notices())]
    if "-musl" in args.target:
        toolchain.append(("musl libc", musl_notice()))
    for title, body in toolchain:
        if body is None:
            warn(f"WARNING: no {title} notice found on this system; not included")
            body = "The notice was not available on the build system and is not included."
        out.append(section(title, body))

    with open(args.out, "w", encoding="utf-8") as handle:
        handle.write("\n".join(out))


if __name__ == "__main__":
    main()

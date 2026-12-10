#!/usr/bin/env python3
"""Unit tests for packaging/third-party-licenses.py (stdlib only)."""

import importlib.util
import io
import os
import tempfile
import unittest
from contextlib import redirect_stderr
from unittest import mock


def load_module():
    path = os.path.join(os.path.dirname(__file__), "third-party-licenses.py")
    spec = importlib.util.spec_from_file_location("third_party_licenses", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


TPL = load_module()


def make_fake_sysroot(root, *, missing_backtrace_license=False):
    library = os.path.join(root, "lib", "rustlib", "src", "rust", "library")
    os.makedirs(library, exist_ok=True)
    with open(os.path.join(library, "Cargo.lock"), "w", encoding="utf-8") as handle:
        handle.write('[[package]]\nname = "sysroot"\nversion = "0.0.0"\n')

    for component in TPL.STD_COMPONENTS:
        comp_dir = os.path.join(library, component)
        os.makedirs(comp_dir, exist_ok=True)
        if missing_backtrace_license and component == "backtrace":
            continue
        with open(os.path.join(comp_dir, "LICENSE-MIT"), "w", encoding="utf-8") as handle:
            handle.write("MIT License\n")

    libdir = os.path.join(root, "lib", "rustlib", "x86_64-unknown-linux-gnu", "lib")
    os.makedirs(libdir, exist_ok=True)
    with open(os.path.join(libdir, "libstd-0123456789abcdef.rlib"), "wb") as handle:
        handle.write(b"fake rlib")
    return libdir


class ThirdPartyLicensesTest(unittest.TestCase):
    def test_missing_backtrace_license_fails_without_debian_copyright(self):
        with tempfile.TemporaryDirectory() as tmp:
            libdir = make_fake_sysroot(tmp, missing_backtrace_license=True)
            stderr = io.StringIO()
            with mock.patch.object(TPL, "rustc_print", return_value=libdir):
                with redirect_stderr(stderr), self.assertRaises(SystemExit) as ctx:
                    TPL.std_sources(tmp, "x86_64-unknown-linux-gnu", covers_in_tree_components=False)
            self.assertEqual(ctx.exception.code, 1)
            self.assertIn("library/backtrace", stderr.getvalue())

    def test_missing_backtrace_license_allowed_with_debian_copyright(self):
        with tempfile.TemporaryDirectory() as tmp:
            libdir = make_fake_sysroot(tmp, missing_backtrace_license=True)
            with mock.patch.object(TPL, "rustc_print", return_value=libdir):
                sections = TPL.std_sources(
                    tmp, "x86_64-unknown-linux-gnu", covers_in_tree_components=True
                )
            joined = "\n".join(sections)
            self.assertNotIn("Rust standard library: library/backtrace", joined)
            self.assertIn("Rust standard library: library/compiler-builtins", joined)
            self.assertIn("Rust standard library: library/stdarch", joined)

    def test_all_components_present_succeeds(self):
        with tempfile.TemporaryDirectory() as tmp:
            libdir = make_fake_sysroot(tmp, missing_backtrace_license=False)
            with mock.patch.object(TPL, "rustc_print", return_value=libdir):
                sections = TPL.std_sources(
                    tmp, "x86_64-unknown-linux-gnu", covers_in_tree_components=False
                )
            joined = "\n".join(sections)
            self.assertIn("Rust standard library: library/backtrace", joined)
            self.assertIn("Rust standard library: library/stdarch", joined)


if __name__ == "__main__":
    unittest.main()

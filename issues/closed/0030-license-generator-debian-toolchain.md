# 0030: Third-party license generator fails with Debian's Rust toolchain
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-12-10
## Description
`packaging/third-party-licenses.py` stops with Debian 13's `rustc` and `rust-src` 1.85: no license text in `library/backtrace` of the packaged sources. A build with that toolchain cannot produce `THIRD-PARTY-LICENSES`.
## Acceptance criteria
- The file is generated with Debian's toolchain with all required texts, or the limitation and a supported way around it are documented.

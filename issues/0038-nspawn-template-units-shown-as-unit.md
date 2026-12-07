# 0038: systemd-nspawn template units are shown as plain units
- Status: open
- Type: bug
- Opened: 2026-12-07
## Description
The classifier (`crates/ct-collect/src/cgroup_classify.rs`) knows nspawn containers only as `machine-<name>.scope`. A cgroup `machine.slice/systemd-nspawn@<name>.service`, which the `systemd-nspawn@.service` template would create, is listed as `unit`.
## Acceptance criteria
- The cgroup layout of a container started with `machinectl start` is verified on a real host.
- Such containers are classified as nspawn, with the machine name.
## Notes
Seen with synthetic data while making the README screenshots; not observed on a real host.

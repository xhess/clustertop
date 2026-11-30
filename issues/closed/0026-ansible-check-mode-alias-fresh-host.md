# 0026: Ansible check mode fails for the alias on a fresh host
- Status: closed
- Type: bug
- Opened: 2026-11-28
- Closed: 2026-11-30 (fix(ansible): pass check mode with the alias on a fresh host)
## Description
With `clustertop_alias: true`, `ansible-playbook --check` fails on a host that has no `/usr/bin/clustertop` yet. The task "Create the ct alias" (`roles/clustertop/tasks/alias.yml`) reports `src file does not exist, use 'force=yes' if you really want to create the link: /usr/bin/clustertop`: check mode skips the installation, so the link target is missing. Observed at `v2026.11.0.17` on Debian 13 and Arch. A normal run succeeds, nothing is changed on the host, and hosts without the alias pass check mode.
## Acceptance criteria
- Check mode with `clustertop_alias: true` succeeds on a fresh host.
- The refusal of a foreign `/usr/bin/ct` still works, also in check mode.
## Notes
Fix: "Create the ct alias" sets `force` only in check mode, so the missing link target is accepted there; the assert before it still decides what may exist at `/usr/bin/ct`. A real run is unchanged.

Verified 2026-11-30 with the role of the working tree and the x86_64 tarball of `v2026.11.0.20`, on throwaway Debian 13 and Arch containers without network, run from a controller with ansible-core 2.22.0 over the Incus connection plugin (as root, without become):
- Before the fix, check mode with the alias on a fresh host fails as described.
- Check mode with the alias succeeds on a fresh host and on a host installed without the alias, reports the link as changed and changes nothing. On a host with the alias it reports no change.
- A foreign `/usr/bin/ct` is refused and left as it was: in check mode on a fresh host (file, symlink, dangling symlink, directory), in check mode and in a real run on an installed host (file, symlink).
- Real install, then the alias added, then a second run without changes; `ct --version` works.
- Outside check mode, the alias tasks alone still fail when `/usr/bin/clustertop` is missing.
- `yamllint`, `ansible-lint`, `ansible-playbook --syntax-check` and `./scripts/check.sh` pass.

Not tested: SSH with sudo, and `clustertop_agent: true` (check mode skips the agent tasks).

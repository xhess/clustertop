# 0026: Ansible check mode fails for the alias on a fresh host
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
With `clustertop_alias: true`, `ansible-playbook --check` fails on a host that has no `/usr/bin/clustertop` yet. The task "Create the ct alias" (`roles/clustertop/tasks/alias.yml`) reports `src file does not exist, use 'force=yes' if you really want to create the link: /usr/bin/clustertop`: check mode skips the installation, so the link target is missing. Observed at `v2026.11.0.17` on Debian 13 and Arch. A normal run succeeds, nothing is changed on the host, and hosts without the alias pass check mode.
## Acceptance criteria
- Check mode with `clustertop_alias: true` succeeds on a fresh host.
- The refusal of a foreign `/usr/bin/ct` still works, also in check mode.

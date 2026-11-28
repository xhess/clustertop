# Ansible (optional deployment)

The role [`roles/clustertop`](roles/clustertop) installs clustertop from a release tarball that
lies on the controller (build it with [`scripts/package.sh`](../scripts/package.sh), see
[`packaging/README.md`](../packaging/README.md)). It downloads nothing and knows no host,
repository or user names.

```sh
cp ansible/inventory.example.yml /path/to/inventory.yml   # then adapt it
cd ansible && ansible-playbook -i /path/to/inventory.yml site.yml
```

The example derives `clustertop_dist_dir` from the inventory location; with your own inventory,
set it to an absolute path.

| Variable | Default | Meaning |
|---|---|---|
| `clustertop_version` | `""` | release to install (`YYYY.MM.major.minor`) |
| `clustertop_dist_dir` | `""` | directory on the controller with the tarballs and `SHA256SUMS` |
| `clustertop_tarball` | derived | full tarball path; overrides the two above |
| `clustertop_agent` | `false` | install and enable the Tier 2 agent socket |
| `clustertop_agent_users` | `[]` | existing users added to group `clustertop` |
| `clustertop_alias` | `false` | link `/usr/bin/ct` to `clustertop` |

- The tarball is verified before it is unpacked, against `SHA256SUMS` in `clustertop_dist_dir`
  (without that variable, next to `clustertop_tarball`). A missing file or entry stops the role.
- Group `clustertop` is a privilege: members can read the process metadata of all users,
  including command lines ([ADR 0007](../ADR/0007-tier2-socket-access.md)).
- The program goes to `/usr/bin/clustertop`, units to `/etc/systemd/system`. Do not use the role
  on a node that has the `.deb` or Arch package installed; the role stops there before it changes
  anything.
- The role only adds and updates. Setting an option back to `false` removes nothing, and there is
  no uninstall.
- Check mode does not cover the files from the tarball or the agent setup.

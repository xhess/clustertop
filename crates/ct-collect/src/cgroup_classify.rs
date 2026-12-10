//! Pure, table-driven cgroup v2 path classifier (see ADR 0004).

use ct_proto::{CgroupId, CgroupKind};

/// Classification result for a cgroup v2 path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CgroupClassification {
    /// Detected container runtime or systemd unit kind.
    pub kind: CgroupKind,
    /// Display name (container name, 12-char short ID, unit name, or UID).
    pub name: String,
    /// Full container runtime ID when applicable (Docker, Podman, Kubernetes).
    pub runtime_id: Option<String>,
    /// Nearest enclosing ancestor cgroup path that also classifies as a container or unit.
    pub parent: Option<CgroupId>,
}

struct SegmentRule {
    prefix: &'static str,
    suffix: &'static str,
    kind: CgroupKind,
    is_runtime_id: bool,
    keep_full_name: bool,
}

const SEGMENT_RULES: &[SegmentRule] = &[
    SegmentRule {
        prefix: "lxc.payload.",
        suffix: "",
        kind: CgroupKind::IncusLxc,
        is_runtime_id: false,
        keep_full_name: false,
    },
    SegmentRule {
        prefix: "docker-",
        suffix: ".scope",
        kind: CgroupKind::Docker,
        is_runtime_id: true,
        keep_full_name: false,
    },
    SegmentRule {
        prefix: "libpod-",
        suffix: ".scope",
        kind: CgroupKind::Podman,
        is_runtime_id: true,
        keep_full_name: false,
    },
    SegmentRule {
        prefix: "machine-",
        suffix: ".scope",
        kind: CgroupKind::Nspawn,
        is_runtime_id: false,
        keep_full_name: false,
    },
    SegmentRule {
        prefix: "systemd-nspawn@",
        suffix: ".service",
        kind: CgroupKind::Nspawn,
        is_runtime_id: false,
        keep_full_name: false,
    },
    SegmentRule {
        prefix: "user@",
        suffix: ".service",
        kind: CgroupKind::SystemdUser,
        is_runtime_id: false,
        keep_full_name: false,
    },
    SegmentRule {
        prefix: "",
        suffix: ".service",
        kind: CgroupKind::SystemdUnit,
        is_runtime_id: false,
        keep_full_name: true,
    },
];

const IGNORED_PREFIXES: &[&str] = &["libpod-conmon-", "lxc.monitor."];

const K8S_RUNTIME_PREFIXES: &[&str] = &["crio-", "docker-", "cri-containerd-", "containerd-"];

/// Classifies a cgroup v2 path (either `/sys/fs/cgroup/...` or relative `/...`).
///
/// Returns `None` for root/slice/internal cgroups and explicitly ignored patterns
/// (`libpod-conmon-*`, `lxc.monitor.*`).
#[must_use]
pub fn classify_cgroup(path: &str) -> Option<CgroupClassification> {
    let segs = normalize_segments(path);
    if segs.is_empty() {
        return None;
    }

    if segs
        .iter()
        .any(|seg| IGNORED_PREFIXES.iter().any(|p| seg.starts_with(p)))
    {
        return None;
    }

    let (kind, name, runtime_id) = classify_segments(&segs)?;

    let mut parent = None;
    for end in (1..segs.len()).rev() {
        if classify_segments(&segs[..end]).is_some() {
            parent = Some(CgroupId::new(format!("/{}", segs[..end].join("/"))));
            break;
        }
    }

    Some(CgroupClassification {
        kind,
        name,
        runtime_id,
        parent,
    })
}

/// Normalizes a cgroup v2 path into its canonical `CgroupId` (`"/..."`).
///
/// Every byte of a segment is part of the name, whitespace included.
#[must_use]
pub fn canonical_cgroup_id(path: &str) -> CgroupId {
    let segs = normalize_segments(path);
    if segs.is_empty() {
        CgroupId::new("/")
    } else {
        CgroupId::new(format!("/{}", segs.join("/")))
    }
}

pub(crate) fn normalize_segments(path: &str) -> Vec<&str> {
    let rel = path.strip_prefix("/sys/fs/cgroup").unwrap_or(path);
    rel.split('/').filter(|s| !s.is_empty()).collect()
}

fn is_container_kind(kind: CgroupKind) -> bool {
    matches!(
        kind,
        CgroupKind::IncusLxc
            | CgroupKind::Docker
            | CgroupKind::Podman
            | CgroupKind::Nspawn
            | CgroupKind::Kubernetes
    )
}

/// Length of the shortest prefix of `segs` that classifies as a container cgroup.
pub(crate) fn outermost_container(segs: &[&str]) -> Option<usize> {
    for end in 1..=segs.len() {
        if IGNORED_PREFIXES
            .iter()
            .any(|p| segs[end - 1].starts_with(p))
        {
            return None;
        }
        if let Some((kind, _, _)) = classify_segments(&segs[..end]) {
            if is_container_kind(kind) {
                return Some(end);
            }
        }
    }
    None
}

fn short_12(s: &str) -> &str {
    s.char_indices().nth(12).map_or(s, |(idx, _)| &s[..idx])
}

fn classify_segments(segs: &[&str]) -> Option<(CgroupKind, String, Option<String>)> {
    let last = *segs.last()?;

    if let Some(k8s) = classify_k8s(segs) {
        return Some(k8s);
    }

    if segs.len() >= 2 && segs[segs.len() - 2] == "docker" && !last.is_empty() {
        return Some((
            CgroupKind::Docker,
            short_12(last).to_owned(),
            Some(last.to_owned()),
        ));
    }

    for rule in SEGMENT_RULES {
        let Some(after_prefix) = last.strip_prefix(rule.prefix) else {
            continue;
        };
        let Some(inner) = after_prefix.strip_suffix(rule.suffix) else {
            continue;
        };
        if inner.is_empty() {
            continue;
        }
        let name = if rule.keep_full_name {
            last.to_owned()
        } else if rule.is_runtime_id {
            short_12(inner).to_owned()
        } else {
            inner.to_owned()
        };
        let runtime_id = rule.is_runtime_id.then(|| inner.to_owned());
        return Some((rule.kind, name, runtime_id));
    }

    None
}

fn classify_k8s(segs: &[&str]) -> Option<(CgroupKind, String, Option<String>)> {
    if segs.len() < 2 {
        return None;
    }
    let last = segs[segs.len() - 1];
    let prev = segs[segs.len() - 2];

    let pod_uid = if let Some(rest) = prev.strip_prefix("kubepods") {
        // systemd driver: `kubepods-*-pod<uid>.slice` or `kubepods-pod<uid>.slice`
        let without_slice = rest.strip_suffix(".slice")?;
        let idx = without_slice.find("-pod")?;
        let uid = &without_slice[idx + 4..];
        if uid.is_empty() {
            return None;
        }
        uid
    } else {
        // cgroupfs driver: `kubepods*/.../pod<uid>/<cid>`
        let uid = prev.strip_prefix("pod")?;
        let has_kubepods = segs[..segs.len() - 2]
            .iter()
            .any(|s| s.starts_with("kubepods"));
        if !has_kubepods || uid.is_empty() {
            return None;
        }
        uid
    };

    let mut cid = last.strip_suffix(".scope").unwrap_or(last);
    for prefix in K8S_RUNTIME_PREFIXES {
        if let Some(stripped) = cid.strip_prefix(prefix) {
            cid = stripped;
            break;
        }
    }
    if cid.is_empty() {
        return None;
    }

    let name = format!("{}/{}", short_12(pod_uid), short_12(cid));
    Some((CgroupKind::Kubernetes, name, Some(cid.to_owned())))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Case {
        path: &'static str,
        expected: Option<(
            CgroupKind,
            &'static str,
            Option<&'static str>,
            Option<&'static str>,
        )>,
    }

    fn check_cases(cases: &[Case]) {
        for c in cases {
            let got = classify_cgroup(c.path);
            match c.expected {
                None => assert!(got.is_none(), "expected None for {}, got {got:?}", c.path),
                Some((kind, name, runtime_id, parent)) => {
                    let got = got.unwrap_or_else(|| panic!("expected Some for {}", c.path));
                    assert_eq!(got.kind, kind, "kind mismatch for {}", c.path);
                    assert_eq!(got.name, name, "name mismatch for {}", c.path);
                    assert_eq!(
                        got.runtime_id.as_deref(),
                        runtime_id,
                        "runtime_id mismatch for {}",
                        c.path
                    );
                    assert_eq!(
                        got.parent.as_ref().map(CgroupId::as_str),
                        parent,
                        "parent mismatch for {}",
                        c.path
                    );
                }
            }
        }
    }

    #[test]
    fn classifies_containers_and_ignores_internal_cgroups() {
        let cases = [
            // Root and slices -> None
            Case {
                path: "/sys/fs/cgroup",
                expected: None,
            },
            Case {
                path: "/sys/fs/cgroup/system.slice",
                expected: None,
            },
            Case {
                path: "/sys/fs/cgroup/user.slice/user-1000.slice",
                expected: None,
            },
            // Debian / Incus LXC
            Case {
                path: "/sys/fs/cgroup/lxc.payload.web-01",
                expected: Some((CgroupKind::IncusLxc, "web-01", None, None)),
            },
            Case {
                path: "/lxc.payload.app-01/init.scope",
                expected: None,
            },
            Case {
                path: "/lxc.payload.app-01/system.slice/nginx.service",
                expected: Some((
                    CgroupKind::SystemdUnit,
                    "nginx.service",
                    None,
                    Some("/lxc.payload.app-01"),
                )),
            },
            // Ignored Incus monitor & Podman conmon (even nested under user@1000.service)
            Case {
                path: "/sys/fs/cgroup/lxc.monitor.web-01",
                expected: None,
            },
            Case {
                path: "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-conmon-0123456789abcdef0123456789abcdef.scope",
                expected: None,
            },
            // Docker (systemd & cgroupfs)
            Case {
                path: "/sys/fs/cgroup/system.slice/docker-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.scope",
                expected: Some((
                    CgroupKind::Docker,
                    "0123456789ab",
                    Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"),
                    None,
                )),
            },
            Case {
                path: "/sys/fs/cgroup/docker/fedcba9876543210fedcba9876543210",
                expected: Some((
                    CgroupKind::Docker,
                    "fedcba987654",
                    Some("fedcba9876543210fedcba9876543210"),
                    None,
                )),
            },
            // Nested Docker inside Incus
            Case {
                path: "/sys/fs/cgroup/lxc.payload.app-01/system.slice/docker-0123456789abcdef.scope",
                expected: Some((
                    CgroupKind::Docker,
                    "0123456789ab",
                    Some("0123456789abcdef"),
                    Some("/lxc.payload.app-01"),
                )),
            },
            // Rootless Podman under user@1000.service
            Case {
                path: "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-abcdef0123456789abcdef0123456789.scope",
                expected: Some((
                    CgroupKind::Podman,
                    "abcdef012345",
                    Some("abcdef0123456789abcdef0123456789"),
                    Some("/user.slice/user-1000.slice/user@1000.service"),
                )),
            },
            // Podman internal container sub-cgroup -> None (avoid double counting)
            Case {
                path: "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/user.slice/libpod-abcdef0123456789.scope/container",
                expected: None,
            },
        ];
        check_cases(&cases);
    }

    #[test]
    fn whitespace_is_part_of_the_name() {
        let cases = [
            // Not a unit: the name does not end in `.service`.
            Case {
                path: "/system.slice/sshd.service ",
                expected: None,
            },
            Case {
                path: "/lxc.payload.web-01 ",
                expected: Some((CgroupKind::IncusLxc, "web-01 ", None, None)),
            },
            Case {
                path: "/lxc.payload.app-01 /system.slice/ nginx.service",
                expected: Some((
                    CgroupKind::SystemdUnit,
                    " nginx.service",
                    None,
                    Some("/lxc.payload.app-01 "),
                )),
            },
        ];
        check_cases(&cases);
        assert_eq!(canonical_cgroup_id("/a /b\t").as_str(), "/a /b\t");
    }

    #[test]
    fn classifies_nspawn_k8s_and_systemd_units() {
        let cases = [
            // systemd-nspawn
            Case {
                path: "/sys/fs/cgroup/machine.slice/machine-debian\\x2d01.scope",
                expected: Some((CgroupKind::Nspawn, "debian\\x2d01", None, None)),
            },
            Case {
                path: "/sys/fs/cgroup/machine.slice/systemd-nspawn@debian-01.service",
                expected: Some((CgroupKind::Nspawn, "debian-01", None, None)),
            },
            Case {
                path: "/sys/fs/cgroup/machine.slice/systemd-nspawn@debian-01.service/system.slice/nginx.service",
                expected: Some((
                    CgroupKind::SystemdUnit,
                    "nginx.service",
                    None,
                    Some("/machine.slice/systemd-nspawn@debian-01.service"),
                )),
            },
            // k3s / Kubernetes (cgroupfs)
            Case {
                path: "/sys/fs/cgroup/kubepods/burstable/pod12345678-1234-1234-1234-1234567890ab/aabbccddeeff00112233445566778899",
                expected: Some((
                    CgroupKind::Kubernetes,
                    "12345678-123/aabbccddeeff",
                    Some("aabbccddeeff00112233445566778899"),
                    None,
                )),
            },
            // Kubernetes (systemd crio & docker)
            Case {
                path: "/sys/fs/cgroup/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod99887766_5544_3322_1100_aabbccddeeff.slice/crio-11223344556677889900aabbccddeeff.scope",
                expected: Some((
                    CgroupKind::Kubernetes,
                    "99887766_554/112233445566",
                    Some("11223344556677889900aabbccddeeff"),
                    None,
                )),
            },
            Case {
                path: "/sys/fs/cgroup/kubepods.slice/kubepods-besteffort.slice/kubepods-besteffort-podaaaabbbbcccc.slice/docker-00112233445566778899.scope",
                expected: Some((
                    CgroupKind::Kubernetes,
                    "aaaabbbbcccc/001122334455",
                    Some("00112233445566778899"),
                    None,
                )),
            },
            // systemd user & unit
            Case {
                path: "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service",
                expected: Some((CgroupKind::SystemdUser, "1000", None, None)),
            },
            Case {
                path: "/sys/fs/cgroup/system.slice/sshd.service",
                expected: Some((CgroupKind::SystemdUnit, "sshd.service", None, None)),
            },
        ];
        check_cases(&cases);
    }
}

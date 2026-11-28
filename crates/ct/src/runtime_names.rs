//! Lazy Docker and Podman container name resolution with per-node TTL caching.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ct_proto::{CgroupKind, CgroupSample, NodeId};

use crate::transport::Transport;

/// Default TTL between runtime name refreshes on a node.
pub const RUNTIME_NAME_TTL: Duration = Duration::from_secs(30);

/// Maximum time to wait for the one-shot `docker ps` / `podman ps` probe.
pub const RUNTIME_NAME_TIMEOUT: Duration = Duration::from_secs(3);

/// Maximum stdout bytes accepted from [`RUNTIME_NAMES_SCRIPT`].
const MAX_RUNTIME_NAMES_BYTES: usize = 256 * 1024;

/// One-shot POSIX `sh` script that queries `docker ps` and `podman ps` if installed.
pub const RUNTIME_NAMES_SCRIPT: &str = r"# shellcheck shell=sh
{
    if command -v docker >/dev/null 2>&1; then
        docker ps -a --no-trunc --format '{{.ID}}\t{{.Names}}' 2>/dev/null || :
    fi
    if command -v podman >/dev/null 2>&1; then
        podman ps -a --no-trunc --format '{{.ID}}\t{{.Names}}' 2>/dev/null || :
    fi
}
";

/// Per-node cache of container runtime ID -> container name mappings.
#[derive(Debug, Clone)]
pub struct RuntimeNameCache {
    names: HashMap<String, String>,
    last_attempt: Option<Instant>,
    ttl: Duration,
}

impl Default for RuntimeNameCache {
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeNameCache {
    /// Creates an empty cache with the default 30-second TTL.
    #[must_use]
    pub fn new() -> Self {
        Self::with_ttl(RUNTIME_NAME_TTL)
    }

    /// Creates an empty cache with a custom TTL.
    #[must_use]
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            names: HashMap::new(),
            last_attempt: None,
            ttl,
        }
    }

    /// Returns `true` if the cache has never been populated or its TTL has elapsed.
    #[must_use]
    pub fn is_stale(&self, now: Instant) -> bool {
        self.last_attempt
            .is_none_or(|t| now.saturating_duration_since(t) >= self.ttl)
    }

    /// Replaces cached names and records the refresh timestamp.
    pub fn update(&mut self, names: HashMap<String, String>, now: Instant) {
        self.names = names;
        self.last_attempt = Some(now);
    }

    /// Records a failed/timed-out refresh attempt without discarding prior cached names.
    pub fn mark_attempted(&mut self, now: Instant) {
        self.last_attempt = Some(now);
    }

    /// Enriches `Docker` and `Podman` [`CgroupSample`] entries from the cached mappings.
    pub fn enrich(&self, cgroups: &mut [CgroupSample]) {
        enrich_cgroup_names(cgroups, &self.names);
    }

    /// Refreshes the cache at most once per TTL when `cgroups` contains Docker/Podman
    /// entries, then enriches `cgroups` in place.
    pub async fn maybe_refresh_and_enrich<T: Transport>(
        &mut self,
        node: &NodeId,
        transport: &T,
        cgroups: &mut [CgroupSample],
    ) {
        self.maybe_refresh_and_enrich_with_timeout(node, transport, cgroups, RUNTIME_NAME_TIMEOUT)
            .await;
    }

    async fn maybe_refresh_and_enrich_with_timeout<T: Transport>(
        &mut self,
        node: &NodeId,
        transport: &T,
        cgroups: &mut [CgroupSample],
        timeout: Duration,
    ) {
        let now = Instant::now();
        if needs_runtime_names(cgroups) && self.is_stale(now) {
            match fetch_runtime_names(node, transport, timeout).await {
                Some(names) => self.update(names, Instant::now()),
                None => self.mark_attempted(Instant::now()),
            }
        }
        self.enrich(cgroups);
    }
}

/// Returns `true` if any cgroup sample is a Docker or Podman container with a `runtime_id`.
#[must_use]
pub fn needs_runtime_names(cgroups: &[CgroupSample]) -> bool {
    cgroups.iter().any(|cg| {
        matches!(cg.kind, CgroupKind::Docker | CgroupKind::Podman) && cg.runtime_id.is_some()
    })
}

/// Parses `ID\tName` lines from `docker ps` / `podman ps` into a lookup map.
///
/// Stores both the full ID and its 12-character short prefix so lookups succeed
/// regardless of whether the cgroup path or CLI output uses full or short IDs.
#[must_use]
pub fn parse_runtime_names(output: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches('\r');
        let Some((id_raw, name_raw)) = line.split_once('\t') else {
            continue;
        };
        let id = id_raw.trim();
        let name = name_raw.trim();
        if id.is_empty() || name.is_empty() {
            continue;
        }
        map.insert(id.to_owned(), name.to_owned());
        let short = short_12(id);
        if short != id {
            map.entry(short.to_owned())
                .or_insert_with(|| name.to_owned());
        }
    }
    map
}

/// Enriches `CgroupSample.name` for `Docker` and `Podman` entries whose `runtime_id`
/// (or its 12-character prefix) is present in `names`.
pub fn enrich_cgroup_names<S: std::hash::BuildHasher>(
    cgroups: &mut [CgroupSample],
    names: &HashMap<String, String, S>,
) {
    if names.is_empty() {
        return;
    }
    for cg in cgroups {
        if !matches!(cg.kind, CgroupKind::Docker | CgroupKind::Podman) {
            continue;
        }
        let Some(rid) = cg.runtime_id.as_deref() else {
            continue;
        };
        if let Some(resolved) = names.get(rid).or_else(|| names.get(short_12(rid))) {
            cg.name = resolved.clone();
        }
    }
}

fn short_12(s: &str) -> &str {
    s.char_indices().nth(12).map_or(s, |(idx, _)| &s[..idx])
}

async fn fetch_runtime_names<T: Transport>(
    node: &NodeId,
    transport: &T,
    timeout: Duration,
) -> Option<HashMap<String, String>> {
    let mut probe = transport
        .spawn_script(node, RUNTIME_NAMES_SCRIPT, 0.0)
        .ok()?;
    let read_fut = async {
        let mut buf = String::new();
        let mut truncated = false;
        let mut read_err = false;
        loop {
            match probe.next_line().await {
                Ok(Some(line)) => {
                    if buf.len().saturating_add(line.len()).saturating_add(1)
                        > MAX_RUNTIME_NAMES_BYTES
                    {
                        truncated = true;
                        break;
                    }
                    buf.push_str(&line);
                    buf.push('\n');
                }
                Ok(None) => break,
                Err(_) => {
                    read_err = true;
                    break;
                }
            }
        }
        (buf, truncated, read_err)
    };

    let Ok((output, truncated, read_err)) = tokio::time::timeout(timeout, read_fut).await else {
        let _ = probe.kill_and_finish().await;
        return None;
    };

    if read_err {
        let _ = probe.kill_and_finish().await;
        return None;
    }

    if truncated {
        let _ = probe.kill_and_finish().await;
        return Some(parse_runtime_names(&output));
    }

    let exit = probe.finish().await.ok()?;
    if exit.code != Some(0) {
        return None;
    }
    Some(parse_runtime_names(&output))
}

#[cfg(test)]
mod tests {
    use ct_proto::{CgroupId, CgroupNet};

    use super::*;

    fn make_sample(kind: CgroupKind, name: &str, runtime_id: Option<&str>) -> CgroupSample {
        CgroupSample {
            id: CgroupId::new(format!("/{name}")),
            kind,
            name: name.to_owned(),
            runtime_id: runtime_id.map(str::to_owned),
            parent: None,
            cpu_pct: 0.0,
            mem_bytes: 0,
            mem_anon_bytes: 0,
            mem_file_bytes: 0,
            io_read_bytes_per_sec: 0.0,
            io_write_bytes_per_sec: 0.0,
            pids: 1,
            net: CgroupNet::Unreadable,
        }
    }

    #[test]
    fn parse_runtime_names_handles_full_and_short_ids_and_ignores_garbage() {
        let output = "\
a1b2c3d4e5f60000111122223333444455556666777788889999aaaabbbbcccc\tweb-01
1234567890ab\tapp-01
malformed-no-tab
\tempty-id
deadbeef0000\t
";
        let map = parse_runtime_names(output);
        assert_eq!(
            map.get("a1b2c3d4e5f60000111122223333444455556666777788889999aaaabbbbcccc")
                .map(String::as_str),
            Some("web-01")
        );
        assert_eq!(map.get("a1b2c3d4e5f6").map(String::as_str), Some("web-01"));
        assert_eq!(map.get("1234567890ab").map(String::as_str), Some("app-01"));
        assert!(!map.contains_key("malformed-no-tab"));
        assert!(!map.contains_key("deadbeef0000"));
    }

    #[test]
    fn enrich_cgroup_names_updates_docker_and_podman_and_preserves_others() {
        let full_docker_id = "a1b2c3d4e5f60000111122223333444455556666777788889999aaaabbbbcccc";
        let full_podman_id = "fedcba9876540000111122223333444455556666777788889999aaaabbbbcccc";
        let unknown_id = "0000111122223333444455556666777788889999aaaabbbbccccddddeeeeffff";

        let names =
            parse_runtime_names(&format!("{full_docker_id}\tweb-01\nfedcba987654\tapp-01\n"));

        let mut samples = vec![
            make_sample(CgroupKind::Docker, "a1b2c3d4e5f6", Some(full_docker_id)),
            make_sample(CgroupKind::Podman, "fedcba987654", Some(full_podman_id)),
            make_sample(CgroupKind::Docker, "000011112222", Some(unknown_id)),
            make_sample(CgroupKind::IncusLxc, "db-01", None),
        ];

        enrich_cgroup_names(&mut samples, &names);

        assert_eq!(samples[0].name, "web-01");
        assert_eq!(samples[1].name, "app-01");
        // Fallback: keeps 12-char short ID when not resolved.
        assert_eq!(samples[2].name, "000011112222");
        // Non-Docker/Podman entries are untouched.
        assert_eq!(samples[3].name, "db-01");
    }

    #[test]
    fn runtime_name_cache_respects_ttl() {
        let mut cache = RuntimeNameCache::with_ttl(Duration::from_secs(30));
        let t0 = Instant::now();
        assert!(cache.is_stale(t0));

        cache.update(parse_runtime_names("a1b2c3d4e5f6\tweb-01\n"), t0);
        assert!(!cache.is_stale(t0 + Duration::from_secs(10)));
        assert!(cache.is_stale(t0 + Duration::from_secs(30)));
    }

    struct ScriptedShTransport {
        script: String,
        spawns: std::sync::atomic::AtomicUsize,
    }

    impl ScriptedShTransport {
        fn new(script: &str) -> Self {
            Self {
                script: script.to_owned(),
                spawns: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn spawn_count(&self) -> usize {
            self.spawns.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl Transport for ScriptedShTransport {
        fn spawn(
            &self,
            node: &NodeId,
            interval_secs: f64,
        ) -> std::io::Result<crate::transport::SpawnedProbe> {
            self.spawn_script(node, "", interval_secs)
        }

        fn spawn_script(
            &self,
            node: &NodeId,
            _script: &str,
            interval_secs: f64,
        ) -> std::io::Result<crate::transport::SpawnedProbe> {
            self.spawns
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            crate::transport::LocalShTransport.spawn_script(node, &self.script, interval_secs)
        }
    }

    #[tokio::test]
    async fn non_utf8_runtime_name_keeps_the_other_names() {
        let node = NodeId::new("node-a");
        let transport =
            ScriptedShTransport::new("printf 'a1b2c3d4e5f6\\tweb\\377\\n1234567890ab\\tapp-01\\n'");
        let names = fetch_runtime_names(&node, &transport, Duration::from_secs(2))
            .await
            .expect("names");
        assert_eq!(names["a1b2c3d4e5f6"], "web\u{fffd}");
        assert_eq!(names["1234567890ab"], "app-01");
    }

    #[tokio::test]
    async fn maybe_refresh_skips_spawn_without_docker_or_podman() {
        let node = NodeId::new("node-a");
        let transport = ScriptedShTransport::new("printf 'a1b2c3d4e5f6\\tweb-01\\n'");
        let mut cache = RuntimeNameCache::new();
        let mut samples = vec![make_sample(CgroupKind::IncusLxc, "db-01", None)];

        cache
            .maybe_refresh_and_enrich_with_timeout(
                &node,
                &transport,
                &mut samples,
                Duration::from_millis(200),
            )
            .await;

        assert_eq!(transport.spawn_count(), 0);
        assert_eq!(samples[0].name, "db-01");
    }

    #[tokio::test]
    async fn maybe_refresh_caches_ttl_and_preserves_names_on_error_and_timeout() {
        let node = NodeId::new("node-a");
        let ok_transport = ScriptedShTransport::new("printf 'a1b2c3d4e5f6\\tweb-01\\n'");
        let mut cache = RuntimeNameCache::with_ttl(Duration::from_secs(30));

        // 1. Populates cache and enriches sample.
        let mut samples = vec![make_sample(
            CgroupKind::Docker,
            "a1b2c3d4e5f6",
            Some("a1b2c3d4e5f60000"),
        )];
        cache
            .maybe_refresh_and_enrich_with_timeout(
                &node,
                &ok_transport,
                &mut samples,
                Duration::from_secs(1),
            )
            .await;
        assert_eq!(ok_transport.spawn_count(), 1);
        assert_eq!(samples[0].name, "web-01");

        // 2. Within TTL: does not respawn.
        let mut samples_again = vec![make_sample(
            CgroupKind::Docker,
            "a1b2c3d4e5f6",
            Some("a1b2c3d4e5f60000"),
        )];
        cache
            .maybe_refresh_and_enrich_with_timeout(
                &node,
                &ok_transport,
                &mut samples_again,
                Duration::from_secs(1),
            )
            .await;
        assert_eq!(ok_transport.spawn_count(), 1);
        assert_eq!(samples_again[0].name, "web-01");

        // 3. Force stale, then hit non-zero exit (transient SSH error): preserves cached names.
        cache.last_attempt = Instant::now().checked_sub(Duration::from_secs(60));
        let err_transport = ScriptedShTransport::new("exit 255");
        let mut samples_err = vec![make_sample(
            CgroupKind::Docker,
            "a1b2c3d4e5f6",
            Some("a1b2c3d4e5f60000"),
        )];
        cache
            .maybe_refresh_and_enrich_with_timeout(
                &node,
                &err_transport,
                &mut samples_err,
                Duration::from_secs(1),
            )
            .await;
        assert_eq!(err_transport.spawn_count(), 1);
        assert_eq!(samples_err[0].name, "web-01");

        // 4. Force stale, then hit timeout: kills child and preserves cached names.
        cache.last_attempt = Instant::now().checked_sub(Duration::from_secs(60));
        let slow_transport = ScriptedShTransport::new("sleep 5");
        let mut samples_slow = vec![make_sample(
            CgroupKind::Docker,
            "a1b2c3d4e5f6",
            Some("a1b2c3d4e5f60000"),
        )];
        cache
            .maybe_refresh_and_enrich_with_timeout(
                &node,
                &slow_transport,
                &mut samples_slow,
                Duration::from_millis(80),
            )
            .await;
        assert_eq!(slow_transport.spawn_count(), 1);
        assert_eq!(samples_slow[0].name, "web-01");
    }
}

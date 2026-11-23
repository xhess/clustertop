//! Read-only discovery of candidate SSH hosts from `~/.ssh/config` and `known_hosts`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Maximum recursion depth for `Include` directives in `ssh_config`.
pub const MAX_INCLUDE_DEPTH: usize = 16;

/// Origin of a discovered SSH host suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshSuggestionSource {
    /// Discovered from a `Host` entry in `ssh_config` (or an included file).
    SshConfig,
    /// Discovered from a plain entry in `known_hosts` (or `UserKnownHostsFile`).
    KnownHosts,
}

/// A candidate SSH host discovered from local SSH configuration or `known_hosts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshSuggestion {
    /// Host alias or hostname suitable for `ssh <host>`.
    pub host: String,
    /// Where this host was discovered.
    pub source: SshSuggestionSource,
    /// Optional resolved `HostName` from `ssh_config`.
    pub hostname: Option<String>,
    /// Optional `User` from `ssh_config`.
    pub user: Option<String>,
    /// Human-readable summary for display in the UI.
    pub detail: String,
}

/// Aggregated result of SSH host discovery.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SshDiscoveryResult {
    /// Deduplicated candidate hosts not already present in the configured node list.
    pub suggestions: Vec<SshSuggestion>,
    /// Number of hashed (`|1|...`) `known_hosts` entries that could not be listed.
    pub hashed_count: usize,
}

/// A host entry extracted from `ssh_config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshConfigHost {
    /// Host alias from a `Host` directive.
    pub host: String,
    /// Optional `HostName` directive inside the `Host` block.
    pub hostname: Option<String>,
    /// Optional `User` directive inside the `Host` block.
    pub user: Option<String>,
}

/// Parsed data from `~/.ssh/config` and its `Include` tree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SshConfigParsed {
    /// Discovered non-wildcard `Host` entries in encounter order.
    pub hosts: Vec<SshConfigHost>,
    /// Simple (non-tokenized) `UserKnownHostsFile` paths collected from config.
    pub user_known_hosts_files: Vec<PathBuf>,
}

/// Parsed data from `known_hosts` files.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KnownHostsParsed {
    /// Plain hostnames/IPs extracted from `known_hosts`.
    pub hosts: Vec<String>,
    /// Count of hashed (`|1|...`) entries encountered and skipped.
    pub hashed_count: usize,
}

/// Returns the default `~/.ssh` directory if `HOME` is set.
#[must_use]
pub fn default_ssh_dir() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let trimmed = home.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed).join(".ssh"))
}

/// Discovers candidate SSH hosts from `ssh_dir/config` (following `Include`s) and
/// `known_hosts`, filtering out any hosts already in `configured_hosts`.
#[must_use]
pub fn discover_ssh_suggestions(ssh_dir: &Path, configured_hosts: &[String]) -> SshDiscoveryResult {
    let config_parsed = parse_ssh_config(ssh_dir);

    let mut kh_paths = Vec::with_capacity(1 + config_parsed.user_known_hosts_files.len());
    kh_paths.push(ssh_dir.join("known_hosts"));
    kh_paths.extend(config_parsed.user_known_hosts_files);

    let kh_parsed = parse_known_hosts_files(&kh_paths);

    let configured_set: HashSet<&str> = configured_hosts
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();

    let mut seen_hosts = HashSet::new();
    let mut suggestions = Vec::new();

    for entry in config_parsed.hosts {
        if configured_set.contains(entry.host.as_str()) || !seen_hosts.insert(entry.host.clone()) {
            continue;
        }
        let detail = format_ssh_config_detail(entry.user.as_deref(), entry.hostname.as_deref());
        suggestions.push(SshSuggestion {
            host: entry.host,
            source: SshSuggestionSource::SshConfig,
            hostname: entry.hostname,
            user: entry.user,
            detail,
        });
    }

    for host in kh_parsed.hosts {
        if configured_set.contains(host.as_str()) || !seen_hosts.insert(host.clone()) {
            continue;
        }
        suggestions.push(SshSuggestion {
            host,
            source: SshSuggestionSource::KnownHosts,
            hostname: None,
            user: None,
            detail: "known_hosts".to_owned(),
        });
    }

    SshDiscoveryResult {
        suggestions,
        hashed_count: kh_parsed.hashed_count,
    }
}

/// Parses `ssh_dir/config` and follows `Include` directives up to [`MAX_INCLUDE_DEPTH`].
#[must_use]
pub fn parse_ssh_config(ssh_dir: &Path) -> SshConfigParsed {
    let mut state = ConfigParseState::default();
    let root_config = ssh_dir.join("config");
    parse_ssh_config_file(ssh_dir, &root_config, 0, &mut state);
    state.into_parsed()
}

/// Parses one or more `known_hosts` files, deduplicating file paths and accumulating
/// plain hosts and hashed entry counts.
#[must_use]
pub fn parse_known_hosts_files(paths: &[PathBuf]) -> KnownHostsParsed {
    let mut seen_paths = HashSet::new();
    let mut out = KnownHostsParsed::default();

    for path in paths {
        let key = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        if !seen_paths.insert(key) {
            continue;
        }
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        let parsed = parse_known_hosts_str(&content);
        out.hosts.extend(parsed.hosts);
        out.hashed_count += parsed.hashed_count;
    }

    out
}

/// Parses the contents of a `known_hosts` file.
#[must_use]
pub fn parse_known_hosts_str(content: &str) -> KnownHostsParsed {
    let mut out = KnownHostsParsed::default();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let Some(host_field) = trimmed.split_whitespace().next() else {
            continue;
        };

        if host_field.starts_with('@') {
            continue;
        }

        if host_field.starts_with("|1|") || host_field.starts_with('|') {
            out.hashed_count += 1;
            continue;
        }

        for raw_token in host_field.split(',') {
            let token = raw_token.trim();
            if token.is_empty()
                || token.starts_with('!')
                || token.contains('*')
                || token.contains('?')
            {
                continue;
            }
            if let Some(host) = extract_known_hosts_token(token) {
                out.hosts.push(host.to_owned());
            }
        }
    }

    out
}

fn extract_known_hosts_token(token: &str) -> Option<&str> {
    if let Some(rest) = token.strip_prefix('[') {
        // Non-default ports cannot be represented by a bare host name; skip them
        // rather than suggest a host that would connect to the wrong port.
        let (host, port) = rest.split_once("]:")?;
        if host.is_empty() || port != "22" {
            return None;
        }
        return Some(host);
    }
    Some(token)
}

fn format_ssh_config_detail(user: Option<&str>, hostname: Option<&str>) -> String {
    match (user, hostname) {
        (Some(u), Some(h)) => format!("ssh config ({u}@{h})"),
        (None, Some(h)) => format!("ssh config ({h})"),
        (Some(u), None) => format!("ssh config ({u})"),
        (None, None) => "ssh config".to_owned(),
    }
}

#[derive(Default)]
struct ConfigParseState {
    hosts: Vec<SshConfigHost>,
    host_indices: HashMap<String, usize>,
    user_known_hosts_files: Vec<PathBuf>,
    seen_kh_files: HashSet<PathBuf>,
    active_stack: HashSet<PathBuf>,
    visited_files: HashSet<PathBuf>,
}

impl ConfigParseState {
    fn ensure_host(&mut self, host: &str) -> usize {
        if let Some(&idx) = self.host_indices.get(host) {
            return idx;
        }
        let idx = self.hosts.len();
        self.hosts.push(SshConfigHost {
            host: host.to_owned(),
            hostname: None,
            user: None,
        });
        self.host_indices.insert(host.to_owned(), idx);
        idx
    }

    fn add_known_hosts_file(&mut self, path: PathBuf) {
        if self.seen_kh_files.insert(path.clone()) {
            self.user_known_hosts_files.push(path);
        }
    }

    fn into_parsed(self) -> SshConfigParsed {
        SshConfigParsed {
            hosts: self.hosts,
            user_known_hosts_files: self.user_known_hosts_files,
        }
    }
}

fn parse_ssh_config_file(
    ssh_dir: &Path,
    file_path: &Path,
    depth: usize,
    state: &mut ConfigParseState,
) {
    let canon = fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    if state.active_stack.contains(&canon) || !state.visited_files.insert(canon.clone()) {
        return;
    }

    let Ok(content) = fs::read_to_string(file_path) else {
        return;
    };

    state.active_stack.insert(canon.clone());

    let mut in_match = false;
    let mut current_host_indices: Vec<usize> = Vec::new();

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let Some((keyword, rest)) = split_directive(trimmed) else {
            continue;
        };

        if keyword.eq_ignore_ascii_case("host") {
            in_match = false;
            current_host_indices.clear();
            for pattern in split_args(rest) {
                if is_concrete_host_pattern(&pattern) {
                    let idx = state.ensure_host(&pattern);
                    current_host_indices.push(idx);
                }
            }
        } else if keyword.eq_ignore_ascii_case("match") {
            in_match = true;
            current_host_indices.clear();
        } else if in_match {
            // Skip directives inside a Match block until the next Host directive.
        } else if keyword.eq_ignore_ascii_case("include") {
            if depth >= MAX_INCLUDE_DEPTH {
                continue;
            }
            for pattern in split_args(rest) {
                let resolved_pattern = resolve_ssh_path(ssh_dir, &pattern);
                for included_file in expand_include_glob(&resolved_pattern) {
                    parse_ssh_config_file(ssh_dir, &included_file, depth + 1, state);
                }
            }
        } else if keyword.eq_ignore_ascii_case("hostname") {
            if let Some(val) = split_args(rest).into_iter().next() {
                if !val.is_empty() && !val.contains('%') {
                    for &idx in &current_host_indices {
                        if state.hosts[idx].hostname.is_none() {
                            state.hosts[idx].hostname = Some(val.clone());
                        }
                    }
                }
            }
        } else if keyword.eq_ignore_ascii_case("user") {
            if let Some(val) = split_args(rest).into_iter().next() {
                if !val.is_empty() && !val.contains('%') {
                    for &idx in &current_host_indices {
                        if state.hosts[idx].user.is_none() {
                            state.hosts[idx].user = Some(val.clone());
                        }
                    }
                }
            }
        } else if keyword.eq_ignore_ascii_case("userknownhostsfile") {
            for arg in split_args(rest) {
                if arg.eq_ignore_ascii_case("none") || arg.contains('%') {
                    continue;
                }
                let resolved = resolve_ssh_path(ssh_dir, &arg);
                state.add_known_hosts_file(resolved);
            }
        }
    }

    state.active_stack.remove(&canon);
}

fn split_directive(line: &str) -> Option<(&str, &str)> {
    let mut split_at = None;
    for (idx, ch) in line.char_indices() {
        if ch.is_whitespace() || ch == '=' {
            split_at = Some(idx);
            break;
        }
    }
    let idx = split_at?;
    let keyword = &line[..idx];
    let mut rest = line[idx..].trim_start();
    if let Some(after_eq) = rest.strip_prefix('=') {
        rest = after_eq.trim_start();
    }
    if keyword.is_empty() {
        return None;
    }
    Some((keyword, rest))
}

fn split_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch.is_whitespace() && !in_quotes {
            if !current.is_empty() {
                args.push(std::mem::take(&mut current));
            }
        } else if ch == '\\' && in_quotes {
            if let Some(next_ch) = chars.next() {
                current.push(next_ch);
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

fn is_concrete_host_pattern(pattern: &str) -> bool {
    !pattern.is_empty()
        && !pattern.starts_with('!')
        && !pattern.contains('*')
        && !pattern.contains('?')
}

fn resolve_ssh_path(ssh_dir: &Path, raw: &str) -> PathBuf {
    if let Some(rel) = raw.strip_prefix("~/.ssh/") {
        return ssh_dir.join(rel);
    }
    if raw == "~/.ssh" {
        return ssh_dir.to_path_buf();
    }
    if let Some(rel) = raw.strip_prefix("~/") {
        if let Some(parent) = ssh_dir.parent() {
            return parent.join(rel);
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rel);
        }
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        ssh_dir.join(path)
    }
}

fn expand_include_glob(pattern: &Path) -> Vec<PathBuf> {
    let pattern_str = pattern.to_string_lossy();
    if !pattern_str.contains('*') && !pattern_str.contains('?') {
        if pattern.is_file() {
            return vec![pattern.to_path_buf()];
        }
        return Vec::new();
    }

    let mut candidates = Vec::new();
    let mut segments = Vec::new();

    for comp in pattern.components() {
        match comp {
            Component::Prefix(p) => {
                if candidates.is_empty() {
                    candidates.push(PathBuf::from(p.as_os_str()));
                }
            }
            Component::RootDir => {
                if candidates.is_empty() {
                    candidates.push(PathBuf::from(Component::RootDir.as_os_str()));
                } else {
                    for c in &mut candidates {
                        c.push(Component::RootDir.as_os_str());
                    }
                }
            }
            Component::CurDir => {
                if candidates.is_empty() {
                    candidates.push(PathBuf::from("."));
                }
            }
            Component::ParentDir => {
                segments.push("..".to_owned());
            }
            Component::Normal(s) => {
                if let Some(text) = s.to_str() {
                    segments.push(text.to_owned());
                } else {
                    return Vec::new();
                }
            }
        }
    }

    if candidates.is_empty() {
        candidates.push(PathBuf::from("."));
    }

    for seg in segments {
        let mut next_candidates = Vec::new();
        if !seg.contains('*') && !seg.contains('?') {
            for base in candidates {
                let next = base.join(&seg);
                if next.exists() {
                    next_candidates.push(next);
                }
            }
        } else {
            let match_hidden = seg.starts_with('.');
            for base in candidates {
                let Ok(entries) = fs::read_dir(&base) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let file_name = entry.file_name();
                    let Some(name_str) = file_name.to_str() else {
                        continue;
                    };
                    if !match_hidden && name_str.starts_with('.') {
                        continue;
                    }
                    if glob_match(&seg, name_str) {
                        next_candidates.push(entry.path());
                    }
                }
            }
        }
        candidates = next_candidates;
        if candidates.is_empty() {
            break;
        }
    }

    candidates.retain(|p| p.is_file());
    candidates.sort();
    candidates
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut pi = 0;
    let mut ti = 0;
    let mut star_pat_idx: Option<usize> = None;
    let mut star_txt_idx = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pat_idx = Some(pi);
            star_txt_idx = ti;
            pi += 1;
        } else if let Some(sp) = star_pat_idx {
            pi = sp + 1;
            star_txt_idx += 1;
            ti = star_txt_idx;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempSshDir(PathBuf);

    impl TempSshDir {
        fn new(label: &str) -> Self {
            static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);
            let seq = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "clustertop-ssh-test-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp ssh dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn write(&self, rel: &str, content: &str) {
            let target = self.0.join(rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).expect("create parent dir");
            }
            fs::write(target, content).expect("write test fixture");
        }
    }

    impl Drop for TempSshDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_host_entries_skipping_wildcards_negations_and_match_blocks() {
        let dir = TempSshDir::new("basic");
        dir.write(
            "config",
            r#"
# Global comment
Host node-a node-b
    HostName 10.0.0.10
    User ops

Host *.internal !bastion web-?
    User ignored

Match host node-c exec "true"
    HostName 10.99.99.99
    User match-user
    UserKnownHostsFile ~/.ssh/ignored_kh
    Include conf.d/ignored.conf

Host node-c
    HostName 10.0.0.30

Host *
    ServerAliveInterval 60
"#,
        );
        dir.write("conf.d/ignored.conf", "Host never-loaded\n");

        let parsed = parse_ssh_config(dir.path());
        let names: Vec<&str> = parsed.hosts.iter().map(|h| h.host.as_str()).collect();
        assert_eq!(names, vec!["node-a", "node-b", "node-c"]);
        assert_eq!(parsed.hosts[0].hostname.as_deref(), Some("10.0.0.10"));
        assert_eq!(parsed.hosts[0].user.as_deref(), Some("ops"));
        assert_eq!(parsed.hosts[2].hostname.as_deref(), Some("10.0.0.30"));
        assert_eq!(parsed.hosts[2].user, None);
        assert_eq!(parsed.user_known_hosts_files, Vec::<PathBuf>::new());
    }

    #[test]
    fn follows_include_chains_relative_globs_and_prevents_cycles() {
        let dir = TempSshDir::new("includes");
        dir.write(
            "config",
            r#"
Include conf.d/*.conf
Include "extra/hosts?.conf"
Host root-node
"#,
        );
        dir.write(
            "conf.d/01-alpha.conf",
            r"
Host alpha
    User alice
Include extra/nested.conf
",
        );
        dir.write("conf.d/02-beta.conf", "Host beta\n");
        dir.write("conf.d/README.txt", "Host should-not-match-glob\n");
        dir.write("extra/hosts1.conf", "Host gamma\n");
        dir.write("extra/hosts10.conf", "Host should-not-match-qmark\n");
        // Cycle back to config and 01-alpha.conf must not loop.
        dir.write(
            "extra/nested.conf",
            r"
Include ~/.ssh/config
Include conf.d/01-alpha.conf
Host delta
",
        );

        let parsed = parse_ssh_config(dir.path());
        let names: Vec<&str> = parsed.hosts.iter().map(|h| h.host.as_str()).collect();
        assert_eq!(names, vec!["alpha", "delta", "beta", "gamma", "root-node"]);
    }

    #[test]
    fn enforces_max_include_depth_16() {
        let dir = TempSshDir::new("depth");
        dir.write("config", "Include d1.conf\nHost d0\n");
        for i in 1..=20 {
            let next = i + 1;
            dir.write(
                &format!("d{i}.conf"),
                &format!("Include d{next}.conf\nHost d{i}\n"),
            );
        }

        let parsed = parse_ssh_config(dir.path());
        let names: Vec<&str> = parsed.hosts.iter().map(|h| h.host.as_str()).collect();
        // Depth 0 is config, depth 16 is d16.conf; d17.conf+ must not be included.
        assert!(names.contains(&"d0"));
        assert!(names.contains(&"d16"));
        assert!(!names.contains(&"d17"));
        assert!(!names.contains(&"d20"));
    }

    #[test]
    fn parses_known_hosts_plain_bracketed_comma_and_hashed() {
        let input = r"
# comment line

node-a ssh-ed25519 AAAA...
[node-b]:2222,10.0.0.22 ssh-ed25519 BBBB...
[node-p]:22 ssh-ed25519 PPPP...
@cert-authority *.example.com ssh-ed25519 CCCC...
@revoked node-revoked ssh-ed25519 DDDD...
|1|salt1=|hash1= ssh-ed25519 EEEE...
|1|salt2=|hash2= ssh-rsa FFFF...
!excluded-node,*.wildcard,node-c ssh-ed25519 GGGG...
";
        let parsed = parse_known_hosts_str(input);
        assert_eq!(
            parsed.hosts,
            vec!["node-a", "10.0.0.22", "node-p", "node-c"]
        );
        assert_eq!(parsed.hashed_count, 2);
    }

    #[test]
    fn discovers_suggestions_with_user_known_hosts_dedup_and_filtering() {
        let dir = TempSshDir::new("discover");
        dir.write(
            "config",
            r"
UserKnownHostsFile ~/.ssh/custom_known_hosts
UserKnownHostsFile ~/.ssh/%h_ignored_tokens
UserKnownHostsFile none

Host node-a
    HostName 10.0.0.10
    User ops

Host node-configured
    HostName 10.0.0.99
",
        );
        dir.write(
            "known_hosts",
            r"
node-a ssh-ed25519 AAAA
node-b,[node-d]:2222 ssh-ed25519 BBBB
|1|abc=|def= ssh-ed25519 CCCC
",
        );
        dir.write(
            "custom_known_hosts",
            r"
node-configured ssh-ed25519 DDDD
node-e ssh-ed25519 EEEE
|1|ghi=|jkl= ssh-ed25519 FFFF
",
        );

        let configured = vec!["node-configured".to_owned()];
        let result = discover_ssh_suggestions(dir.path(), &configured);

        assert_eq!(result.hashed_count, 2);
        let hosts: Vec<&str> = result.suggestions.iter().map(|s| s.host.as_str()).collect();
        // node-a appears once (from ssh_config, not duplicated from known_hosts).
        // node-configured is filtered out.
        assert_eq!(hosts, vec!["node-a", "node-b", "node-e"]);
        assert_eq!(result.suggestions[0].source, SshSuggestionSource::SshConfig);
        assert_eq!(result.suggestions[0].detail, "ssh config (ops@10.0.0.10)");
        assert_eq!(
            result.suggestions[1].source,
            SshSuggestionSource::KnownHosts
        );
        assert_eq!(result.suggestions[1].detail, "known_hosts");
    }

    #[test]
    fn missing_ssh_dir_returns_empty_result() {
        let missing = Path::new("/nonexistent/clustertop-ssh-dir-99999");
        let result = discover_ssh_suggestions(missing, &[]);
        assert_eq!(result.suggestions, Vec::new());
        assert_eq!(result.hashed_count, 0);
    }
}

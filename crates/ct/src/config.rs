//! Configuration schema, TOML loader, path resolution, and CLI precedence.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ct_proto::NodeId;
use ct_tui::{
    CgroupGroup, CgroupKindFilter, CgroupSort, CpuViewMode, NetViewMode, ProcSort, SidePaneMode,
    Theme, ThemeColor, ViewStateSnapshot,
};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer};

/// Supported configuration schema version.
pub const CONFIG_VERSION: u32 = 1;

/// Default global sampling interval in seconds (`2s`).
pub const DEFAULT_INTERVAL_SECS: f64 = 2.0;

pub use ct_tui::config_ui::{
    format_duration_secs, parse_duration_secs, MAX_INTERVAL_SECS, MIN_INTERVAL_SECS,
};

/// Default node color palette name.
pub const DEFAULT_PALETTE: &str = "okabe-ito";

/// Default UI theme name.
pub const DEFAULT_THEME_NAME: &str = "btop-default";

/// Probe tier preference for a configured node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NodeTier {
    /// Automatically select the highest available tier.
    #[default]
    Auto,
    /// Tier 0 POSIX `sh` + `/proc` probe.
    Tier0,
    /// Tier 1 `ct-agent` over SSH stdio.
    Tier1,
    /// Tier 2 `ct-agent` over persistent unix socket.
    Tier2,
}

impl NodeTier {
    /// Returns the canonical TOML string representation (`"auto"`, `"0"`, `"1"`, or `"2"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Tier0 => "0",
            Self::Tier1 => "1",
            Self::Tier2 => "2",
        }
    }
}

impl<'de> Deserialize<'de> for NodeTier {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TierVisitor;

        impl Visitor<'_> for TierVisitor {
            type Value = NodeTier;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("'auto', '0', '1', or '2'")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                match v.trim().to_ascii_lowercase().as_str() {
                    "auto" => Ok(NodeTier::Auto),
                    "0" => Ok(NodeTier::Tier0),
                    "1" => Ok(NodeTier::Tier1),
                    "2" => Ok(NodeTier::Tier2),
                    other => Err(E::custom(format!(
                        "invalid tier '{other}': expected 'auto', '0', '1', or '2'"
                    ))),
                }
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                match v {
                    0 => Ok(NodeTier::Tier0),
                    1 => Ok(NodeTier::Tier1),
                    2 => Ok(NodeTier::Tier2),
                    other => Err(E::custom(format!(
                        "invalid tier '{other}': expected 'auto', '0', '1', or '2'"
                    ))),
                }
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                match v {
                    0 => Ok(NodeTier::Tier0),
                    1 => Ok(NodeTier::Tier1),
                    2 => Ok(NodeTier::Tier2),
                    other => Err(E::custom(format!(
                        "invalid tier '{other}': expected 'auto', '0', '1', or '2'"
                    ))),
                }
            }
        }

        deserializer.deserialize_any(TierVisitor)
    }
}

/// Resolved configuration file source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigLocation {
    /// Explicitly requested via `--config <PATH>`.
    Explicit(PathBuf),
    /// Default XDG/home location (`config.toml` may or may not exist).
    Default(PathBuf),
    /// Neither `XDG_CONFIG_HOME` nor `HOME` is set.
    None,
}

/// Errors produced while resolving, reading, parsing, or validating `config.toml`.
#[derive(Debug)]
pub struct ConfigError {
    message: String,
}

impl ConfigError {
    /// Creates a new configuration error with `message`.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

/// A single configured `[[node]]` entry.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeConfig {
    /// Display name (defaults to `host` when omitted).
    pub name: String,
    /// SSH destination or `localhost`.
    pub host: String,
    /// Whether this node should be started.
    pub enabled: bool,
    /// Optional per-node sampling interval override in seconds.
    pub interval_secs: Option<f64>,
    /// Preferred probe tier (`auto`, `0`, `1`, `2`).
    pub tier: NodeTier,
    /// Optional `#rrggbb` node color override.
    pub color: Option<ThemeColor>,
}

/// Effective target node after applying CLI overrides and config filtering.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveNode {
    /// Display identifier used for tabs, events, and JSON output.
    pub id: NodeId,
    /// SSH destination or `localhost` used by the transport.
    pub host: String,
    /// Effective sampling interval in seconds.
    pub interval_secs: f64,
    /// Preferred probe tier.
    pub tier: NodeTier,
    /// Optional `#rrggbb` node color override.
    pub color: Option<ThemeColor>,
}

/// Validated `clustertop` configuration (schema v1).
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Schema version (must be `1`).
    pub version: u32,
    /// Global sampling interval in seconds (`>= 1.0`).
    pub interval_secs: f64,
    /// Optional theme name (built-in or custom).
    pub theme: Option<String>,
    /// Node color palette name (defaults to `"okabe-ito"`).
    pub palette: String,
    /// Configured `[[node]]` entries in config order.
    pub nodes: Vec<NodeConfig>,
    /// Custom themes loaded from `[themes.<name>]`.
    pub themes: Vec<Theme>,
    /// Persisted UI view/layout preferences under `[view]`.
    pub view: ViewStateSnapshot,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            interval_secs: DEFAULT_INTERVAL_SECS,
            theme: None,
            palette: DEFAULT_PALETTE.to_owned(),
            nodes: Vec::new(),
            themes: Vec::new(),
            view: ViewStateSnapshot::default(),
        }
    }
}

impl Config {
    /// Parses and validates a TOML configuration string.
    ///
    /// # Errors
    ///
    /// Returns a [`ConfigError`] if the TOML syntax, schema version, durations,
    /// node hosts, or theme colors are invalid.
    pub fn from_toml_str(input: &str) -> Result<Self, ConfigError> {
        let raw: RawConfig = toml::from_str(input)
            .map_err(|err| ConfigError::new(format!("invalid TOML config: {err}")))?;

        if raw.version != CONFIG_VERSION {
            return Err(ConfigError::new(format!(
                "unsupported config version {}: expected {CONFIG_VERSION}",
                raw.version
            )));
        }

        let palette = raw
            .palette
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_PALETTE)
            .to_owned();

        let theme = raw
            .theme
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let mut nodes = Vec::with_capacity(raw.node.len());
        for (idx, raw_node) in raw.node.into_iter().enumerate() {
            let host = raw_node.host.trim().to_owned();
            if host.is_empty() {
                return Err(ConfigError::new(format!(
                    "node[{idx}]: 'host' must not be empty"
                )));
            }
            let name = raw_node
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(|| host.clone(), str::to_owned);

            nodes.push(NodeConfig {
                name,
                host,
                enabled: raw_node.enabled,
                interval_secs: raw_node.interval.map(|d| d.0),
                tier: raw_node.tier,
                color: raw_node.color,
            });
        }

        let mut themes = Vec::with_capacity(raw.themes.len());
        let mut seen_names: HashSet<String> = HashSet::new();

        for (key, def) in raw.themes {
            let resolved_name = def
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| key.trim())
                .to_owned();
            if resolved_name.is_empty() {
                return Err(ConfigError::new(
                    "custom theme under [themes] must have a non-empty name",
                ));
            }
            let lower = resolved_name.to_ascii_lowercase();
            if !seen_names.insert(lower) {
                return Err(ConfigError::new(format!(
                    "duplicate custom theme '{resolved_name}'"
                )));
            }
            themes.push(def.into_theme(resolved_name));
        }

        let view = raw.view.into_view_snapshot()?;

        Ok(Self {
            version: raw.version,
            interval_secs: raw.interval.0,
            theme,
            palette,
            nodes,
            themes,
            view,
        })
    }

    /// Resolves the active [`Theme`] using `cli_theme` > `config.theme` > `"btop-default"`.
    ///
    /// Custom themes take precedence over built-in themes when names match.
    ///
    /// # Errors
    ///
    /// Returns a [`ConfigError`] if the requested theme name is unknown.
    pub fn resolve_theme(&self, cli_theme: Option<&str>) -> Result<Theme, ConfigError> {
        let requested = cli_theme
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self.theme.as_deref())
            .unwrap_or(DEFAULT_THEME_NAME);

        if let Some(custom) = self
            .themes
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(requested))
        {
            return Ok(custom.clone());
        }

        if let Some(builtin) = Theme::builtin(requested) {
            return Ok(builtin);
        }

        let mut available: Vec<&str> = Theme::builtin_names().to_vec();
        for custom in &self.themes {
            if !available
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&custom.name))
            {
                available.push(&custom.name);
            }
        }
        Err(ConfigError::new(format!(
            "unknown theme '{requested}' (available: {})",
            available.join(", ")
        )))
    }

    /// Resolves the effective node list and intervals using CLI precedence:
    /// - `cli_interval` overrides both global config `interval` and per-node `[[node]].interval`
    /// - non-empty `cli_nodes` replaces `[[node]]` for this run
    /// - disabled `[[node]]` entries are skipped
    /// - if no enabled nodes remain, falls back to `localhost`
    #[must_use]
    pub fn resolve_nodes(
        &self,
        cli_nodes: &[String],
        cli_interval: Option<f64>,
    ) -> Vec<EffectiveNode> {
        let global_interval = cli_interval.unwrap_or(self.interval_secs);

        let cli_cleaned: Vec<String> = cli_nodes
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();

        let mut out = Vec::new();
        let mut seen = HashSet::new();

        if !cli_cleaned.is_empty() {
            for host in cli_cleaned {
                let id = NodeId::from(host.clone());
                if seen.insert(id.clone()) {
                    out.push(EffectiveNode {
                        id,
                        host,
                        interval_secs: global_interval,
                        tier: NodeTier::Auto,
                        color: None,
                    });
                }
            }
            return out;
        }

        for node in &self.nodes {
            if !node.enabled {
                continue;
            }
            let id = NodeId::from(node.name.clone());
            if seen.insert(id.clone()) {
                out.push(EffectiveNode {
                    id,
                    host: node.host.clone(),
                    interval_secs: cli_interval
                        .or(node.interval_secs)
                        .unwrap_or(self.interval_secs),
                    tier: node.tier,
                    color: node.color,
                });
            }
        }

        if out.is_empty() {
            out.push(EffectiveNode {
                id: NodeId::from("localhost"),
                host: "localhost".to_owned(),
                interval_secs: global_interval,
                tier: NodeTier::Auto,
                color: None,
            });
        }

        out
    }

    /// Atomically saves this configuration to `path` using `toml_edit`.
    ///
    /// When `path` already exists, its TOML document is loaded first so unknown
    /// keys and comments are preserved. Writes go to a temporary file in the same
    /// parent directory, are flushed with `sync_all()`, and are atomically renamed
    /// into place.
    ///
    /// # Errors
    ///
    /// Returns a [`ConfigError`] if reading or parsing an existing file fails, if
    /// parent directories or the temporary file cannot be created, or if writing,
    /// syncing, or renaming fails.
    pub fn save_to_path(&self, path: &Path) -> Result<(), ConfigError> {
        let mut doc = match fs::read_to_string(path) {
            Ok(existing) => existing.parse::<toml_edit::DocumentMut>().map_err(|err| {
                ConfigError::new(format!(
                    "failed to parse existing config file '{}': {err}",
                    path.display()
                ))
            })?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut fresh = toml_edit::DocumentMut::new();
                fresh["version"] = toml_edit::value(i64::from(CONFIG_VERSION));
                fresh
            }
            Err(err) => {
                return Err(ConfigError::new(format!(
                    "failed to read existing config file '{}': {err}",
                    path.display()
                )));
            }
        };

        self.apply_to_document(&mut doc);
        write_atomic(path, doc.to_string().as_bytes())
    }

    /// Atomically writes this configuration as a fresh TOML document at `path`,
    /// discarding any previously saved file contents, comments, or unknown keys.
    ///
    /// # Errors
    ///
    /// Returns a [`ConfigError`] if parent directories or the temporary file
    /// cannot be created, or if writing, syncing, or renaming fails.
    pub fn save_fresh_to_path(&self, path: &Path) -> Result<(), ConfigError> {
        let mut doc = toml_edit::DocumentMut::new();
        doc["version"] = toml_edit::value(i64::from(CONFIG_VERSION));
        self.apply_to_document(&mut doc);
        write_atomic(path, doc.to_string().as_bytes())
    }

    fn apply_to_document(&self, doc: &mut toml_edit::DocumentMut) {
        doc["version"] = toml_edit::value(i64::from(self.version));
        doc["interval"] = toml_edit::value(format_duration_secs(self.interval_secs));

        match self
            .theme
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(theme_name) => doc["theme"] = toml_edit::value(theme_name),
            None => {
                doc.remove("theme");
            }
        }

        doc["palette"] = toml_edit::value(self.palette.as_str());

        let mut existing_nodes: Vec<Option<toml_edit::Table>> = doc
            .get("node")
            .and_then(toml_edit::Item::as_array_of_tables)
            .map(|aot| aot.iter().cloned().map(Some).collect())
            .unwrap_or_default();

        if self.nodes.is_empty() {
            doc.remove("node");
        } else {
            let mut aot = toml_edit::ArrayOfTables::new();
            for node in &self.nodes {
                let mut table =
                    take_matching_node_table(&mut existing_nodes, &node.host).unwrap_or_default();
                table["name"] = toml_edit::value(node.name.as_str());
                table["host"] = toml_edit::value(node.host.as_str());
                table["enabled"] = toml_edit::value(node.enabled);
                if let Some(interval) = node.interval_secs {
                    table["interval"] = toml_edit::value(format_duration_secs(interval));
                } else {
                    table.remove("interval");
                }
                table["tier"] = toml_edit::value(node.tier.as_str());
                if let Some(color) = node.color {
                    table["color"] = toml_edit::value(color.to_string());
                } else {
                    table.remove("color");
                }
                aot.push(table);
            }
            doc["node"] = toml_edit::Item::ArrayOfTables(aot);
        }

        if self.themes.is_empty() {
            doc.remove("themes");
        } else {
            if !doc.get("themes").is_some_and(toml_edit::Item::is_table) {
                let mut tbl = toml_edit::Table::new();
                tbl.set_implicit(true);
                doc["themes"] = toml_edit::Item::Table(tbl);
            }
            if let Some(themes_tbl) = doc["themes"].as_table_mut() {
                themes_tbl.set_implicit(true);
                let active_names: HashSet<&str> =
                    self.themes.iter().map(|t| t.name.as_str()).collect();
                let stale_keys: Vec<String> = themes_tbl
                    .iter()
                    .map(|(k, _)| k.to_owned())
                    .filter(|k| !active_names.contains(k.as_str()))
                    .collect();
                for key in stale_keys {
                    themes_tbl.remove(&key);
                }

                for theme in &self.themes {
                    if !themes_tbl
                        .get(&theme.name)
                        .is_some_and(toml_edit::Item::is_table)
                    {
                        themes_tbl[&theme.name] = toml_edit::Item::Table(toml_edit::Table::new());
                    }
                    if let Some(tbl) = themes_tbl[&theme.name].as_table_mut() {
                        write_theme_table(tbl, theme);
                    }
                }
            }
        }

        if !doc.get("view").is_some_and(toml_edit::Item::is_table) {
            doc["view"] = toml_edit::Item::Table(toml_edit::Table::new());
        }
        if let Some(view_tbl) = doc["view"].as_table_mut() {
            write_view_table(view_tbl, &self.view);
        }
    }
}

/// Resolved config file target for `-c / --config <NAME_OR_PATH>` or default config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfigTarget {
    /// Target file path on disk, or `None` when neither `XDG_CONFIG_HOME` nor `HOME` is set.
    pub path: Option<PathBuf>,
    /// Whether a missing file is allowed (true for default `config.toml` and plain profile names).
    pub allow_missing: bool,
}

fn default_config_dir_from(xdg_config_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    if let Some(xdg) = xdg_config_home.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg).join("clustertop"));
    }
    if let Some(home_dir) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(home_dir).join(".config/clustertop"));
    }
    None
}

/// Returns `true` when `raw` is a plain profile name rather than a file path.
#[must_use]
pub fn is_plain_profile_name(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let ends_with_toml =
        bytes.len() >= 5 && bytes[bytes.len() - 5..].eq_ignore_ascii_case(b".toml");
    !raw.is_empty()
        && !raw.contains('/')
        && !raw.contains('\\')
        && raw != "."
        && raw != ".."
        && !ends_with_toml
}

/// Resolves `-c / --config <NAME_OR_PATH>` (or default) using explicit environment strings.
///
/// # Errors
///
/// Returns a [`ConfigError`] if `config_arg` is empty/whitespace or names a profile while
/// neither `XDG_CONFIG_HOME` nor `HOME` is set.
pub fn resolve_config_target_from(
    config_arg: Option<&str>,
    xdg_config_home: Option<&str>,
    home: Option<&str>,
) -> Result<ResolvedConfigTarget, ConfigError> {
    let Some(raw) = config_arg else {
        return Ok(ResolvedConfigTarget {
            path: default_config_dir_from(xdg_config_home, home).map(|d| d.join("config.toml")),
            allow_missing: true,
        });
    };

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::new("config profile or path must not be empty"));
    }

    if is_plain_profile_name(trimmed) {
        let dir = default_config_dir_from(xdg_config_home, home).ok_or_else(|| {
            ConfigError::new(format!(
                "cannot resolve config profile '{trimmed}': neither XDG_CONFIG_HOME nor HOME is set"
            ))
        })?;
        return Ok(ResolvedConfigTarget {
            path: Some(dir.join(format!("{trimmed}.toml"))),
            allow_missing: true,
        });
    }

    Ok(ResolvedConfigTarget {
        path: Some(PathBuf::from(raw)),
        allow_missing: false,
    })
}

/// Resolves `-c / --config <NAME_OR_PATH>` (or default) using process environment variables.
///
/// # Errors
///
/// Returns a [`ConfigError`] if `config_arg` is empty/whitespace or names a profile while
/// neither `XDG_CONFIG_HOME` nor `HOME` is set.
pub fn resolve_config_target(
    config_arg: Option<&str>,
) -> Result<ResolvedConfigTarget, ConfigError> {
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    resolve_config_target_from(config_arg, xdg.as_deref(), home.as_deref())
}

/// Loads configuration from a [`ResolvedConfigTarget`].
///
/// # Errors
///
/// Returns a [`ConfigError`] if a required file does not exist, reading fails, or TOML is invalid.
pub fn load_config_target(target: &ResolvedConfigTarget) -> Result<Config, ConfigError> {
    let Some(path) = target.path.as_deref() else {
        return Ok(Config::default());
    };
    let contents = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if target.allow_missing && err.kind() == io::ErrorKind::NotFound => {
            return Ok(Config::default());
        }
        Err(err) => {
            return Err(ConfigError::new(format!(
                "failed to read config file '{}': {err}",
                path.display()
            )));
        }
    };
    Config::from_toml_str(&contents).map_err(|err| {
        ConfigError::new(format!(
            "failed to parse config file '{}': {err}",
            path.display()
        ))
    })
}

/// Resolves the configuration file path from an optional `--config` flag or environment variables.
#[must_use]
pub fn resolve_config_path_from(
    explicit: Option<&Path>,
    xdg_config_home: Option<&str>,
    home: Option<&str>,
) -> ConfigLocation {
    if let Some(path) = explicit {
        return ConfigLocation::Explicit(path.to_path_buf());
    }
    if let Some(xdg) = xdg_config_home.map(str::trim).filter(|s| !s.is_empty()) {
        return ConfigLocation::Default(PathBuf::from(xdg).join("clustertop/config.toml"));
    }
    if let Some(home_dir) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return ConfigLocation::Default(
            PathBuf::from(home_dir).join(".config/clustertop/config.toml"),
        );
    }
    ConfigLocation::None
}

/// Returns the default configuration file path (`$XDG_CONFIG_HOME/clustertop/config.toml`
/// or `~/.config/clustertop/config.toml`), or `None` if neither `XDG_CONFIG_HOME` nor
/// `HOME` is set.
#[must_use]
pub fn default_config_path() -> Option<PathBuf> {
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    match resolve_config_path_from(None, xdg.as_deref(), home.as_deref()) {
        ConfigLocation::Explicit(path) | ConfigLocation::Default(path) => Some(path),
        ConfigLocation::None => None,
    }
}

/// Resolves a writable configuration file path from `--config <PATH>` or the default
/// XDG/home location.
///
/// # Errors
///
/// Returns a [`ConfigError`] if `explicit` is `None` and neither `XDG_CONFIG_HOME`
/// nor `HOME` is set.
pub fn resolve_writable_config_path(explicit: Option<&Path>) -> Result<PathBuf, ConfigError> {
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    match resolve_config_path_from(explicit, xdg.as_deref(), home.as_deref()) {
        ConfigLocation::Explicit(path) | ConfigLocation::Default(path) => Ok(path),
        ConfigLocation::None => Err(ConfigError::new(
            "cannot determine config path: neither XDG_CONFIG_HOME nor HOME is set",
        )),
    }
}

fn take_matching_node_table(
    existing: &mut [Option<toml_edit::Table>],
    host: &str,
) -> Option<toml_edit::Table> {
    for slot in existing {
        let matches = slot
            .as_ref()
            .and_then(|tbl| tbl.get("host"))
            .and_then(toml_edit::Item::as_str)
            .is_some_and(|existing_host| existing_host.trim() == host);
        if matches {
            return slot.take();
        }
    }
    None
}

fn write_theme_table(tbl: &mut toml_edit::Table, theme: &Theme) {
    tbl["bg"] = toml_edit::value(theme.bg.to_string());
    tbl["fg"] = toml_edit::value(theme.fg.to_string());
    tbl["border"] = toml_edit::value(theme.border.to_string());
    tbl["title"] = toml_edit::value(theme.title.to_string());
    tbl["title_accent"] = toml_edit::value(theme.title_accent.to_string());
    tbl["muted"] = toml_edit::value(theme.muted.to_string());
    tbl["status_up"] = toml_edit::value(theme.status_up.to_string());
    tbl["status_stale"] = toml_edit::value(theme.status_stale.to_string());
    tbl["status_down"] = toml_edit::value(theme.status_down.to_string());
    tbl["cpu_line"] = toml_edit::value(theme.cpu_line.to_string());
    // Mode colors a theme file does not define are derived on load; only write them back when the
    // file already had them or the value was changed, so a load/save round trip stays lossless.
    let derived = theme.derived_cpu_mode_colors();
    let modes = [
        ("cpu_user", theme.cpu_user),
        ("cpu_nice", theme.cpu_nice),
        ("cpu_system", theme.cpu_system),
        ("cpu_iowait", theme.cpu_iowait),
        ("cpu_irq", theme.cpu_irq),
        ("cpu_steal", theme.cpu_steal),
    ];
    for ((key, color), fallback) in modes.into_iter().zip(derived) {
        if tbl.contains_key(key) || color != fallback {
            tbl[key] = toml_edit::value(color.to_string());
        }
    }
    tbl["mem_bar"] = toml_edit::value(theme.mem_bar.to_string());
    tbl["swap_bar"] = toml_edit::value(theme.swap_bar.to_string());
    tbl["grad_low"] = toml_edit::value(theme.grad_low.to_string());
    tbl["grad_mid"] = toml_edit::value(theme.grad_mid.to_string());
    tbl["grad_high"] = toml_edit::value(theme.grad_high.to_string());
}

const fn cpu_mode_str(mode: CpuViewMode) -> &'static str {
    match mode {
        CpuViewMode::StackedCores => "stacked",
        CpuViewMode::NormalizedPerNode => "normalized",
    }
}

const fn net_mode_str(mode: NetViewMode) -> &'static str {
    match mode {
        NetViewMode::Sum => "sum",
        NetViewMode::PerNode => "per-node",
    }
}

const fn side_pane_str(mode: SidePaneMode) -> &'static str {
    match mode {
        SidePaneMode::Off => "off",
        SidePaneMode::Processes => "processes",
        SidePaneMode::Containers => "containers",
    }
}

fn write_view_table(tbl: &mut toml_edit::Table, view: &ViewStateSnapshot) {
    tbl["cpu_mode"] = toml_edit::value(cpu_mode_str(view.cpu_mode));
    tbl["net_mode"] = toml_edit::value(net_mode_str(view.net_mode));
    tbl["side_pane"] = toml_edit::value(side_pane_str(view.side_pane));
    tbl["show_processes"] = toml_edit::value(view.show_processes);
    if let Some(limit) = view.proc_per_node_limit {
        tbl["proc_per_node_limit"] = toml_edit::value(i64::try_from(limit).unwrap_or(i64::MAX));
    } else {
        tbl.remove("proc_per_node_limit");
    }
    tbl["proc_basename"] = toml_edit::value(view.proc_basename);
    tbl["proc_sort"] = toml_edit::value(view.proc_sort.label());
    tbl["proc_sort_desc"] = toml_edit::value(view.proc_sort_desc);
    tbl["proc_tree"] = toml_edit::value(view.proc_tree);
    tbl["proc_show_kthreads"] = toml_edit::value(view.proc_show_kthreads);
    tbl["cgroup_group"] = toml_edit::value(view.cgroup_group.label());
    tbl["cgroup_kind_filter"] = toml_edit::value(view.cgroup_kind_filter.label());
    tbl["cgroup_sort"] = toml_edit::value(view.cgroup_sort.label());
    tbl["cgroup_sort_desc"] = toml_edit::value(view.cgroup_sort_desc);
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    fs::create_dir_all(parent).map_err(|err| {
        ConfigError::new(format!(
            "failed to create config directory '{}': {err}",
            parent.display()
        ))
    })?;

    let pid = std::process::id();
    let mut tmp_path = None;
    let mut file = None;
    for _ in 0..32 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".config.toml.tmp.{pid}.{seq}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => {
                tmp_path = Some(candidate);
                file = Some(f);
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(ConfigError::new(format!(
                    "failed to create temporary config file '{}': {err}",
                    candidate.display()
                )));
            }
        }
    }

    let tmp_path = tmp_path.ok_or_else(|| {
        ConfigError::new(format!(
            "failed to allocate unique temporary config file in '{}'",
            parent.display()
        ))
    })?;
    let mut file = file.expect("temporary file handle present when tmp_path is Some");

    let write_result = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    drop(file);

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(ConfigError::new(format!(
            "failed to write temporary config file '{}': {err}",
            tmp_path.display()
        )));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(ConfigError::new(format!(
            "failed to replace config file '{}': {err}",
            path.display()
        )));
    }

    Ok(())
}

/// Loads configuration from `--config <PATH>` or the default XDG/home location.
///
/// A missing default config file returns `Ok(Config::default())`.
/// A missing explicit `--config <PATH>` returns a [`ConfigError`].
///
/// # Errors
///
/// Returns a [`ConfigError`] if an explicit config path does not exist, if reading fails,
/// or if the TOML content is invalid.
pub fn load_config(explicit: Option<&Path>) -> Result<Config, ConfigError> {
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    let location = resolve_config_path_from(explicit, xdg.as_deref(), home.as_deref());

    let (path, allow_missing) = match location {
        ConfigLocation::Explicit(path) => (path, false),
        ConfigLocation::Default(path) => (path, true),
        ConfigLocation::None => return Ok(Config::default()),
    };

    let contents = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if allow_missing && err.kind() == io::ErrorKind::NotFound => {
            return Ok(Config::default());
        }
        Err(err) => {
            return Err(ConfigError::new(format!(
                "failed to read config file '{}': {err}",
                path.display()
            )));
        }
    };

    Config::from_toml_str(&contents).map_err(|err| {
        ConfigError::new(format!(
            "failed to parse config file '{}': {err}",
            path.display()
        ))
    })
}

#[derive(Debug, Clone, Copy)]
struct DurationSecs(f64);

impl Default for DurationSecs {
    fn default() -> Self {
        Self(DEFAULT_INTERVAL_SECS)
    }
}

impl<'de> Deserialize<'de> for DurationSecs {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DurationVisitor;

        impl Visitor<'_> for DurationVisitor {
            type Value = DurationSecs;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a duration string like '2s', '1500ms', '2m' or seconds integer")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                parse_duration_secs(v)
                    .map(DurationSecs)
                    .map_err(de::Error::custom)
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                parse_duration_secs(&v.to_string())
                    .map(DurationSecs)
                    .map_err(de::Error::custom)
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                parse_duration_secs(&v.to_string())
                    .map(DurationSecs)
                    .map_err(de::Error::custom)
            }

            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                if !v.is_finite() {
                    return Err(E::custom("duration must be finite"));
                }
                parse_duration_secs(&v.to_string())
                    .map(DurationSecs)
                    .map_err(de::Error::custom)
            }
        }

        deserializer.deserialize_any(DurationVisitor)
    }
}

const fn default_version() -> u32 {
    CONFIG_VERSION
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct RawConfig {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    interval: DurationSecs,
    #[serde(default)]
    theme: Option<String>,
    #[serde(default)]
    palette: Option<String>,
    #[serde(default)]
    node: Vec<RawNode>,
    #[serde(default)]
    themes: BTreeMap<String, RawThemeDef>,
    #[serde(default)]
    view: RawViewConfig,
}

#[derive(Debug, Default, Deserialize)]
struct RawViewConfig {
    #[serde(default)]
    cpu_mode: Option<String>,
    #[serde(default)]
    net_mode: Option<String>,
    #[serde(default)]
    side_pane: Option<String>,
    #[serde(default)]
    show_processes: Option<bool>,
    #[serde(default)]
    proc_per_node_limit: Option<usize>,
    #[serde(default)]
    proc_basename: Option<bool>,
    #[serde(default)]
    proc_sort: Option<String>,
    #[serde(default)]
    proc_sort_desc: Option<bool>,
    #[serde(default)]
    proc_tree: Option<bool>,
    #[serde(default)]
    proc_show_kthreads: Option<bool>,
    #[serde(default)]
    cgroup_group: Option<String>,
    #[serde(default)]
    cgroup_kind_filter: Option<String>,
    #[serde(default)]
    cgroup_sort: Option<String>,
    #[serde(default)]
    cgroup_sort_desc: Option<bool>,
}

impl RawViewConfig {
    fn into_view_snapshot(self) -> Result<ViewStateSnapshot, ConfigError> {
        let defaults = ViewStateSnapshot::default();
        if self.proc_per_node_limit == Some(0) {
            return Err(ConfigError::new("view.proc_per_node_limit must be >= 1"));
        }
        Ok(ViewStateSnapshot {
            cpu_mode: match self.cpu_mode.as_deref() {
                Some(raw) => parse_cpu_mode(raw)?,
                None => defaults.cpu_mode,
            },
            net_mode: match self.net_mode.as_deref() {
                Some(raw) => parse_net_mode(raw)?,
                None => defaults.net_mode,
            },
            side_pane: match self.side_pane.as_deref() {
                Some(raw) => parse_side_pane(raw)?,
                None => defaults.side_pane,
            },
            show_processes: self.show_processes.unwrap_or(defaults.show_processes),
            proc_per_node_limit: self.proc_per_node_limit.or(defaults.proc_per_node_limit),
            proc_basename: self.proc_basename.unwrap_or(defaults.proc_basename),
            proc_sort: match self.proc_sort.as_deref() {
                Some(raw) => parse_proc_sort(raw)?,
                None => defaults.proc_sort,
            },
            proc_sort_desc: self.proc_sort_desc.unwrap_or(defaults.proc_sort_desc),
            proc_tree: self.proc_tree.unwrap_or(defaults.proc_tree),
            proc_show_kthreads: self
                .proc_show_kthreads
                .unwrap_or(defaults.proc_show_kthreads),
            cgroup_group: match self.cgroup_group.as_deref() {
                Some(raw) => parse_cgroup_group(raw)?,
                None => defaults.cgroup_group,
            },
            cgroup_kind_filter: match self.cgroup_kind_filter.as_deref() {
                Some(raw) => parse_cgroup_kind_filter(raw)?,
                None => defaults.cgroup_kind_filter,
            },
            cgroup_sort: match self.cgroup_sort.as_deref() {
                Some(raw) => parse_cgroup_sort(raw)?,
                None => defaults.cgroup_sort,
            },
            cgroup_sort_desc: self.cgroup_sort_desc.unwrap_or(defaults.cgroup_sort_desc),
        })
    }
}

fn parse_cpu_mode(raw: &str) -> Result<CpuViewMode, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "stacked" | "stacked_cores" => Ok(CpuViewMode::StackedCores),
        "normalized" | "normalized_per_node" => Ok(CpuViewMode::NormalizedPerNode),
        other => Err(ConfigError::new(format!(
            "invalid view.cpu_mode '{other}': expected 'stacked' or 'normalized'"
        ))),
    }
}

fn parse_net_mode(raw: &str) -> Result<NetViewMode, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "sum" | "summed" => Ok(NetViewMode::Sum),
        "per-node" | "per_node" => Ok(NetViewMode::PerNode),
        other => Err(ConfigError::new(format!(
            "invalid view.net_mode '{other}': expected 'sum' or 'per-node'"
        ))),
    }
}

fn parse_side_pane(raw: &str) -> Result<SidePaneMode, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" => Ok(SidePaneMode::Off),
        "processes" | "procs" => Ok(SidePaneMode::Processes),
        "containers" => Ok(SidePaneMode::Containers),
        other => Err(ConfigError::new(format!(
            "invalid view.side_pane '{other}': expected 'off', 'processes', or 'containers'"
        ))),
    }
}

fn parse_proc_sort(raw: &str) -> Result<ProcSort, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cpu" => Ok(ProcSort::Cpu),
        "mem" => Ok(ProcSort::Mem),
        "pid" => Ok(ProcSort::Pid),
        "node" => Ok(ProcSort::Node),
        "cmd" | "command" => Ok(ProcSort::Command),
        other => Err(ConfigError::new(format!(
            "invalid view.proc_sort '{other}': expected 'cpu', 'mem', 'pid', 'node', or 'cmd'"
        ))),
    }
}

fn parse_cgroup_group(raw: &str) -> Result<CgroupGroup, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" | "flat" => Ok(CgroupGroup::None),
        "container" | "kind" => Ok(CgroupGroup::Container),
        "unit" => Ok(CgroupGroup::Unit),
        "user" => Ok(CgroupGroup::User),
        "node" => Ok(CgroupGroup::Node),
        other => Err(ConfigError::new(format!(
            "invalid view.cgroup_group '{other}': expected 'none', 'container', 'unit', 'user', or 'node'"
        ))),
    }
}

fn parse_cgroup_kind_filter(raw: &str) -> Result<CgroupKindFilter, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "all" => Ok(CgroupKindFilter::All),
        "incus" | "lxc" | "incus_lxc" => Ok(CgroupKindFilter::IncusLxc),
        "docker" => Ok(CgroupKindFilter::Docker),
        "podman" => Ok(CgroupKindFilter::Podman),
        "nspawn" => Ok(CgroupKindFilter::Nspawn),
        "k8s" | "kubernetes" => Ok(CgroupKindFilter::Kubernetes),
        "unit" | "systemd" | "systemd_unit" => Ok(CgroupKindFilter::SystemdUnit),
        "user" | "systemd_user" => Ok(CgroupKindFilter::SystemdUser),
        other => Err(ConfigError::new(format!(
            "invalid view.cgroup_kind_filter '{other}': expected 'all', 'incus', 'docker', 'podman', 'nspawn', 'k8s', 'unit', or 'user'"
        ))),
    }
}

fn parse_cgroup_sort(raw: &str) -> Result<CgroupSort, ConfigError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cpu" => Ok(CgroupSort::Cpu),
        "mem" => Ok(CgroupSort::Mem),
        "io" => Ok(CgroupSort::Io),
        "net" => Ok(CgroupSort::Net),
        "pids" => Ok(CgroupSort::Pids),
        "name" => Ok(CgroupSort::Name),
        "kind" => Ok(CgroupSort::Kind),
        "node" => Ok(CgroupSort::Node),
        other => Err(ConfigError::new(format!(
            "invalid view.cgroup_sort '{other}': expected 'cpu', 'mem', 'io', 'net', 'pids', 'name', 'kind', or 'node'"
        ))),
    }
}

#[derive(Debug, Deserialize)]
struct RawNode {
    #[serde(default)]
    name: Option<String>,
    host: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    interval: Option<DurationSecs>,
    #[serde(default)]
    tier: NodeTier,
    #[serde(default)]
    color: Option<ThemeColor>,
}

#[derive(Debug, Deserialize)]
struct RawThemeDef {
    #[serde(default)]
    name: Option<String>,
    bg: ThemeColor,
    fg: ThemeColor,
    border: ThemeColor,
    title: ThemeColor,
    title_accent: ThemeColor,
    muted: ThemeColor,
    status_up: ThemeColor,
    status_stale: ThemeColor,
    status_down: ThemeColor,
    cpu_line: ThemeColor,
    // The CPU mode colors are optional so themes written before the mode chart keep loading.
    #[serde(default)]
    cpu_user: Option<ThemeColor>,
    #[serde(default)]
    cpu_nice: Option<ThemeColor>,
    #[serde(default)]
    cpu_system: Option<ThemeColor>,
    #[serde(default)]
    cpu_iowait: Option<ThemeColor>,
    #[serde(default)]
    cpu_irq: Option<ThemeColor>,
    #[serde(default)]
    cpu_steal: Option<ThemeColor>,
    mem_bar: ThemeColor,
    swap_bar: ThemeColor,
    grad_low: ThemeColor,
    grad_mid: ThemeColor,
    grad_high: ThemeColor,
}

impl RawThemeDef {
    fn into_theme(self, name: String) -> Theme {
        // Missing mode colors come from the theme's own slots, not from another theme.
        let mut theme = Theme {
            name,
            bg: self.bg,
            fg: self.fg,
            border: self.border,
            title: self.title,
            title_accent: self.title_accent,
            muted: self.muted,
            status_up: self.status_up,
            status_stale: self.status_stale,
            status_down: self.status_down,
            cpu_line: self.cpu_line,
            cpu_user: self.cpu_line,
            cpu_nice: self.cpu_line,
            cpu_system: self.cpu_line,
            cpu_iowait: self.cpu_line,
            cpu_irq: self.cpu_line,
            cpu_steal: self.cpu_line,
            mem_bar: self.mem_bar,
            swap_bar: self.swap_bar,
            grad_low: self.grad_low,
            grad_mid: self.grad_mid,
            grad_high: self.grad_high,
        };
        let [user, nice, system, iowait, irq, steal] = theme.derived_cpu_mode_colors();
        theme.cpu_user = self.cpu_user.unwrap_or(user);
        theme.cpu_nice = self.cpu_nice.unwrap_or(nice);
        theme.cpu_system = self.cpu_system.unwrap_or(system);
        theme.cpu_iowait = self.cpu_iowait.unwrap_or(iowait);
        theme.cpu_irq = self.cpu_irq.unwrap_or(irq);
        theme.cpu_steal = self.cpu_steal.unwrap_or(steal);
        theme
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_THEME_COLORS: &str = r##"
bg = "#101218"
fg = "#e6e6e6"
border = "#3b4252"
title = "#88c0d0"
title_accent = "#ebcb8b"
muted = "#6c7386"
status_up = "#50fa7b"
status_stale = "#f1fa8c"
status_down = "#ff5555"
cpu_line = "#56b6c2"
mem_bar = "#98c379"
swap_bar = "#c678dd"
grad_low = "#4ec970"
grad_mid = "#e5c07b"
grad_high = "#e06c75"
"##;

    #[test]
    fn parses_valid_v1_toml_with_nodes_and_custom_themes() {
        let toml = format!(
            r##"
version = 1
interval = "3s"
theme = "my-custom"
palette = "okabe-ito"

[[node]]
name = "alpha"
host = "node-a"
enabled = true
interval = "1500ms"
tier = "0"
color = "#E69F00"

[[node]]
host = "node-b"
enabled = false

[[node]]
host = "node-c"
interval = "1m"
tier = "auto"

[themes.my-custom]
{SAMPLE_THEME_COLORS}
"##
        );

        let cfg = Config::from_toml_str(&toml).expect("valid v1 config");
        assert_eq!(cfg.version, 1);
        assert!((cfg.interval_secs - 3.0).abs() < f64::EPSILON);
        assert_eq!(cfg.theme.as_deref(), Some("my-custom"));
        assert_eq!(cfg.palette, "okabe-ito");
        assert_eq!(cfg.nodes.len(), 3);

        assert_eq!(cfg.nodes[0].name, "alpha");
        assert_eq!(cfg.nodes[0].host, "node-a");
        assert!(cfg.nodes[0].enabled);
        assert_eq!(cfg.nodes[0].interval_secs, Some(1.5));
        assert_eq!(cfg.nodes[0].tier, NodeTier::Tier0);
        assert_eq!(cfg.nodes[0].color, Some(ThemeColor::new(0xE6, 0x9F, 0x00)));

        assert_eq!(cfg.nodes[1].name, "node-b");
        assert!(!cfg.nodes[1].enabled);

        assert_eq!(cfg.nodes[2].interval_secs, Some(60.0));
        assert_eq!(cfg.nodes[2].tier, NodeTier::Auto);

        assert_eq!(cfg.themes.len(), 1);
        assert_eq!(cfg.themes[0].name, "my-custom");
        assert_eq!(cfg.themes[0].bg, ThemeColor::new(0x10, 0x12, 0x18));

        let resolved = cfg.resolve_theme(None).expect("resolves custom theme");
        assert_eq!(resolved.name, "my-custom");
    }

    #[test]
    fn parses_plain_integer_and_omitted_defaults() {
        let cfg = Config::from_toml_str(
            r#"
interval = "5"
[[node]]
host = "node-a"
"#,
        )
        .expect("valid minimal config");

        assert_eq!(cfg.version, 1);
        assert!((cfg.interval_secs - 5.0).abs() < f64::EPSILON);
        assert_eq!(cfg.palette, "okabe-ito");
        assert_eq!(cfg.nodes[0].name, "node-a");
        assert!(cfg.nodes[0].enabled);
        assert_eq!(cfg.nodes[0].tier, NodeTier::Auto);
    }

    #[test]
    fn rejects_invalid_version_duration_host_and_color() {
        assert!(Config::from_toml_str("version = 2").is_err());
        assert!(Config::from_toml_str("version = 0").is_err());
        assert!(Config::from_toml_str(r#"interval = "500ms""#).is_err());
        assert!(Config::from_toml_str(r#"interval = "0s""#).is_err());
        assert!(Config::from_toml_str(r#"interval = "-2s""#).is_err());
        assert!(Config::from_toml_str(r#"interval = "abc""#).is_err());
        assert!(Config::from_toml_str(
            r#"
[[node]]
host = "   "
"#
        )
        .is_err());
        assert!(Config::from_toml_str(
            r#"
[[node]]
host = "node-a"
color = "red"
"#
        )
        .is_err());
    }

    #[test]
    fn path_resolution_prefers_explicit_then_xdg_then_home() {
        let explicit = Path::new("/tmp/custom.toml");
        assert_eq!(
            resolve_config_path_from(Some(explicit), Some("/xdg"), Some("/home/u")),
            ConfigLocation::Explicit(explicit.to_path_buf())
        );
        assert_eq!(
            resolve_config_path_from(None, Some("/xdg"), Some("/home/u")),
            ConfigLocation::Default(PathBuf::from("/xdg/clustertop/config.toml"))
        );
        assert_eq!(
            resolve_config_path_from(None, Some(""), Some("/home/u")),
            ConfigLocation::Default(PathBuf::from("/home/u/.config/clustertop/config.toml"))
        );
        assert_eq!(
            resolve_config_path_from(None, None, None),
            ConfigLocation::None
        );
    }

    #[test]
    fn missing_explicit_config_returns_error() {
        let missing = Path::new("/nonexistent/clustertop-missing-config-12345.toml");
        let err = load_config(Some(missing)).expect_err("missing explicit config must error");
        assert!(err.to_string().contains("failed to read config file"));
    }

    #[test]
    fn cli_precedence_overrides_config_nodes_interval_and_theme() {
        let cfg = Config::from_toml_str(
            r#"
version = 1
interval = "4s"
theme = "nord"

[[node]]
name = "alpha"
host = "node-a"
enabled = true
interval = "10s"

[[node]]
name = "beta"
host = "node-b"
enabled = false
"#,
        )
        .unwrap();

        // Without CLI overrides: only enabled nodes, respecting per-node interval.
        let effective = cfg.resolve_nodes(&[], None);
        assert_eq!(effective.len(), 1);
        assert_eq!(effective[0].id.as_str(), "alpha");
        assert_eq!(effective[0].host, "node-a");
        assert!((effective[0].interval_secs - 10.0).abs() < f64::EPSILON);

        // With CLI --interval only: overrides per-node [[node]].interval = "10s".
        let effective_interval_override = cfg.resolve_nodes(&[], Some(1.0));
        assert_eq!(effective_interval_override.len(), 1);
        assert_eq!(effective_interval_override[0].id.as_str(), "alpha");
        assert!((effective_interval_override[0].interval_secs - 1.0).abs() < f64::EPSILON);

        // With CLI -n and --interval: replaces [[node]] and overrides global interval.
        let cli_nodes = vec!["node-c".to_owned(), "node-d".to_owned()];
        let effective_cli = cfg.resolve_nodes(&cli_nodes, Some(7.0));
        assert_eq!(effective_cli.len(), 2);
        assert_eq!(effective_cli[0].id.as_str(), "node-c");
        assert!((effective_cli[0].interval_secs - 7.0).abs() < f64::EPSILON);
        assert_eq!(effective_cli[1].id.as_str(), "node-d");

        // Theme precedence: CLI > config > default.
        assert_eq!(cfg.resolve_theme(None).unwrap().name, "nord");
        assert_eq!(cfg.resolve_theme(Some("dracula")).unwrap().name, "dracula");
    }

    #[test]
    fn falls_back_to_localhost_when_all_nodes_disabled() {
        let cfg = Config::from_toml_str(
            r#"
[[node]]
host = "node-a"
enabled = false
"#,
        )
        .unwrap();
        let effective = cfg.resolve_nodes(&[], None);
        assert_eq!(effective.len(), 1);
        assert_eq!(effective[0].id.as_str(), "localhost");
        assert_eq!(effective[0].host, "localhost");
    }

    #[test]
    fn parses_tier_variants_and_rejects_invalid_tier() {
        let cfg = Config::from_toml_str(
            r#"
[[node]]
host = "node-a"
tier = "1"

[[node]]
host = "node-b"
tier = "2"

[[node]]
host = "node-c"
tier = 0
"#,
        )
        .expect("valid tiers");
        assert_eq!(cfg.nodes[0].tier, NodeTier::Tier1);
        assert_eq!(cfg.nodes[1].tier, NodeTier::Tier2);
        assert_eq!(cfg.nodes[2].tier, NodeTier::Tier0);

        assert!(Config::from_toml_str(
            r#"
[[node]]
host = "node-a"
tier = "3"
"#
        )
        .is_err());
        assert!(Config::from_toml_str(
            r#"
[[node]]
host = "node-a"
tier = "fast"
"#
        )
        .is_err());
    }

    #[test]
    fn rejects_duplicate_or_empty_custom_theme_and_allows_builtin_override() {
        let dup_toml = format!(
            "
[themes.MyTheme]
{SAMPLE_THEME_COLORS}

[themes.mytheme]
{SAMPLE_THEME_COLORS}
"
        );
        let err = Config::from_toml_str(&dup_toml).expect_err("case-insensitive duplicate");
        assert!(err.to_string().contains("duplicate custom theme"));

        let empty_key_toml = format!(
            r#"
[themes.""]
{SAMPLE_THEME_COLORS}
"#
        );
        let err = Config::from_toml_str(&empty_key_toml).expect_err("empty theme name");
        assert!(err.to_string().contains("non-empty name"));

        // Custom theme with a built-in name ("nord") overrides the built-in theme.
        let override_toml = format!(
            r#"
theme = "nord"
[themes.nord]
{SAMPLE_THEME_COLORS}
"#
        );
        let cfg = Config::from_toml_str(&override_toml).expect("valid override");
        let resolved = cfg.resolve_theme(None).expect("resolves custom nord");
        assert_eq!(resolved.name, "nord");
        assert_eq!(resolved.bg, ThemeColor::new(0x10, 0x12, 0x18));
    }

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new(label: &str) -> Self {
            static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);
            let seq = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "clustertop-config-test-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn save_round_trip_load_save_load_yields_identical_config() {
        let dir = TempTestDir::new("roundtrip");
        let path = dir.path().join("nested/clustertop/config.toml");

        let original_toml = format!(
            r##"
version = 1
interval = "3s"
theme = "my-custom"
palette = "okabe-ito"

[[node]]
name = "alpha"
host = "node-a"
enabled = true
interval = "1500ms"
tier = "0"
color = "#E69F00"

[[node]]
host = "node-b"
enabled = false
tier = "2"

[themes.my-custom]
{SAMPLE_THEME_COLORS}
"##
        );

        let loaded = Config::from_toml_str(&original_toml).expect("parse original");
        loaded.save_to_path(&path).expect("save to new nested path");
        assert!(path.exists());

        let reloaded = load_config(Some(&path)).expect("reload saved config");
        assert_eq!(loaded, reloaded);

        // Save again and verify idempotency.
        reloaded.save_to_path(&path).expect("re-save config");
        let reloaded_twice = load_config(Some(&path)).expect("reload twice");
        assert_eq!(loaded, reloaded_twice);
    }

    #[test]
    fn custom_theme_without_mode_keys_derives_them_from_its_own_slots() {
        let dir = TempTestDir::new("derived-modes");
        let path = dir.path().join("config.toml");
        let toml = format!(
            "version = 1\ntheme = \"my-custom\"\n\n[themes.my-custom]\n{SAMPLE_THEME_COLORS}\n"
        );
        let cfg = Config::from_toml_str(&toml).expect("parse");
        let t = &cfg.themes[0];
        assert_eq!(t.cpu_user, t.cpu_line);
        assert_eq!(t.cpu_nice, t.mem_bar);
        assert_eq!(t.cpu_system, t.status_down);
        assert_eq!(t.cpu_iowait, t.status_stale);
        assert_eq!(t.cpu_irq, t.title_accent);
        assert_eq!(t.cpu_steal, t.swap_bar);
        // Not the built-in default colors.
        assert_ne!(t.cpu_user, Theme::btop_default().cpu_user);

        // Saving does not write the derived values into the file.
        cfg.save_to_path(&path).expect("save");
        let written = fs::read_to_string(&path).expect("read back");
        assert!(!written.contains("cpu_user"), "{written}");
        assert!(!written.contains("cpu_steal"), "{written}");
        assert_eq!(load_config(Some(&path)).expect("reload"), cfg);

        // A mode color present in the file is kept.
        let explicit = toml.replace("cpu_line =", "cpu_irq = \"#010203\"\ncpu_line =");
        let cfg2 = Config::from_toml_str(&explicit).expect("parse explicit");
        assert_eq!(cfg2.themes[0].cpu_irq, ThemeColor::new(1, 2, 3));
        cfg2.save_to_path(&path).expect("save explicit");
        let written = fs::read_to_string(&path).expect("read back");
        assert!(written.contains("cpu_irq"), "{written}");
        assert!(!written.contains("cpu_user"), "{written}");
    }

    #[test]
    fn save_over_existing_preserves_comments_and_unknown_keys() {
        let dir = TempTestDir::new("preserve");
        let path = dir.path().join("config.toml");

        let initial = r#"# User header comment
version = 1
interval = "2s"
palette = "okabe-ito"
custom_top_level = "keep-me"

[[node]]
# Node comment
name = "alpha"
host = "node-a"
enabled = true
custom_node_note = "preserve-per-node"
"#;
        fs::write(&path, initial).expect("write initial config");

        let mut cfg = load_config(Some(&path)).expect("load initial");
        cfg.interval_secs = 5.0;
        cfg.nodes[0].enabled = false;
        cfg.nodes.push(NodeConfig {
            name: "beta".to_owned(),
            host: "node-b".to_owned(),
            enabled: true,
            interval_secs: Some(1.5),
            tier: NodeTier::Tier1,
            color: Some(ThemeColor::new(0x56, 0xB4, 0xE9)),
        });

        cfg.save_to_path(&path).expect("save updated config");

        let saved_text = fs::read_to_string(&path).expect("read saved text");
        assert!(saved_text.contains("# User header comment"));
        assert!(saved_text.contains("custom_top_level = \"keep-me\""));
        assert!(saved_text.contains("custom_node_note = \"preserve-per-node\""));
        assert!(saved_text.contains("interval = \"5s\""));
        assert!(saved_text.contains("interval = \"1500ms\""));

        let reloaded = load_config(Some(&path)).expect("reload updated config");
        assert_eq!(cfg, reloaded);
    }

    #[test]
    fn save_to_invalid_target_returns_config_error() {
        let dir = TempTestDir::new("invalid-target");
        // Target path points to an existing directory, so rename/read must fail with ConfigError.
        let subdir = dir.path().join("is_a_directory");
        fs::create_dir_all(&subdir).expect("create subdir");

        let cfg = Config::default();
        let err = cfg
            .save_to_path(&subdir)
            .expect_err("saving onto a directory must fail");
        assert_ne!(err.to_string(), "");

        // Parent path is a regular file, so create_dir_all must fail with ConfigError.
        let file_as_parent = dir.path().join("regular_file");
        fs::write(&file_as_parent, "not a dir").expect("write regular file");
        let nested_under_file = file_as_parent.join("config.toml");
        let err = cfg
            .save_to_path(&nested_under_file)
            .expect_err("saving under a regular file must fail");
        assert_ne!(err.to_string(), "");
    }

    #[test]
    fn view_section_round_trip_partial_comments_and_validation() {
        let dir = TempTestDir::new("view-roundtrip");
        let path = dir.path().join("config.toml");

        let partial = r#"
version = 1

[view]
# Keep this comment
cpu_mode = "NORMALIZED"
side_pane = "processes"
proc_per_node_limit = 3
unknown_view_opt = "keep-me"
"#;
        fs::write(&path, partial).expect("write partial view config");
        let mut cfg = load_config(Some(&path)).expect("load partial view config");
        assert_eq!(cfg.view.cpu_mode, CpuViewMode::NormalizedPerNode);
        assert_eq!(cfg.view.side_pane, SidePaneMode::Processes);
        assert_eq!(cfg.view.proc_per_node_limit, Some(3));
        assert!(cfg.view.proc_sort_desc);
        assert!(cfg.view.cgroup_sort_desc);
        assert!(!cfg.view.show_processes);

        cfg.view.show_processes = true;
        cfg.view.proc_basename = true;
        cfg.view.proc_sort = ProcSort::Command;
        cfg.view.proc_sort_desc = false;
        cfg.view.proc_tree = true;
        cfg.view.proc_show_kthreads = true;
        cfg.view.cgroup_group = CgroupGroup::User;
        cfg.view.cgroup_kind_filter = CgroupKindFilter::Docker;
        cfg.view.cgroup_sort = CgroupSort::Net;
        cfg.view.cgroup_sort_desc = false;
        cfg.view.proc_per_node_limit = None;
        cfg.save_to_path(&path).expect("save updated view config");

        let saved_text = fs::read_to_string(&path).expect("read saved config");
        assert!(saved_text.contains("# Keep this comment"), "{saved_text}");
        assert!(
            saved_text.contains("unknown_view_opt = \"keep-me\""),
            "{saved_text}"
        );
        assert!(!saved_text.contains("proc_per_node_limit"), "{saved_text}");

        let reloaded = load_config(Some(&path)).expect("reload view config");
        assert_eq!(reloaded.view, cfg.view);

        // Invalid enum values and zero limit return ConfigError.
        for bad in [
            "[view]\ncpu_mode = \"bogus\"\n",
            "[view]\nside_pane = \"invalid\"\n",
            "[view]\nproc_sort = \"weight\"\n",
            "[view]\ncgroup_group = \"team\"\n",
            "[view]\ncgroup_kind_filter = \"lxc2\"\n",
            "[view]\ncgroup_sort = \"latency\"\n",
            "[view]\nproc_per_node_limit = 0\n",
        ] {
            assert!(
                Config::from_toml_str(bad).is_err(),
                "expected error for:\n{bad}"
            );
        }
    }

    #[test]
    fn resolve_config_target_handles_profiles_paths_and_reset_fresh_save() {
        let dir = TempTestDir::new("profile-resolve");
        let xdg = dir.path().to_str().unwrap();

        let profile = resolve_config_target_from(Some("homelab"), Some(xdg), None)
            .expect("resolve plain profile");
        assert_eq!(
            profile.path,
            Some(dir.path().join("clustertop/homelab.toml"))
        );
        assert!(profile.allow_missing);
        // Missing plain profile loads default config cleanly.
        assert_eq!(
            load_config_target(&profile).expect("missing profile default"),
            Config::default()
        );

        // Path-like values require existing file.
        for path_like in [
            "lab.toml", ".toml", ".TOML", "./lab", "../lab", "sub/lab", r"sub\lab",
        ] {
            let resolved = resolve_config_target_from(Some(path_like), Some(xdg), None)
                .expect("resolve path-like arg");
            assert!(!resolved.allow_missing, "{path_like}");
        }
        assert!(resolve_config_target_from(Some("   "), Some(xdg), None).is_err());
        assert!(resolve_config_target_from(Some("homelab"), None, None).is_err());

        // save_fresh_to_path discards stale comments and unknown keys.
        let cfg_path = dir.path().join("reset.toml");
        fs::write(&cfg_path, "# stale comment\nunknown = 123\n").expect("write stale");
        let fresh = Config::default();
        fresh.save_fresh_to_path(&cfg_path).expect("save fresh");
        let after = fs::read_to_string(&cfg_path).expect("read fresh");
        assert!(!after.contains("stale comment"), "{after}");
        assert!(!after.contains("unknown"), "{after}");
    }

    #[test]
    fn view_section_defaults_when_missing_and_rejects_invalid_types() {
        let missing_view = Config::from_toml_str("version = 1\n").expect("missing [view] loads");
        assert_eq!(missing_view.view, ViewStateSnapshot::default());
        assert!(missing_view.view.proc_sort_desc);
        assert!(missing_view.view.cgroup_sort_desc);

        // Wrong field types and empty strings inside [view] must return ConfigError.
        for bad in [
            "[view]\nshow_processes = \"yes\"\n",
            "[view]\nproc_per_node_limit = -1\n",
            "[view]\ncpu_mode = \"\"\n",
            "[view]\nside_pane = \"   \"\n",
        ] {
            assert!(
                Config::from_toml_str(bad).is_err(),
                "expected ConfigError for:\n{bad}"
            );
        }
    }

    #[test]
    fn view_section_round_trips_all_enum_variants() {
        let dir = TempTestDir::new("view-all-variants");
        let path = dir.path().join("config.toml");

        let cpu_modes = [CpuViewMode::StackedCores, CpuViewMode::NormalizedPerNode];
        let side_panes = [
            SidePaneMode::Off,
            SidePaneMode::Processes,
            SidePaneMode::Containers,
        ];
        let proc_sorts = [
            ProcSort::Cpu,
            ProcSort::Mem,
            ProcSort::Pid,
            ProcSort::Node,
            ProcSort::Command,
        ];
        let cgroup_groups = [
            CgroupGroup::None,
            CgroupGroup::Container,
            CgroupGroup::Unit,
            CgroupGroup::User,
            CgroupGroup::Node,
        ];
        let cgroup_filters = [
            CgroupKindFilter::All,
            CgroupKindFilter::IncusLxc,
            CgroupKindFilter::Docker,
            CgroupKindFilter::Podman,
            CgroupKindFilter::Nspawn,
            CgroupKindFilter::Kubernetes,
            CgroupKindFilter::SystemdUnit,
            CgroupKindFilter::SystemdUser,
        ];
        let cgroup_sorts = [
            CgroupSort::Cpu,
            CgroupSort::Mem,
            CgroupSort::Io,
            CgroupSort::Net,
            CgroupSort::Pids,
            CgroupSort::Name,
            CgroupSort::Kind,
            CgroupSort::Node,
        ];

        for i in 0..8 {
            let cfg = Config {
                view: ViewStateSnapshot {
                    cpu_mode: cpu_modes[i % cpu_modes.len()],
                    net_mode: if i % 2 == 0 {
                        NetViewMode::Sum
                    } else {
                        NetViewMode::PerNode
                    },
                    side_pane: side_panes[i % side_panes.len()],
                    show_processes: i % 2 == 1,
                    proc_per_node_limit: (i % 3 != 0).then_some(i + 1),
                    proc_basename: i % 2 == 0,
                    proc_sort: proc_sorts[i % proc_sorts.len()],
                    proc_sort_desc: i % 2 == 0,
                    proc_tree: i % 3 == 1,
                    proc_show_kthreads: i % 3 == 2,
                    cgroup_group: cgroup_groups[i % cgroup_groups.len()],
                    cgroup_kind_filter: cgroup_filters[i % cgroup_filters.len()],
                    cgroup_sort: cgroup_sorts[i % cgroup_sorts.len()],
                    cgroup_sort_desc: i % 2 == 1,
                },
                ..Config::default()
            };
            cfg.save_to_path(&path).expect("save variant");
            let reloaded = load_config(Some(&path)).expect("reload variant");
            assert_eq!(reloaded.view, cfg.view, "mismatch at variant {i}");
        }
    }
}

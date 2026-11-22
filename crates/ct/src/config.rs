//! Configuration schema, TOML loader, path resolution, and CLI precedence.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use ct_proto::NodeId;
use ct_tui::{Theme, ThemeColor};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer};

/// Supported configuration schema version.
pub const CONFIG_VERSION: u32 = 1;

/// Default global sampling interval in seconds (`2s`).
pub const DEFAULT_INTERVAL_SECS: f64 = 2.0;

/// Minimum allowed config sampling interval in seconds (`1s`).
pub const MIN_INTERVAL_SECS: f64 = 1.0;

/// Maximum allowed sampling interval in seconds (`24h`).
pub const MAX_INTERVAL_SECS: f64 = 86_400.0;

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
    fn new(message: impl Into<String>) -> Self {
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

        Ok(Self {
            version: raw.version,
            interval_secs: raw.interval.0,
            theme,
            palette,
            nodes,
            themes,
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

/// Parses a config duration string (`"2s"`, `"1500ms"`, `"2m"`, or `"5"`) into seconds,
/// enforcing `1.0 <= secs <= 86_400.0`.
///
/// # Errors
///
/// Returns an error message if the duration syntax is invalid or out of bounds.
pub fn parse_duration_secs(raw: &str) -> Result<f64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("invalid duration '': expected e.g. '2s', '1500ms', '2m', or '2'".to_owned());
    }

    let (num_str, scale) = if let Some(prefix) = trimmed.strip_suffix("ms") {
        (prefix.trim(), 0.001)
    } else if let Some(prefix) = trimmed.strip_suffix('s') {
        (prefix.trim(), 1.0)
    } else if let Some(prefix) = trimmed.strip_suffix('m') {
        (prefix.trim(), 60.0)
    } else {
        (trimmed, 1.0)
    };

    let value: f64 = num_str.parse().map_err(|_| {
        format!("invalid duration '{raw}': expected a number with optional 'ms', 's', or 'm' unit")
    })?;

    if !value.is_finite() {
        return Err(format!("invalid duration '{raw}': must be finite"));
    }

    let secs = value * scale;
    if secs < MIN_INTERVAL_SECS {
        return Err(format!(
            "invalid duration '{raw}': must be >= {MIN_INTERVAL_SECS}s"
        ));
    }
    if secs > MAX_INTERVAL_SECS {
        return Err(format!(
            "invalid duration '{raw}': must be <= {MAX_INTERVAL_SECS}s"
        ));
    }

    Ok(secs)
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
    mem_bar: ThemeColor,
    swap_bar: ThemeColor,
    grad_low: ThemeColor,
    grad_mid: ThemeColor,
    grad_high: ThemeColor,
}

impl RawThemeDef {
    fn into_theme(self, name: String) -> Theme {
        Theme {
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
            mem_bar: self.mem_bar,
            swap_bar: self.swap_bar,
            grad_low: self.grad_low,
            grad_mid: self.grad_mid,
            grad_high: self.grad_high,
        }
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
}

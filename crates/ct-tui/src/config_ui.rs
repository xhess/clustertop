//! Config tab UI state, modal forms, fuzzy suggestion filtering, and action types.

use std::fmt;

use crate::app::ViewStateSnapshot;
use crate::theme::{Theme, ThemeColor};

/// Minimum allowed sampling interval in seconds.
pub const MIN_INTERVAL_SECS: f64 = 1.0;
/// Maximum allowed sampling interval in seconds (24 hours).
pub const MAX_INTERVAL_SECS: f64 = 86_400.0;

/// Probe tier preference for a configured node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfigTier {
    /// Automatically negotiate best available tier.
    #[default]
    Auto,
    /// Force Tier 0 POSIX `sh` + `/proc` probe.
    Tier0,
    /// Prefer Tier 1 `ct-agent` over SSH stdio.
    Tier1,
    /// Prefer Tier 2 `ct-agent` over Unix socket.
    Tier2,
}

impl ConfigTier {
    /// Returns the canonical config string for this tier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Tier0 => "0",
            Self::Tier1 => "1",
            Self::Tier2 => "2",
        }
    }

    /// Cycles through `auto -> 0 -> 1 -> 2 -> auto`.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::Auto => Self::Tier0,
            Self::Tier0 => Self::Tier1,
            Self::Tier1 => Self::Tier2,
            Self::Tier2 => Self::Auto,
        }
    }

    /// Cycles backwards through `auto -> 2 -> 1 -> 0 -> auto`.
    #[must_use]
    pub const fn cycle_prev(self) -> Self {
        match self {
            Self::Auto => Self::Tier2,
            Self::Tier0 => Self::Auto,
            Self::Tier1 => Self::Tier0,
            Self::Tier2 => Self::Tier1,
        }
    }
}

impl fmt::Display for ConfigTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single node entry shown and edited in the Config tab.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigNodeEntry {
    /// Display name used in tabs and panels.
    pub name: String,
    /// SSH destination or `localhost`.
    pub host: String,
    /// Whether this node is active.
    pub enabled: bool,
    /// Optional per-node interval override in seconds.
    pub interval_secs: Option<f64>,
    /// Preferred probe tier.
    pub tier: ConfigTier,
    /// Optional `#rrggbb` node color override.
    pub color: Option<ThemeColor>,
}

/// An SSH host suggestion discovered from `~/.ssh/config` or `known_hosts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshSuggestionItem {
    /// Host alias or hostname.
    pub host: String,
    /// Human-readable source label (e.g. `"ssh_config"`, `"known_hosts"`, `"ssh_config + known_hosts"`).
    pub source_label: String,
}

/// Editable configuration snapshot exchanged between `ct-tui` and `ct`.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigSnapshot {
    /// Global sampling interval in seconds.
    pub interval_secs: f64,
    /// Optional active theme name (`None` means default).
    pub theme: Option<String>,
    /// Node palette name (e.g. `"okabe-ito"`).
    pub palette: String,
    /// Configured node entries in display order.
    pub nodes: Vec<ConfigNodeEntry>,
    /// Current TUI view/layout settings persisted under `[view]`.
    pub view: ViewStateSnapshot,
}

impl Default for ConfigSnapshot {
    fn default() -> Self {
        Self {
            interval_secs: 2.0,
            theme: None,
            palette: "okabe-ito".to_owned(),
            nodes: Vec::new(),
            view: ViewStateSnapshot::default(),
        }
    }
}

/// Action emitted by the Config tab to the runtime session/config manager.
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigAction {
    /// Apply the updated configuration live (reconcile node sessions).
    Apply(ConfigSnapshot),
    /// Persist the configuration atomically to disk.
    Save(ConfigSnapshot),
}

/// Status feedback sent back from the config saver to `TuiState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFeedback {
    /// Human-readable status or error message.
    pub message: String,
    /// `true` when `message` describes an error.
    pub is_error: bool,
}

/// Active field in the Edit Node modal form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditNodeField {
    #[default]
    Name,
    Host,
    Interval,
    Tier,
    Color,
    Enabled,
}

impl EditNodeField {
    /// Moves to the next form field.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Name => Self::Host,
            Self::Host => Self::Interval,
            Self::Interval => Self::Tier,
            Self::Tier => Self::Color,
            Self::Color => Self::Enabled,
            Self::Enabled => Self::Name,
        }
    }

    /// Moves to the previous form field.
    #[must_use]
    pub const fn prev(self) -> Self {
        match self {
            Self::Name => Self::Enabled,
            Self::Host => Self::Name,
            Self::Interval => Self::Host,
            Self::Tier => Self::Interval,
            Self::Color => Self::Tier,
            Self::Enabled => Self::Color,
        }
    }

    /// Returns `true` if this field accepts free-form text input.
    #[must_use]
    pub const fn is_text(self) -> bool {
        matches!(self, Self::Name | Self::Host | Self::Interval | Self::Color)
    }
}

/// Active field in the Global Settings modal form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditGlobalField {
    #[default]
    Interval,
    Theme,
}

impl EditGlobalField {
    /// Toggles between `Interval` and `Theme`.
    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            Self::Interval => Self::Theme,
            Self::Theme => Self::Interval,
        }
    }
}

/// State for the Add Node fuzzy suggestion picker modal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AddNodeModalState {
    /// Current fuzzy filter text.
    pub filter: String,
    /// Currently highlighted row (`0..filtered.len()` = suggestions, `filtered.len()` = custom entry).
    pub selected: usize,
    /// Validation error message, if any.
    pub error: Option<String>,
}

/// State for the Add/Edit Node modal form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditNodeFormState {
    /// `Some(idx)` when editing an existing node, `None` when adding a custom node.
    pub edit_index: Option<usize>,
    /// Currently focused field.
    pub field: EditNodeField,
    /// Name input buffer.
    pub name: String,
    /// Host input buffer.
    pub host: String,
    /// Optional interval input buffer (empty = inherit global).
    pub interval: String,
    /// Selected tier preference.
    pub tier: ConfigTier,
    /// Optional `#rrggbb` color input buffer (empty = palette default).
    pub color: String,
    /// Enabled toggle.
    pub enabled: bool,
    /// Validation error message, if any.
    pub error: Option<String>,
}

impl EditNodeFormState {
    /// Creates an edit form prefilled from an existing [`ConfigNodeEntry`].
    #[must_use]
    pub fn from_entry(index: usize, entry: &ConfigNodeEntry) -> Self {
        Self {
            edit_index: Some(index),
            field: EditNodeField::Name,
            name: entry.name.clone(),
            host: entry.host.clone(),
            interval: entry
                .interval_secs
                .map(format_duration_secs)
                .unwrap_or_default(),
            tier: entry.tier,
            color: entry.color.map(|c| c.to_string()).unwrap_or_default(),
            enabled: entry.enabled,
            error: None,
        }
    }

    /// Creates a blank add-node form, optionally prefilled with `initial_host`.
    #[must_use]
    pub fn new_custom(initial_host: &str) -> Self {
        let trimmed = initial_host.trim();
        Self {
            edit_index: None,
            field: if trimmed.is_empty() {
                EditNodeField::Host
            } else {
                EditNodeField::Name
            },
            name: trimmed.to_owned(),
            host: trimmed.to_owned(),
            interval: String::new(),
            tier: ConfigTier::Auto,
            color: String::new(),
            enabled: true,
            error: None,
        }
    }

    /// Returns a mutable reference to the currently focused text input, if any.
    pub fn active_text_mut(&mut self) -> Option<&mut String> {
        match self.field {
            EditNodeField::Name => Some(&mut self.name),
            EditNodeField::Host => Some(&mut self.host),
            EditNodeField::Interval => Some(&mut self.interval),
            EditNodeField::Color => Some(&mut self.color),
            EditNodeField::Tier | EditNodeField::Enabled => None,
        }
    }

    /// Validates the form fields and constructs a [`ConfigNodeEntry`].
    ///
    /// # Errors
    ///
    /// Returns a human-readable validation error if `host` is empty, `interval`
    /// is invalid, or `color` is not a valid `#RRGGBB` hex color.
    pub fn validate(&self) -> Result<ConfigNodeEntry, String> {
        let host = self.host.trim().to_owned();
        if host.is_empty() {
            return Err("host must not be empty".to_owned());
        }
        let name = {
            let trimmed = self.name.trim();
            if trimmed.is_empty() {
                host.clone()
            } else {
                trimmed.to_owned()
            }
        };
        let interval_secs = {
            let trimmed = self.interval.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(parse_duration_secs(trimmed)?)
            }
        };
        let color = {
            let trimmed = self.color.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(
                    ThemeColor::from_hex(trimmed)
                        .map_err(|_| format!("invalid color '{trimmed}': expected #RRGGBB"))?,
                )
            }
        };
        Ok(ConfigNodeEntry {
            name,
            host,
            enabled: self.enabled,
            interval_secs,
            tier: self.tier,
            color,
        })
    }
}

/// State for the Global Settings modal form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditGlobalFormState {
    /// Currently focused field.
    pub field: EditGlobalField,
    /// Interval input buffer.
    pub interval: String,
    /// Index into `[None, Some(theme_0), Some(theme_1), ...]`.
    pub theme_idx: usize,
    /// Validation error message, if any.
    pub error: Option<String>,
}

impl EditGlobalFormState {
    /// Creates a [`EditGlobalFormState`] from the current snapshot and theme list.
    #[must_use]
    pub fn from_snapshot(snapshot: &ConfigSnapshot, themes: &[Theme]) -> Self {
        let theme_idx = snapshot
            .theme
            .as_deref()
            .and_then(|name| {
                themes
                    .iter()
                    .position(|t| t.name.eq_ignore_ascii_case(name))
                    .map(|idx| idx + 1)
            })
            .unwrap_or(0);
        Self {
            field: EditGlobalField::Interval,
            interval: format_duration_secs(snapshot.interval_secs),
            theme_idx,
            error: None,
        }
    }

    /// Returns the selected theme name (`None` for `(default)`).
    #[must_use]
    pub fn selected_theme_name(&self, themes: &[Theme]) -> Option<String> {
        self.theme_idx
            .checked_sub(1)
            .and_then(|idx| themes.get(idx))
            .map(|t| t.name.clone())
    }
}

/// Active modal dialog in the Config tab.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConfigModal {
    /// No modal open.
    #[default]
    None,
    /// Fuzzy SSH suggestion picker / Add Node dialog.
    AddNode(AddNodeModalState),
    /// Add/Edit Node form.
    EditNode(EditNodeFormState),
    /// Global interval/theme form.
    EditGlobal(EditGlobalFormState),
    /// Delete node confirmation prompt.
    ConfirmDelete {
        /// Index in `snapshot.nodes`.
        index: usize,
        /// Display name of the node to delete.
        name: String,
        /// Host of the node to delete.
        host: String,
    },
}

/// Complete state for the `Config` tab.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigUiState {
    /// Editable configuration snapshot.
    pub snapshot: ConfigSnapshot,
    /// Discovered SSH host suggestions.
    pub suggestions: Vec<SshSuggestionItem>,
    /// Number of hashed `known_hosts` entries that could not be listed.
    pub hashed_known_hosts_count: usize,
    /// Currently selected row index in `snapshot.nodes`.
    pub selected: usize,
    /// Active modal overlay, if any.
    pub modal: ConfigModal,
    /// Status or error message shown in the Config tab banner (`(message, is_error)`).
    pub status_message: Option<(String, bool)>,
}

impl Default for ConfigUiState {
    fn default() -> Self {
        Self {
            snapshot: ConfigSnapshot::default(),
            suggestions: Vec::new(),
            hashed_known_hosts_count: 0,
            selected: 0,
            modal: ConfigModal::None,
            status_message: None,
        }
    }
}

impl ConfigUiState {
    /// Creates a new [`ConfigUiState`].
    #[must_use]
    pub fn new(
        snapshot: ConfigSnapshot,
        suggestions: Vec<SshSuggestionItem>,
        hashed_known_hosts_count: usize,
    ) -> Self {
        Self {
            snapshot,
            suggestions,
            hashed_known_hosts_count,
            selected: 0,
            modal: ConfigModal::None,
            status_message: None,
        }
    }

    /// Clamps `selected` to a valid index in `snapshot.nodes`.
    pub fn clamp_selected(&mut self) {
        if self.snapshot.nodes.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(self.snapshot.nodes.len() - 1);
        }
    }

    /// Returns SSH suggestions not already configured in `snapshot.nodes` and matching `filter`
    /// using a case-insensitive subsequence match.
    #[must_use]
    pub fn filtered_suggestions(&self, filter: &str) -> Vec<&SshSuggestionItem> {
        self.suggestions
            .iter()
            .filter(|item| {
                !self
                    .snapshot
                    .nodes
                    .iter()
                    .any(|n| n.host.eq_ignore_ascii_case(&item.host))
            })
            .filter(|item| {
                fuzzy_match(filter, &item.host) || fuzzy_match(filter, &item.source_label)
            })
            .collect()
    }
}

/// Case-insensitive subsequence fuzzy match.
#[must_use]
pub fn fuzzy_match(query: &str, candidate: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    let mut q_chars = q.chars();
    let Some(mut target) = q_chars.next() else {
        return true;
    };
    for ch in candidate.to_ascii_lowercase().chars() {
        if ch == target {
            match q_chars.next() {
                Some(next) => target = next,
                None => return true,
            }
        }
    }
    false
}

/// Parses a duration string (`"2s"`, `"1500ms"`, `"2m"`, or `"5"`) into seconds,
/// enforcing `1.0 <= secs <= 86_400.0`.
///
/// # Errors
///
/// Returns a human-readable error message if the syntax is invalid or out of bounds.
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

    let value: f64 = num_str
        .parse()
        .map_err(|_| format!("invalid duration '{trimmed}': expected a number"))?;
    if !value.is_finite() {
        return Err(format!("invalid duration '{trimmed}': must be finite"));
    }
    let secs = value * scale;
    if !secs.is_finite() || secs < MIN_INTERVAL_SECS || secs > MAX_INTERVAL_SECS {
        return Err(format!(
            "invalid duration '{trimmed}': must be between {MIN_INTERVAL_SECS}s and {MAX_INTERVAL_SECS}s"
        ));
    }
    Ok(secs)
}

/// Formats a duration in seconds as a concise config string (e.g. `"2s"`, `"1500ms"`).
#[must_use]
pub fn format_duration_secs(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return "2s".to_owned();
    }
    let rounded_secs = secs.round();
    if (secs - rounded_secs).abs() < 1e-9 {
        return format!("{rounded_secs:.0}s");
    }
    let millis = secs * 1000.0;
    let rounded_millis = millis.round();
    if (millis - rounded_millis).abs() < 1e-6 {
        return format!("{rounded_millis:.0}ms");
    }
    format!("{secs}s")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_match_supports_subsequence_and_empty_query() {
        assert!(fuzzy_match("", "node-alpha"));
        assert!(fuzzy_match("na", "node-alpha"));
        assert!(fuzzy_match("NODE", "node-alpha"));
        assert!(!fuzzy_match("nz", "node-alpha"));
    }

    #[test]
    fn parse_duration_validates_units_and_bounds() {
        assert_eq!(parse_duration_secs("2s"), Ok(2.0));
        assert_eq!(parse_duration_secs("1500ms"), Ok(1.5));
        assert_eq!(parse_duration_secs("2m"), Ok(120.0));
        assert_eq!(parse_duration_secs("5"), Ok(5.0));
        assert!(parse_duration_secs("500ms").is_err());
        assert!(parse_duration_secs("abc").is_err());
    }
}

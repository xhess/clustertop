//! Shared style layer: the single source for every visual primitive of the TUI (ADR 0010).
//!
//! Views must not format numbers, build bars or truncate text themselves; they call into this
//! module so that the same fact looks the same on every tab.
//!
//! Rules enforced here:
//! - bars are `[■■□□]` (filled `■` in the theme gradient, empty `□`), see [`bar`];
//! - percentages always have one decimal (`42.5%`, `100.0%`), see [`pct`];
//! - rates always end in `/s`, byte sizes never do, see [`bytes`] and [`rate`];
//! - truncated text always ends in `…`, see [`ellipsize`] and [`clip_line`];
//! - node states have one label per state on every tab, see [`state_label`];
//! - a node's agent reads the same everywhere, see [`agent_label`].

use ct_proto::{AgentRelease, DownReason, FallbackReason, NodeState, Tier};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

use crate::theme::{Theme, ThemeColor};

/// Truncation marker appended to every shortened text.
pub const ELLIPSIS: char = '…';
/// Smallest drawn bar interior (number of `■`/`□` cells).
pub const BAR_MIN: usize = 3;
/// Widest drawn bar interior.
pub const BAR_MAX: usize = 24;

// ---------------------------------------------------------------------------------------------
// Skin: theme styles
// ---------------------------------------------------------------------------------------------

/// Theme plus colour depth; hands out the styles every view needs.
#[derive(Clone, Copy)]
pub struct Skin<'a> {
    /// Active theme.
    pub theme: &'a Theme,
    /// Whether 24-bit colour is available.
    pub truecolor: bool,
}

impl<'a> Skin<'a> {
    /// Creates a skin for `theme`.
    #[must_use]
    pub const fn new(theme: &'a Theme, truecolor: bool) -> Self {
        Self { theme, truecolor }
    }

    /// Converts a [`ThemeColor`] to a terminal colour for this skin.
    #[must_use]
    pub fn color(&self, color: ThemeColor) -> Color {
        color.to_terminal_color(self.truecolor)
    }

    /// Plain foreground style.
    #[must_use]
    pub fn fg(&self) -> Style {
        Style::default().fg(self.color(self.theme.fg))
    }

    /// Bold foreground style (names, emphasised values).
    #[must_use]
    pub fn bold(&self) -> Style {
        self.fg().add_modifier(Modifier::BOLD)
    }

    /// Dimmed style for labels and secondary text.
    #[must_use]
    pub fn muted(&self) -> Style {
        Style::default().fg(self.color(self.theme.muted))
    }

    /// Accent style for keys and table headers.
    #[must_use]
    pub fn key(&self) -> Style {
        Style::default()
            .fg(self.color(self.theme.title_accent))
            .add_modifier(Modifier::BOLD)
    }

    /// Border / separator style.
    #[must_use]
    pub fn border(&self) -> Style {
        Style::default().fg(self.color(self.theme.border))
    }

    /// Highlight style for a selected table row.
    #[must_use]
    pub fn selected(&self) -> Style {
        self.on_selected(self.fg())
    }

    /// Puts a cell of any colour on the selection highlight. Muted text becomes plain
    /// foreground: some themes use one colour for muted text and the highlight.
    #[must_use]
    pub fn on_selected(&self, style: Style) -> Style {
        let style = if style.fg == self.muted().fg {
            style.fg(self.color(self.theme.fg))
        } else {
            style
        };
        style
            .bg(self.color(self.theme.border))
            .add_modifier(Modifier::BOLD)
    }

    /// The CPU mode colours in stacking order (`user`, `nice`, `system`, `iowait`, `irq`, `steal`).
    #[must_use]
    pub fn cpu_modes(&self) -> [Color; 6] {
        self.theme.cpu_mode_colors().map(|c| self.color(c))
    }

    /// Theme gradient colour for `pct` (clamped to `0..=100`).
    #[must_use]
    pub fn gradient(&self, pct: f64) -> Color {
        self.theme.gradient_color(clamp_pct(pct), self.truecolor)
    }
}

// ---------------------------------------------------------------------------------------------
// Panels
// ---------------------------------------------------------------------------------------------

/// Rounded panel block with a pill title; every panel and popup uses this.
#[must_use]
pub fn panel<'a>(skin: &Skin<'_>, title: &'a str) -> Block<'a> {
    skin.theme.block_for(title, skin.truecolor)
}

/// Rectangle of at most `max_w` x `max_h` centred in `area`, or `None` when too small.
#[must_use]
pub fn centered_popup(area: Rect, max_w: u16, max_h: u16) -> Option<Rect> {
    let w = area.width.min(max_w);
    let h = area.height.min(max_h);
    if w < 10 || h < 4 {
        return None;
    }
    Some(Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    ))
}

/// Renders `lines` into `area`, shortening every line that is too wide with `…`.
pub fn render_lines(frame: &mut Frame, area: Rect, lines: Vec<Line<'_>>) {
    let width = usize::from(area.width);
    let lines: Vec<Line<'_>> = lines.into_iter().map(|l| clip_line(l, width)).collect();
    frame.render_widget(Paragraph::new(lines), area);
}

// ---------------------------------------------------------------------------------------------
// Numbers
// ---------------------------------------------------------------------------------------------

/// Clamps a percentage to `0.0..=100.0`; `NaN` becomes `0.0`.
#[must_use]
pub fn clamp_pct(pct: f64) -> f64 {
    if pct.is_nan() {
        0.0
    } else {
        pct.clamp(0.0, 100.0)
    }
}

/// Formats a percentage with exactly one decimal, e.g. `42.5%`.
#[must_use]
pub fn pct(value: f64) -> String {
    format!("{:.1}%", clamp_pct(value))
}

/// Formats a percentage without decimals, e.g. `42%` (compact cells and chart axes).
#[must_use]
pub fn pct0(value: f64) -> String {
    format!("{:.0}%", clamp_pct(value))
}

/// Like [`pct`], right-aligned to `width` columns.
#[must_use]
pub fn pct_w(value: f64, width: usize) -> String {
    format!("{:>width$}", pct(value))
}

/// Formats an unbounded percentage (process / container CPU can exceed 100) with one decimal.
#[must_use]
pub fn pct_unbounded(value: f64) -> String {
    let v = if value.is_finite() {
        value.clamp(0.0, 9999.9)
    } else {
        0.0
    };
    format!("{v:.1}%")
}

/// Used/total ratio in `0.0..=1.0`, and the same as a percentage.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn ratio(used: u64, total: u64) -> (f64, f64) {
    if total == 0 {
        return (0.0, 0.0);
    }
    let r = (used as f64 / total as f64).clamp(0.0, 1.0);
    (r, r * 100.0)
}

const KIB: f64 = 1024.0;
const MIB: f64 = 1024.0 * KIB;
const GIB: f64 = 1024.0 * MIB;
const TIB: f64 = 1024.0 * GIB;

/// Formats a byte size (never carries `/s`), e.g. `1.5GiB`.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn bytes(value: u64) -> String {
    let b = value as f64;
    if b >= TIB {
        format!("{:.1}TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.1}GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1}MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1}KiB", b / KIB)
    } else {
        format!("{value}B")
    }
}

fn rate_value(bytes_per_sec: f64) -> String {
    if !bytes_per_sec.is_finite() || bytes_per_sec <= 0.0 {
        return "0B".to_owned();
    }
    if bytes_per_sec >= GIB {
        format!("{:.1}GiB", bytes_per_sec / GIB)
    } else if bytes_per_sec >= MIB {
        format!("{:.1}MiB", bytes_per_sec / MIB)
    } else if bytes_per_sec >= KIB {
        format!("{:.1}KiB", bytes_per_sec / KIB)
    } else {
        format!("{bytes_per_sec:.0}B")
    }
}

/// Formats a throughput; always ends in `/s`, e.g. `1.5MiB/s`.
#[must_use]
pub fn rate(bytes_per_sec: f64) -> String {
    format!("{}/s", rate_value(bytes_per_sec))
}

/// Placeholder for a rate cell whose previous counters are unknown (e.g. a cgroup
/// outside the agent's baseline bound).
pub const NO_RATE: &str = "—";

/// Formats two throughputs (read/write or rx/tx) with a single trailing `/s`: `1.5MiB/0B/s`.
#[must_use]
pub fn rate_pair(first: f64, second: f64) -> String {
    format!("{}/{}/s", rate_value(first), rate_value(second))
}

/// Formats an uptime, e.g. `3d 4h 12m`, `1h 2m`, `5m 3s`, `7s`.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn uptime(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0s".to_owned();
    }
    let total = secs as u64;
    let days = total / 86_400;
    let hours = (total % 86_400) / 3_600;
    let mins = (total % 3_600) / 60;
    let rem_secs = total % 60;

    if days > 0 {
        format!("{days}d {hours}h {mins}m")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else if mins > 0 {
        format!("{mins}m {rem_secs}s")
    } else {
        format!("{rem_secs}s")
    }
}

// ---------------------------------------------------------------------------------------------
// Bars
// ---------------------------------------------------------------------------------------------

/// Bar interior width for a row that has `avail` columns left for the whole bar (brackets
/// included), or `None` when there is not enough room for a readable bar.
#[must_use]
pub fn bar_width(avail: usize) -> Option<usize> {
    let inner = avail.saturating_sub(2);
    (inner >= BAR_MIN).then_some(inner.min(BAR_MAX))
}

/// Number of filled and empty cells for `ratio` in a bar of `width` cells.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn bar_cells(ratio: f64, width: usize) -> (usize, usize) {
    let clamped = if ratio.is_nan() {
        0.0
    } else {
        ratio.clamp(0.0, 1.0)
    };
    let filled = ((clamped * (width as f64)).round() as usize).min(width);
    (filled, width - filled)
}

/// The one inline bar: `[■■□□]` with `width` interior cells, filled in the theme gradient of
/// `pct`. Total width is `width + 2`.
#[must_use]
pub fn bar(skin: &Skin<'_>, pct_value: f64, width: usize) -> Vec<Span<'static>> {
    let p = clamp_pct(pct_value);
    let (filled, empty) = bar_cells(p / 100.0, width);
    vec![
        Span::styled("[", skin.muted()),
        Span::styled("■".repeat(filled), Style::default().fg(skin.gradient(p))),
        Span::styled("□".repeat(empty), skin.border()),
        Span::styled("]", skin.muted()),
    ]
}

// ---------------------------------------------------------------------------------------------
// Nodes
// ---------------------------------------------------------------------------------------------

/// Tier label (`Tier0`..`Tier2`).
#[must_use]
pub const fn tier_label(tier: Tier) -> &'static str {
    match tier {
        Tier::Tier0 => "Tier0",
        Tier::Tier1 => "Tier1",
        Tier::Tier2 => "Tier2",
    }
}

/// Short reason text for a down node.
#[must_use]
pub fn down_reason(reason: &DownReason) -> String {
    match reason {
        DownReason::AuthFailed => "auth failed".to_owned(),
        DownReason::HostUnreachable => "unreachable".to_owned(),
        DownReason::ProbeError(msg) | DownReason::Other(msg) => msg.clone(),
        DownReason::Exited(Some(code)) => format!("exit {code}"),
        DownReason::Exited(None) => "exited".to_owned(),
    }
}

/// The node state text, identical on every tab: `UP (Tier0)`, `STALE`, `CONNECTING`,
/// `DOWN: reason`.
#[must_use]
pub fn state_label(state: &NodeState) -> String {
    match state {
        NodeState::Connecting => "CONNECTING".to_owned(),
        NodeState::Up { tier } => format!("UP ({})", tier_label(*tier)),
        NodeState::Stale => "STALE".to_owned(),
        NodeState::Down { reason, .. } => format!("DOWN: {}", down_reason(reason)),
    }
}

/// Like [`state_label`], appending a short `agent too old` / `agent too new` badge when
/// a Tier 0 connection resulted from a protocol version mismatch.
#[must_use]
pub fn state_label_with_fallback(state: &NodeState, fallback: Option<&FallbackReason>) -> String {
    match (state, fallback) {
        (NodeState::Up { tier: Tier::Tier0 }, Some(FallbackReason::AgentTooOld)) => {
            "UP (Tier0, agent too old)".to_owned()
        }
        (NodeState::Up { tier: Tier::Tier0 }, Some(FallbackReason::AgentTooNew)) => {
            "UP (Tier0, agent too new)".to_owned()
        }
        _ => state_label(state),
    }
}

/// Widest agent version shown before it is cut.
const AGENT_VERSION_MAX: usize = 20;

/// The agent text, `agent <version> p<proto>`, ending in `≠client` when the release or
/// protocol is not the client's.
#[must_use]
pub fn agent_label(agent: &AgentRelease, client_version: &str) -> String {
    let version = ellipsize(&agent.printable_version(), AGENT_VERSION_MAX);
    let mut label = format!("agent {version} p{}", agent.proto);
    if agent.differs_from(client_version) {
        label.push_str(" ≠client");
    }
    label
}

/// Style matching [`agent_label`]: muted, or the warning colour when it differs.
#[must_use]
pub fn agent_style(skin: &Skin<'_>, agent: &AgentRelease, client_version: &str) -> Style {
    if agent.differs_from(client_version) {
        Style::default()
            .fg(skin.color(skin.theme.status_stale))
            .add_modifier(Modifier::BOLD)
    } else {
        skin.muted()
    }
}

/// Colour matching [`state_label`].
#[must_use]
pub fn state_color(skin: &Skin<'_>, state: &NodeState) -> Color {
    match state {
        NodeState::Connecting => skin.color(skin.theme.muted),
        NodeState::Up { .. } => skin.color(skin.theme.status_up),
        NodeState::Stale => skin.color(skin.theme.status_stale),
        NodeState::Down { .. } => skin.color(skin.theme.status_down),
    }
}

/// The coloured `■ ` marker that identifies a node everywhere.
#[must_use]
pub fn marker(color: Color) -> Span<'static> {
    Span::styled("■ ", Style::default().fg(color))
}

// ---------------------------------------------------------------------------------------------
// Truncation
// ---------------------------------------------------------------------------------------------

#[inline]
fn char_width(c: char) -> usize {
    if c.is_ascii() && !c.is_ascii_control() {
        return 1;
    }
    let mut buf = [0u8; 4];
    Span::raw(&*c.encode_utf8(&mut buf)).width()
}

fn str_width(s: &str) -> usize {
    if s.bytes().all(|b| (0x20..0x7F).contains(&b)) {
        return s.len();
    }
    s.chars().map(char_width).sum()
}

/// Columns `s` takes, measured as [`ellipsize`] and [`fit`] do.
#[must_use]
pub fn display_width(s: &str) -> usize {
    str_width(s)
}

fn ellipsize_with_width(s: &str, width: usize) -> (String, usize) {
    let total = str_width(s);
    if total <= width {
        return (s.to_owned(), total);
    }
    if width == 0 {
        return (String::new(), 0);
    }
    let budget = width - 1;
    let mut out = String::with_capacity(s.len().min(width + 3));
    let mut used = 0usize;
    for c in s.chars() {
        let w = char_width(c);
        if used + w > budget {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push(ELLIPSIS);
    (out, used + 1)
}

/// Formats a concise overflow/scroll status marker (e.g. `… +3 more`, `… ↑2 above · +1 more`,
/// `… ↑3 above`). Returns an empty string when nothing is hidden above or below.
#[must_use]
pub fn overflow_marker(above: usize, below: usize) -> String {
    match (above, below) {
        (0, 0) => String::new(),
        (0, b) => format!("{ELLIPSIS} +{b} more"),
        (a, 0) => format!("{ELLIPSIS} ↑{a} above"),
        (a, b) => format!("{ELLIPSIS} ↑{a} above · +{b} more"),
    }
}

/// Shortens `s` to at most `width` columns, ending in `…` when it was cut.
#[must_use]
pub fn ellipsize(s: &str, width: usize) -> String {
    ellipsize_with_width(s, width).0
}

/// [`ellipsize`] then left-align, padded with spaces to exactly `width` columns.
#[must_use]
pub fn fit(s: &str, width: usize) -> String {
    let (mut t, w) = ellipsize_with_width(s, width);
    let pad = width.saturating_sub(w);
    if pad > 0 {
        t.reserve(pad);
        for _ in 0..pad {
            t.push(' ');
        }
    }
    t
}

/// [`ellipsize`] then right-align to exactly `width` columns.
#[must_use]
pub fn fit_right(s: &str, width: usize) -> String {
    let (t, w) = ellipsize_with_width(s, width);
    let pad = width.saturating_sub(w);
    if pad == 0 {
        return t;
    }
    let mut out = String::with_capacity(pad + t.len());
    for _ in 0..pad {
        out.push(' ');
    }
    out.push_str(&t);
    out
}

/// Cuts `line` to `width` columns; a cut line ends in `…` (keeping the style of the last span).
#[must_use]
pub fn clip_line(line: Line<'_>, width: usize) -> Line<'_> {
    if line.width() <= width {
        return line;
    }
    let mut spans: Vec<Span<'_>> = Vec::with_capacity(line.spans.len());
    let budget = width.saturating_sub(1);
    let mut used = 0usize;
    'outer: for span in line.spans {
        let w = span.width();
        if used + w <= budget {
            used += w;
            spans.push(span);
            continue;
        }
        let mut part = String::new();
        for c in span.content.chars() {
            let cw = char_width(c);
            if used + cw > budget {
                break;
            }
            part.push(c);
            used += cw;
        }
        part.push(ELLIPSIS);
        spans.push(Span::styled(part, span.style));
        break 'outer;
    }
    if width == 0 {
        spans.clear();
    }
    Line {
        style: line.style,
        alignment: line.alignment,
        spans,
    }
}

// ---------------------------------------------------------------------------------------------
// Key hints: footer and help come from these tables
// ---------------------------------------------------------------------------------------------

/// Which keys apply: the active tab and mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyMode {
    /// Dashboard (All or node tab without the process table).
    Dashboard,
    /// Process table (or tree) is shown.
    Processes,
    /// Containers tab.
    Containers,
    /// Config tab.
    Config,
}

impl KeyMode {
    const fn bit(self) -> u8 {
        match self {
            Self::Dashboard => 1,
            Self::Processes => 2,
            Self::Containers => 4,
            Self::Config => 8,
        }
    }
}

const D: u8 = 1;
const P: u8 = 2;
const C: u8 = 4;
const G: u8 = 8;
const ALL: u8 = D | P | C | G;

/// One footer entry: key, label, modes it is shown in, and whether it needs an active
/// process cgroup filter.
struct Hint {
    key: &'static str,
    label: &'static str,
    modes: u8,
    needs_cg_filter: bool,
}

const fn h(key: &'static str, label: &'static str, modes: u8) -> Hint {
    Hint {
        key,
        label,
        modes,
        needs_cg_filter: false,
    }
}

/// The footer table, in display order. Every tab's footer is a filter of this list.
const HINTS: &[Hint] = &[
    h("q", "quit", ALL),
    h("?", "help", ALL),
    h("Tab/1-9", "tabs", ALL),
    h("c", "cpu", D),
    h("p", "procs", D),
    h("p", "dash", P),
    h("g", "grp", C),
    h("s", "sort", P | C),
    h("r", "rev", P | C),
    h("/", "filter", P | C),
    h("T", "tree", P),
    h("x", "kthreads", P),
    h("↑↓/PgUpDn", "sel", C),
    h("Enter", "procs", C),
    h("j/k", "sel", G),
    h("Space", "toggle", G),
    h("J/K", "move", G),
    h("a", "add", G),
    h("e", "edit", G),
    h("g", "glob", G),
    h("d", "del", G),
    h("s", "save", G),
    Hint {
        key: "Esc",
        label: "clear cg",
        modes: P,
        needs_cg_filter: true,
    },
    h("t", "theme", D | P | C | G),
];

/// Footer `(key, label)` pairs for `mode`; `cg_filter` adds the `Esc clear cg` hint.
#[must_use]
pub fn footer_pairs(mode: KeyMode, cg_filter: bool) -> Vec<(&'static str, &'static str)> {
    HINTS
        .iter()
        .filter(|h| h.modes & mode.bit() != 0 && (!h.needs_cg_filter || cg_filter))
        .map(|h| (h.key, h.label))
        .collect()
}

/// Footer line: `q quit  ? help ...  │ theme: name` (theme name only when it fits in `width`).
#[must_use]
pub fn footer_line(
    skin: &Skin<'_>,
    mode: KeyMode,
    cg_filter: bool,
    theme_name: &str,
    width: usize,
) -> Line<'static> {
    let pairs = footer_pairs(mode, cg_filter);
    let mut spans = Vec::with_capacity(pairs.len() * 3 + 2);
    for (i, (key, label)) in pairs.iter().enumerate() {
        let lead = if i == 0 { " " } else { "  " };
        spans.push(Span::styled(format!("{lead}{key}"), skin.key()));
        spans.push(Span::styled(format!(" {label}"), skin.muted()));
    }
    let hints_w: usize = spans.iter().map(Span::width).sum();
    let theme_text = format!("theme: {theme_name}");
    // The theme name is the first thing to go when the keys alone fill the row.
    if hints_w + 3 + theme_text.chars().count() <= width {
        spans.push(Span::styled(" │ ", skin.border()));
        spans.push(Span::styled(theme_text, skin.muted()));
    }
    Line::from(spans)
}

/// Footer shown while a filter is being typed.
#[must_use]
pub fn filter_line(skin: &Skin<'_>, filter: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(" /", skin.key()),
        Span::styled(format!("{filter}_  "), skin.fg()),
        Span::styled("Enter", skin.key()),
        Span::styled(" apply  ", skin.muted()),
        Span::styled("Esc", skin.key()),
        Span::styled(" clear", skin.muted()),
    ])
}

/// Help overlay rows `(keys, description)`.
pub const HELP_ROWS: &[(&str, &str)] = &[
    ("Tab / →", "Next tab (All / node)"),
    ("BackTab / ←", "Previous tab"),
    ("1..9", "Jump to tab 1..9"),
    ("c", "Toggle CPU stacked / normalized"),
    ("n", "Toggle Net sum / per-node"),
    ("v", "Cycle side pane (off/procs/containers)"),
    ("p", "Toggle merged process table"),
    ("l / b", "Processes: top-N/node / basename"),
    ("s / r", "Cycle / reverse sort"),
    ("/", "Filter processes (Enter/Esc)"),
    ("T", "Toggle per-node process tree"),
    ("x", "Show/hide kernel threads in tree (T)"),
    ("f", "Containers: filter by kind"),
    ("g / ↑↓ / ⏎", "Containers: group / select / procs"),
    ("PgUp / PgDn", "Containers: page up / down (10 rows)"),
    ("Space / J/K", "Config: toggle / reorder node"),
    ("a/e/g/d/s", "Config: add/edit/global/del/save"),
    ("t", "Cycle color theme"),
    ("W", "Save config and view layout"),
    ("? / h", "Toggle this help overlay"),
    ("Esc", "Close help overlay"),
    ("q / Ctrl-C", "Quit clustertop"),
];

/// Closing hint line of the help overlay.
pub const HELP_CLOSE: &str = "Press Esc or ? to close";

/// Width of the key column in the help overlay.
pub const HELP_KEY_W: usize = 13;

/// Help overlay content height: one row per entry plus the closing hint.
#[must_use]
pub fn help_height() -> usize {
    HELP_ROWS.len() + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_has_one_decimal_and_clamps() {
        assert_eq!(pct(42.54), "42.5%");
        assert_eq!(pct(100.0), "100.0%");
        assert_eq!(pct(-3.0), "0.0%");
        assert_eq!(pct(f64::NAN), "0.0%");
        assert_eq!(pct_w(7.0, 6), "  7.0%");
        assert_eq!(pct_unbounded(250.04), "250.0%");
    }

    #[test]
    fn rates_end_in_per_second_and_bytes_do_not() {
        assert_eq!(rate(0.0), "0B/s");
        assert_eq!(rate(1536.0), "1.5KiB/s");
        assert_eq!(rate_pair(1024.0, 0.0), "1.0KiB/0B/s");
        assert_eq!(bytes(1536), "1.5KiB");
        assert_eq!(bytes(12), "12B");
    }

    #[test]
    fn ellipsis_marks_every_cut() {
        assert_eq!(ellipsize("abc", 3), "abc");
        assert_eq!(ellipsize("abcdef", 4), "abc…");
        assert_eq!(ellipsize("abcdef", 1), "…");
        assert_eq!(ellipsize("abcdef", 0), "");
        assert_eq!(fit("ab", 4), "ab  ");
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit_right("ab", 4), "  ab");
    }

    #[test]
    fn clip_line_cuts_across_spans() {
        let line = Line::from(vec![Span::raw("hello "), Span::raw("world")]);
        let clipped = clip_line(line, 8);
        let text: String = clipped.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "hello w…");
        let short = clip_line(Line::from("abc"), 10);
        assert_eq!(short.width(), 3);
    }

    #[test]
    fn bar_width_needs_room_and_is_capped() {
        assert_eq!(bar_width(4), None);
        assert_eq!(bar_width(5), Some(3));
        assert_eq!(bar_width(200), Some(BAR_MAX));
        assert_eq!(bar_cells(0.5, 10), (5, 5));
        assert_eq!(bar_cells(f64::NAN, 4), (0, 4));
    }

    #[test]
    fn state_labels_are_uniform() {
        assert_eq!(
            state_label(&NodeState::Up { tier: Tier::Tier0 }),
            "UP (Tier0)"
        );
        assert_eq!(state_label(&NodeState::Stale), "STALE");
        assert_eq!(state_label(&NodeState::Connecting), "CONNECTING");
        assert_eq!(
            state_label(&NodeState::Down {
                reason: DownReason::AuthFailed,
                retry_at_ms: 0
            }),
            "DOWN: auth failed"
        );
        assert_eq!(
            state_label_with_fallback(
                &NodeState::Up { tier: Tier::Tier0 },
                Some(&FallbackReason::AgentTooOld)
            ),
            "UP (Tier0, agent too old)"
        );
        assert_eq!(
            state_label_with_fallback(
                &NodeState::Up { tier: Tier::Tier0 },
                Some(&FallbackReason::AgentTooNew)
            ),
            "UP (Tier0, agent too new)"
        );
        assert_eq!(
            state_label_with_fallback(
                &NodeState::Up { tier: Tier::Tier1 },
                Some(&FallbackReason::AgentTooOld)
            ),
            "UP (Tier1)"
        );
        assert_eq!(
            state_label_with_fallback(&NodeState::Stale, Some(&FallbackReason::AgentTooOld)),
            "STALE"
        );
    }

    #[test]
    fn overflow_marker_reports_above_and_below() {
        assert_eq!(overflow_marker(0, 0), "");
        assert_eq!(overflow_marker(0, 3), "… +3 more");
        assert_eq!(overflow_marker(2, 0), "… ↑2 above");
        assert_eq!(overflow_marker(2, 1), "… ↑2 above · +1 more");
    }

    #[test]
    fn footer_p_hint_follows_mode() {
        let dash = footer_pairs(KeyMode::Dashboard, false);
        assert!(dash.contains(&("p", "procs")));
        let procs = footer_pairs(KeyMode::Processes, false);
        assert!(procs.contains(&("p", "dash")));
        assert!(!procs.contains(&("p", "procs")));
        assert!(!procs.contains(&("Esc", "clear cg")));
        assert!(footer_pairs(KeyMode::Processes, true).contains(&("Esc", "clear cg")));
        assert!(footer_pairs(KeyMode::Containers, false).contains(&("t", "theme")));
        for mode in [
            KeyMode::Dashboard,
            KeyMode::Processes,
            KeyMode::Containers,
            KeyMode::Config,
        ] {
            let pairs = footer_pairs(mode, false);
            assert_eq!(pairs[0], ("q", "quit"));
            assert_eq!(pairs[1], ("?", "help"));
        }
    }
}

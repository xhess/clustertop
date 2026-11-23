//! btop-inspired theming engine with 3-stop RGB gradients and serde support.

use std::fmt;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders};
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};

/// An RGB color that serializes/deserializes as a `#rrggbb` hex string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColor {
    /// Red channel (`0..=255`).
    pub r: u8,
    /// Green channel (`0..=255`).
    pub g: u8,
    /// Blue channel (`0..=255`).
    pub b: u8,
}

impl ThemeColor {
    /// Creates a new [`ThemeColor`] from RGB components.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Converts this color to a [`ratatui::style::Color::Rgb`].
    #[must_use]
    pub const fn to_color(self) -> Color {
        Color::Rgb(self.r, self.g, self.b)
    }

    /// Converts this color to the nearest xterm 256-color palette index.
    #[must_use]
    pub fn to_256_color(self) -> Color {
        const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
        let nearest_idx = |v: u8| -> u8 {
            let mut best_i = 0u8;
            let mut best_dist = u16::MAX;
            for (i, &lvl) in CUBE_LEVELS.iter().enumerate() {
                let dist = u16::from(v.abs_diff(lvl));
                if dist < best_dist {
                    best_dist = dist;
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        best_i = i as u8;
                    }
                }
            }
            best_i
        };
        let r6 = nearest_idx(self.r);
        let g6 = nearest_idx(self.g);
        let b6 = nearest_idx(self.b);
        Color::Indexed(16 + 36 * r6 + 6 * g6 + b6)
    }

    /// Converts this color to [`Color::Rgb`] if `truecolor` is `true`, or xterm 256-color otherwise.
    #[must_use]
    pub fn to_terminal_color(self, truecolor: bool) -> Color {
        if truecolor {
            self.to_color()
        } else {
            self.to_256_color()
        }
    }

    /// Parses a `#rrggbb` hex color string.
    ///
    /// # Errors
    ///
    /// Returns an error message if `s` is not `#` followed by 6 hex digits.
    pub fn from_hex(s: &str) -> Result<Self, String> {
        let hex = s
            .strip_prefix('#')
            .ok_or_else(|| format!("invalid hex color '{s}': missing '#' prefix"))?;
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "invalid hex color '{s}': expected '#rrggbb' (6 hex digits)"
            ));
        }
        let r = u8::from_str_radix(&hex[0..2], 16)
            .map_err(|_| format!("invalid hex color '{s}': bad red channel"))?;
        let g = u8::from_str_radix(&hex[2..4], 16)
            .map_err(|_| format!("invalid hex color '{s}': bad green channel"))?;
        let b = u8::from_str_radix(&hex[4..6], 16)
            .map_err(|_| format!("invalid hex color '{s}': bad blue channel"))?;
        Ok(Self { r, g, b })
    }
}

impl From<ThemeColor> for Color {
    fn from(c: ThemeColor) -> Self {
        c.to_color()
    }
}

impl fmt::Display for ThemeColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

impl Serialize for ThemeColor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ThemeColor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::from_hex(&s).map_err(de::Error::custom)
    }
}

/// Color palette and widget styling for `clustertop`.
///
/// Designed to be serializable to/from TOML or JSON for user-defined themes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Theme {
    /// Human-readable theme identifier (e.g. `btop-default`, `nord`).
    pub name: String,
    /// Primary background color.
    pub bg: ThemeColor,
    /// Primary foreground text color.
    pub fg: ThemeColor,
    /// Box border color.
    pub border: ThemeColor,
    /// Panel title text color.
    pub title: ThemeColor,
    /// Accent color for keybinds and highlighted labels.
    pub title_accent: ThemeColor,
    /// Muted/secondary text color.
    pub muted: ThemeColor,
    /// Indicator color for [`ct_proto::NodeState::Up`].
    pub status_up: ThemeColor,
    /// Indicator color for [`ct_proto::NodeState::Stale`].
    pub status_stale: ThemeColor,
    /// Indicator color for [`ct_proto::NodeState::Down`].
    pub status_down: ThemeColor,
    /// Color for the CPU history chart line.
    pub cpu_line: ThemeColor,
    /// CPU mode chart: `user` time.
    pub cpu_user: ThemeColor,
    /// CPU mode chart: `nice` time.
    pub cpu_nice: ThemeColor,
    /// CPU mode chart: `system` (kernel) time.
    pub cpu_system: ThemeColor,
    /// CPU mode chart: `iowait` time.
    pub cpu_iowait: ThemeColor,
    /// CPU mode chart: `irq` + `softirq` time.
    pub cpu_irq: ThemeColor,
    /// CPU mode chart: `steal` time.
    pub cpu_steal: ThemeColor,
    /// Color for the RAM usage bar.
    pub mem_bar: ThemeColor,
    /// Color for the Swap usage bar.
    pub swap_bar: ThemeColor,
    /// Low-load (`0%`) gradient stop.
    pub grad_low: ThemeColor,
    /// Mid-load (`50%`) gradient stop.
    pub grad_mid: ThemeColor,
    /// High-load (`100%`) gradient stop.
    pub grad_high: ThemeColor,
}

impl Default for Theme {
    fn default() -> Self {
        Self::btop_default()
    }
}

impl Theme {
    /// Interpolates the 3-stop gradient (`grad_low` -> `grad_mid` -> `grad_high`)
    /// for a percentage clamped to `0.0..=100.0`, returning a [`ThemeColor`].
    #[must_use]
    pub fn gradient_theme_color(&self, pct: f64) -> ThemeColor {
        let clamped = if pct.is_nan() {
            0.0
        } else {
            pct.clamp(0.0, 100.0)
        };
        let (a, b, t) = if clamped <= 50.0 {
            (self.grad_low, self.grad_mid, clamped / 50.0)
        } else {
            (self.grad_mid, self.grad_high, (clamped - 50.0) / 50.0)
        };
        ThemeColor::new(
            lerp_channel(a.r, b.r, t),
            lerp_channel(a.g, b.g, t),
            lerp_channel(a.b, b.b, t),
        )
    }

    /// Interpolates the 3-stop gradient (`grad_low` -> `grad_mid` -> `grad_high`)
    /// for a percentage clamped to `0.0..=100.0` as 24-bit RGB.
    #[must_use]
    pub fn gradient(&self, pct: f64) -> Color {
        self.gradient_theme_color(pct).to_color()
    }

    /// Interpolates the 3-stop gradient for `pct`, using 24-bit RGB when `truecolor`
    /// is `true` or xterm 256-color fallback otherwise.
    #[must_use]
    pub fn gradient_color(&self, pct: f64, truecolor: bool) -> Color {
        self.gradient_theme_color(pct).to_terminal_color(truecolor)
    }

    /// The six CPU mode colors in stacking order (`user`, `nice`, `system`, `iowait`, `irq`,
    /// `steal`), matching [`ct_proto::CpuModes::values`].
    #[must_use]
    pub const fn cpu_mode_colors(&self) -> [ThemeColor; ct_proto::CpuModes::COUNT] {
        [
            self.cpu_user,
            self.cpu_nice,
            self.cpu_system,
            self.cpu_iowait,
            self.cpu_irq,
            self.cpu_steal,
        ]
    }

    /// The CPU mode colors derived from this theme's other slots, for custom themes that define
    /// none (same order as [`Theme::cpu_mode_colors`]).
    #[must_use]
    pub const fn derived_cpu_mode_colors(&self) -> [ThemeColor; ct_proto::CpuModes::COUNT] {
        [
            self.cpu_line,     // user
            self.mem_bar,      // nice
            self.status_down,  // system
            self.status_stale, // iowait
            self.title_accent, // irq
            self.swap_bar,     // steal
        ]
    }

    /// Builds a `btop`-style `─┐title┌` pill [`Line`] for use in [`Block::title`].
    #[must_use]
    pub fn border_pill<'a>(&self, title: &'a str) -> Line<'a> {
        self.border_pill_for(title, true)
    }

    /// Builds a `btop`-style `─┐title┌` pill [`Line`] respecting `truecolor`.
    #[must_use]
    pub fn border_pill_for<'a>(&self, title: &'a str, truecolor: bool) -> Line<'a> {
        let border = self.border.to_terminal_color(truecolor);
        let title_fg = self.title.to_terminal_color(truecolor);
        Line::from(vec![
            Span::styled("─┐", Style::default().fg(border)),
            Span::styled(
                title,
                Style::default().fg(title_fg).add_modifier(Modifier::BOLD),
            ),
            Span::styled("┌", Style::default().fg(border)),
        ])
    }

    /// Builds a rounded-border [`Block`] (`╭─┐title┌─╮`) styled with this theme.
    #[must_use]
    pub fn block<'a>(&self, title: &'a str) -> Block<'a> {
        self.block_for(title, true)
    }

    /// Builds a rounded-border [`Block`] styled with this theme, respecting `truecolor`.
    #[must_use]
    pub fn block_for<'a>(&self, title: &'a str, truecolor: bool) -> Block<'a> {
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(self.border.to_terminal_color(truecolor)))
            .style(
                Style::default()
                    .bg(self.bg.to_terminal_color(truecolor))
                    .fg(self.fg.to_terminal_color(truecolor)),
            )
            .title(self.border_pill_for(title, truecolor))
    }

    /// Looks up a built-in theme by name (case-insensitive).
    #[must_use]
    pub fn builtin(name: &str) -> Option<Self> {
        Self::all_builtins()
            .into_iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
    }

    /// Returns all built-in themes in cycle order.
    #[must_use]
    pub fn all_builtins() -> Vec<Self> {
        vec![
            Self::btop_default(),
            Self::nord(),
            Self::gruvbox(),
            Self::dracula(),
            Self::catppuccin_mocha(),
        ]
    }

    /// Returns the names of all built-in themes.
    #[must_use]
    pub const fn builtin_names() -> &'static [&'static str] {
        &[
            "btop-default",
            "nord",
            "gruvbox",
            "dracula",
            "catppuccin-mocha",
        ]
    }

    /// Returns the next built-in theme after `name`, wrapping around to the first.
    #[must_use]
    pub fn next(name: &str) -> Self {
        let all = Self::all_builtins();
        let idx = all
            .iter()
            .position(|t| t.name.eq_ignore_ascii_case(name))
            .map_or(0, |i| (i + 1) % all.len());
        all.into_iter().nth(idx).unwrap_or_default()
    }

    /// Classic btop-inspired dark theme.
    #[must_use]
    pub fn btop_default() -> Self {
        Self {
            name: "btop-default".to_owned(),
            bg: ThemeColor::new(0x11, 0x11, 0x16),
            fg: ThemeColor::new(0xee, 0xee, 0xee),
            border: ThemeColor::new(0x4c, 0x56, 0x6a),
            title: ThemeColor::new(0x88, 0xc0, 0xd0),
            title_accent: ThemeColor::new(0xeb, 0xcb, 0x8b),
            muted: ThemeColor::new(0x7f, 0x84, 0x9c),
            status_up: ThemeColor::new(0x50, 0xfa, 0x7b),
            status_stale: ThemeColor::new(0xf1, 0xfa, 0x8c),
            status_down: ThemeColor::new(0xff, 0x55, 0x55),
            cpu_line: ThemeColor::new(0x56, 0xb6, 0xc2),
            cpu_user: ThemeColor::new(0x61, 0xaf, 0xef),
            cpu_nice: ThemeColor::new(0x56, 0xb6, 0xc2),
            cpu_system: ThemeColor::new(0xe0, 0x6c, 0x75),
            cpu_iowait: ThemeColor::new(0xe5, 0xc0, 0x7b),
            cpu_irq: ThemeColor::new(0xc6, 0x78, 0xdd),
            cpu_steal: ThemeColor::new(0xd1, 0x9a, 0x66),
            mem_bar: ThemeColor::new(0x98, 0xc3, 0x79),
            swap_bar: ThemeColor::new(0xc6, 0x78, 0xdd),
            grad_low: ThemeColor::new(0x4e, 0xc9, 0x70),
            grad_mid: ThemeColor::new(0xe5, 0xc0, 0x7b),
            grad_high: ThemeColor::new(0xe0, 0x6c, 0x75),
        }
    }

    /// Nord color palette.
    #[must_use]
    pub fn nord() -> Self {
        Self {
            name: "nord".to_owned(),
            bg: ThemeColor::new(0x2e, 0x34, 0x40),
            fg: ThemeColor::new(0xec, 0xef, 0xf4),
            border: ThemeColor::new(0x4c, 0x56, 0x6a),
            title: ThemeColor::new(0x88, 0xc0, 0xd0),
            title_accent: ThemeColor::new(0x81, 0xa1, 0xc1),
            muted: ThemeColor::new(0x90, 0x99, 0xab),
            status_up: ThemeColor::new(0xa3, 0xbe, 0x8c),
            status_stale: ThemeColor::new(0xeb, 0xcb, 0x8b),
            status_down: ThemeColor::new(0xbf, 0x61, 0x6a),
            cpu_line: ThemeColor::new(0x88, 0xc0, 0xd0),
            cpu_user: ThemeColor::new(0x88, 0xc0, 0xd0),
            cpu_nice: ThemeColor::new(0x81, 0xa1, 0xc1),
            cpu_system: ThemeColor::new(0xbf, 0x61, 0x6a),
            cpu_iowait: ThemeColor::new(0xeb, 0xcb, 0x8b),
            cpu_irq: ThemeColor::new(0xb4, 0x8e, 0xad),
            cpu_steal: ThemeColor::new(0xd0, 0x87, 0x70),
            mem_bar: ThemeColor::new(0xa3, 0xbe, 0x8c),
            swap_bar: ThemeColor::new(0xb4, 0x8e, 0xad),
            grad_low: ThemeColor::new(0xa3, 0xbe, 0x8c),
            grad_mid: ThemeColor::new(0xeb, 0xcb, 0x8b),
            grad_high: ThemeColor::new(0xbf, 0x61, 0x6a),
        }
    }

    /// Gruvbox Dark color palette.
    #[must_use]
    pub fn gruvbox() -> Self {
        Self {
            name: "gruvbox".to_owned(),
            bg: ThemeColor::new(0x28, 0x28, 0x28),
            fg: ThemeColor::new(0xeb, 0xdb, 0xb2),
            border: ThemeColor::new(0x66, 0x5c, 0x54),
            title: ThemeColor::new(0xfe, 0x80, 0x19),
            title_accent: ThemeColor::new(0xfa, 0xbd, 0x2f),
            muted: ThemeColor::new(0x92, 0x83, 0x74),
            status_up: ThemeColor::new(0xb8, 0xbb, 0x26),
            status_stale: ThemeColor::new(0xfa, 0xbd, 0x2f),
            status_down: ThemeColor::new(0xfb, 0x49, 0x34),
            cpu_line: ThemeColor::new(0x83, 0xa5, 0x98),
            cpu_user: ThemeColor::new(0x83, 0xa5, 0x98),
            cpu_nice: ThemeColor::new(0x8e, 0xc0, 0x7c),
            cpu_system: ThemeColor::new(0xfb, 0x49, 0x34),
            cpu_iowait: ThemeColor::new(0xfa, 0xbd, 0x2f),
            cpu_irq: ThemeColor::new(0xd3, 0x86, 0x9b),
            cpu_steal: ThemeColor::new(0xfe, 0x80, 0x19),
            mem_bar: ThemeColor::new(0xb8, 0xbb, 0x26),
            swap_bar: ThemeColor::new(0xd3, 0x86, 0x9b),
            grad_low: ThemeColor::new(0xb8, 0xbb, 0x26),
            grad_mid: ThemeColor::new(0xfa, 0xbd, 0x2f),
            grad_high: ThemeColor::new(0xfb, 0x49, 0x34),
        }
    }

    /// Dracula color palette.
    #[must_use]
    pub fn dracula() -> Self {
        Self {
            name: "dracula".to_owned(),
            bg: ThemeColor::new(0x28, 0x2a, 0x36),
            fg: ThemeColor::new(0xf8, 0xf8, 0xf2),
            border: ThemeColor::new(0x62, 0x72, 0xa4),
            title: ThemeColor::new(0xbd, 0x93, 0xf9),
            title_accent: ThemeColor::new(0xff, 0x79, 0xc6),
            muted: ThemeColor::new(0x62, 0x72, 0xa4),
            status_up: ThemeColor::new(0x50, 0xfa, 0x7b),
            status_stale: ThemeColor::new(0xf1, 0xfa, 0x8c),
            status_down: ThemeColor::new(0xff, 0x55, 0x55),
            cpu_line: ThemeColor::new(0x8b, 0xe9, 0xfd),
            cpu_user: ThemeColor::new(0x8b, 0xe9, 0xfd),
            cpu_nice: ThemeColor::new(0x50, 0xfa, 0x7b),
            cpu_system: ThemeColor::new(0xff, 0x55, 0x55),
            cpu_iowait: ThemeColor::new(0xf1, 0xfa, 0x8c),
            cpu_irq: ThemeColor::new(0xbd, 0x93, 0xf9),
            cpu_steal: ThemeColor::new(0xff, 0xb8, 0x6c),
            mem_bar: ThemeColor::new(0x50, 0xfa, 0x7b),
            swap_bar: ThemeColor::new(0xff, 0xb8, 0x6c),
            grad_low: ThemeColor::new(0x50, 0xfa, 0x7b),
            grad_mid: ThemeColor::new(0xf1, 0xfa, 0x8c),
            grad_high: ThemeColor::new(0xff, 0x55, 0x55),
        }
    }

    /// Catppuccin Mocha color palette.
    #[must_use]
    pub fn catppuccin_mocha() -> Self {
        Self {
            name: "catppuccin-mocha".to_owned(),
            bg: ThemeColor::new(0x1e, 0x1e, 0x2e),
            fg: ThemeColor::new(0xcd, 0xd6, 0xf4),
            border: ThemeColor::new(0x58, 0x5b, 0x70),
            title: ThemeColor::new(0x89, 0xb4, 0xfa),
            title_accent: ThemeColor::new(0xcb, 0xa6, 0xf7),
            muted: ThemeColor::new(0x7f, 0x84, 0x9c),
            status_up: ThemeColor::new(0xa6, 0xe3, 0xa1),
            status_stale: ThemeColor::new(0xf9, 0xe2, 0xaf),
            status_down: ThemeColor::new(0xf3, 0x8b, 0xa8),
            cpu_line: ThemeColor::new(0x89, 0xdc, 0xeb),
            cpu_user: ThemeColor::new(0x89, 0xb4, 0xfa),
            cpu_nice: ThemeColor::new(0x94, 0xe2, 0xd5),
            cpu_system: ThemeColor::new(0xf3, 0x8b, 0xa8),
            cpu_iowait: ThemeColor::new(0xf9, 0xe2, 0xaf),
            cpu_irq: ThemeColor::new(0xcb, 0xa6, 0xf7),
            cpu_steal: ThemeColor::new(0xfa, 0xb3, 0x87),
            mem_bar: ThemeColor::new(0xa6, 0xe3, 0xa1),
            swap_bar: ThemeColor::new(0xfa, 0xb3, 0x87),
            grad_low: ThemeColor::new(0xa6, 0xe3, 0xa1),
            grad_mid: ThemeColor::new(0xf9, 0xe2, 0xaf),
            grad_high: ThemeColor::new(0xf3, 0x8b, 0xa8),
        }
    }
}

/// Okabe-Ito colorblind-safe palette for distinguishing nodes in config order.
///
/// Uses high-contrast colors suited for dark terminal backgrounds.
pub const OKABE_ITO_PALETTE: [ThemeColor; 8] = [
    ThemeColor::new(0xE6, 0x9F, 0x00), // Orange
    ThemeColor::new(0x56, 0xB4, 0xE9), // Sky Blue
    ThemeColor::new(0x00, 0x9E, 0x73), // Bluish Green
    ThemeColor::new(0xF0, 0xE4, 0x42), // Yellow
    ThemeColor::new(0x00, 0x72, 0xB2), // Blue
    ThemeColor::new(0xD5, 0x5E, 0x00), // Vermilion
    ThemeColor::new(0xCC, 0x79, 0xA7), // Reddish Purple
    ThemeColor::new(0x99, 0x99, 0x99), // Grey
];

/// Returns `true` when `COLORTERM` indicates 24-bit truecolor support.
#[must_use]
pub fn supports_truecolor() -> bool {
    let val = std::env::var("COLORTERM").ok();
    supports_truecolor_from(val.as_deref())
}

/// Pure helper checking whether a `COLORTERM` value indicates truecolor (`truecolor` or `24bit`).
#[must_use]
pub fn supports_truecolor_from(colorterm: Option<&str>) -> bool {
    colorterm.is_some_and(|v| {
        let lower = v.to_ascii_lowercase();
        lower.contains("truecolor") || lower.contains("24bit")
    })
}

/// Returns the [`ThemeColor`] from [`OKABE_ITO_PALETTE`] for `node_index` (wrapping around).
#[must_use]
pub const fn okabe_ito_theme_color(node_index: usize) -> ThemeColor {
    OKABE_ITO_PALETTE[node_index % OKABE_ITO_PALETTE.len()]
}

/// Returns the ratatui [`Color`] from [`OKABE_ITO_PALETTE`] for `node_index`,
/// using 24-bit RGB when `truecolor` is `true` or xterm 256-color fallback otherwise.
#[must_use]
pub fn okabe_ito_color(node_index: usize, truecolor: bool) -> Color {
    okabe_ito_theme_color(node_index).to_terminal_color(truecolor)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn lerp_channel(a: u8, b: u8, t: f64) -> u8 {
    let fa = f64::from(a);
    let fb = f64::from(b);
    (fa + (fb - fa) * t).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use ratatui::style::Color;

    use super::{
        okabe_ito_color, okabe_ito_theme_color, supports_truecolor_from, ThemeColor,
        OKABE_ITO_PALETTE,
    };

    #[test]
    fn from_hex_rejects_non_hex_ascii_such_as_signs() {
        for invalid in [
            "#+1+2+3", "#-1-2-3", "# 1 2 3", "#zzzzzz", "112233", "#12345",
        ] {
            assert!(
                ThemeColor::from_hex(invalid).is_err(),
                "expected {invalid:?} to be rejected"
            );
        }
        assert_eq!(
            ThemeColor::from_hex("#1a2B3c").unwrap(),
            ThemeColor::new(0x1a, 0x2b, 0x3c)
        );
    }

    #[test]
    fn truecolor_detection_and_256_fallback() {
        assert!(supports_truecolor_from(Some("truecolor")));
        assert!(supports_truecolor_from(Some("24bit")));
        assert!(supports_truecolor_from(Some("TrueColor")));
        assert!(!supports_truecolor_from(Some("xterm-256color")));
        assert!(!supports_truecolor_from(None));

        let c0 = okabe_ito_color(0, true);
        assert_eq!(c0, OKABE_ITO_PALETTE[0].to_color());

        let c0_256 = okabe_ito_color(0, false);
        assert!(matches!(c0_256, Color::Indexed(16..=231)));

        // Wrapping beyond palette length
        assert_eq!(
            okabe_ito_theme_color(OKABE_ITO_PALETTE.len()),
            OKABE_ITO_PALETTE[0]
        );
    }
}

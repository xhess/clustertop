//! Terminal UI widgets, theming engine, and state for `clustertop`.

pub mod app;
pub mod cpu_chart;
pub mod theme;
pub mod view;

pub use app::{run_tui, CpuViewMode, NodeView, TuiState, DEFAULT_HISTORY_CAP};
pub use cpu_chart::{estimate_chart_width, CpuChartWidget, CpuSeries};
pub use theme::{
    okabe_ito_color, okabe_ito_theme_color, supports_truecolor, supports_truecolor_from, Theme,
    ThemeColor, OKABE_ITO_PALETTE,
};
pub use view::render;

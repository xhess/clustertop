//! Terminal UI widgets, theming engine, and state for `clustertop`.

pub mod app;
pub mod cpu_chart;
pub mod net_chart;
pub mod theme;
pub mod view;

pub use app::{run_tui, CpuViewMode, NodeView, ProcSort, TuiState, DEFAULT_HISTORY_CAP};
pub use cpu_chart::{estimate_chart_width, CpuChartWidget, CpuSeries};
pub use net_chart::{aggregate_net_stats, NetAggregate, NetChartWidget};
pub use theme::{
    okabe_ito_color, okabe_ito_theme_color, supports_truecolor, supports_truecolor_from, Theme,
    ThemeColor, OKABE_ITO_PALETTE,
};
pub use view::{is_whole_disk, render};

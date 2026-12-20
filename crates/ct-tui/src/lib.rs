//! Terminal UI widgets, theming engine, and state for `clustertop`.

pub mod app;
pub mod config_ui;
pub mod cpu_chart;
pub mod net_chart;
pub mod theme;
pub mod ui_kit;
pub mod view;

pub use app::{
    run_tui, CgroupGroup, CgroupKindFilter, CgroupSort, CpuViewMode, NetViewMode, NodeView,
    ProcSort, SidePaneMode, TuiState, ViewStateSnapshot, CGROUP_SPARKLINE_CAP, DEFAULT_HISTORY_CAP,
};
pub use config_ui::{
    AddNodeModalState, ConfigAction, ConfigFeedback, ConfigModal, ConfigNodeEntry, ConfigSnapshot,
    ConfigTier, ConfigUiState, EditGlobalField, EditGlobalFormState, EditNodeField,
    EditNodeFormState, SshSuggestionItem,
};
pub use cpu_chart::{
    estimate_chart_width, CpuChartWidget, CpuModeChartWidget, CpuSeries, NormalizedCpuLayout,
};
pub use net_chart::{
    aggregate_net_stats, NetAggregate, NetChartWidget, NetSeries, PerNodeNetChartWidget,
    PerNodeNetLayout, PerNodeNetMode,
};
pub use theme::{
    okabe_ito_color, okabe_ito_theme_color, supports_truecolor, supports_truecolor_from, Theme,
    ThemeColor, OKABE_ITO_PALETTE,
};
pub use view::{is_whole_disk, render};

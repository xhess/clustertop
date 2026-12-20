//! Application state and terminal event loop for the multi-node TUI.

use std::borrow::Borrow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::{self, Stdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::Duration;

use crossterm::cursor::Show;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ct_proto::{
    AgentRelease, CgroupId, CgroupSample, FallbackReason, NodeEvent, NodeId, NodeSample, NodeState,
    ProcessSample, Tier,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Position, Rect};
use ratatui::style::Color;
use ratatui::Terminal;
use tokio::sync::{mpsc, watch};

/// Borrowable key view for zero-clone lookups into `HashMap<(NodeId, CgroupId), _>`.
pub(crate) trait CgroupKey {
    fn as_pair(&self) -> (&NodeId, &CgroupId);
}

impl CgroupKey for (NodeId, CgroupId) {
    fn as_pair(&self) -> (&NodeId, &CgroupId) {
        (&self.0, &self.1)
    }
}

impl CgroupKey for (&NodeId, &CgroupId) {
    fn as_pair(&self) -> (&NodeId, &CgroupId) {
        *self
    }
}

impl<'a> Borrow<dyn CgroupKey + 'a> for (NodeId, CgroupId) {
    fn borrow(&self) -> &(dyn CgroupKey + 'a) {
        self
    }
}

impl Hash for dyn CgroupKey + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_pair().hash(state);
    }
}

impl PartialEq for dyn CgroupKey + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.as_pair() == other.as_pair()
    }
}

impl Eq for dyn CgroupKey + '_ {}

use crate::config_ui::{
    format_duration_secs, parse_duration_secs, AddNodeModalState, ConfigAction, ConfigFeedback,
    ConfigFocus, ConfigModal, ConfigNodeEntry, ConfigSnapshot, ConfigTier, ConfigUiState,
    EditNodeField, EditNodeFormState, MAX_INTERVAL_SECS, MIN_INTERVAL_SECS,
};
use crate::cpu_chart::estimate_chart_width;
use crate::theme::{okabe_ito_color, supports_truecolor, Theme, ThemeColor};
use crate::view::render;

/// Default number of samples retained per node in the ring buffer.
pub const DEFAULT_HISTORY_CAP: usize = 240;

/// Number of CPU% samples retained per cgroup for the sparkline column.
pub const CGROUP_SPARKLINE_CAP: usize = 24;

/// Fast UI refresh interval used during initial startup and connection-state transitions.
const FRAME_INTERVAL: Duration = Duration::from_millis(100);
/// Minimum steady-state display cadence (5 Hz) for metric-driven redraws.
const MIN_DISPLAY_CADENCE: Duration = Duration::from_millis(200);
/// Maximum steady-state display cadence (0.2 Hz) for metric-driven redraws.
const MAX_DISPLAY_CADENCE: Duration = Duration::from_secs(5);
/// Fallback sampling interval when no finite positive interval is configured.
const DEFAULT_DISPLAY_CADENCE: Duration = Duration::from_secs(2);

/// Display mode for the multi-node CPU braille chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CpuViewMode {
    /// Stack all nodes in config order; Y-axis scales to total cores (`Σ cores`).
    #[default]
    StackedCores,
    /// Render one `0..=100%` horizontal stripe per node.
    NormalizedPerNode,
}

impl CpuViewMode {
    /// Toggles between [`CpuViewMode::StackedCores`] and [`CpuViewMode::NormalizedPerNode`].
    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            Self::StackedCores => Self::NormalizedPerNode,
            Self::NormalizedPerNode => Self::StackedCores,
        }
    }

    /// Short human-readable label for the mode.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::StackedCores => "stacked",
            Self::NormalizedPerNode => "normalized",
        }
    }
}

/// Display mode for the multi-node Network braille chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetViewMode {
    /// Sum TX and RX across all visible nodes into one mirrored graph.
    #[default]
    Sum,
    /// Render one horizontal braille stripe per visible node.
    PerNode,
}

impl NetViewMode {
    /// Toggles between [`NetViewMode::Sum`] and [`NetViewMode::PerNode`].
    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            Self::Sum => Self::PerNode,
            Self::PerNode => Self::Sum,
        }
    }

    /// Short human-readable label for the mode.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sum => "sum",
            Self::PerNode => "per-node",
        }
    }
}

/// Sort column for the merged process table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProcSort {
    /// Sort by CPU percentage.
    #[default]
    Cpu,
    /// Sort by resident memory bytes.
    Mem,
    /// Sort by process ID.
    Pid,
    /// Sort by node identifier.
    Node,
    /// Sort by command string.
    Command,
}

impl ProcSort {
    /// Cycles to the next process sort column.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::Cpu => Self::Mem,
            Self::Mem => Self::Pid,
            Self::Pid => Self::Node,
            Self::Node => Self::Command,
            Self::Command => Self::Cpu,
        }
    }

    /// Short human-readable label for the sort column.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Mem => "mem",
            Self::Pid => "pid",
            Self::Node => "node",
            Self::Command => "cmd",
        }
    }
}

/// Optional side pane displayed to the right of the CPU chart on Overview and node tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidePaneMode {
    /// Side pane disabled (full-width CPU chart).
    #[default]
    Off,
    /// Compact live process table on the right of the CPU chart.
    Processes,
    /// Compact live container/cgroup table on the right of the CPU chart.
    Containers,
}

impl SidePaneMode {
    /// Cycles `Off -> Processes -> Containers -> Off`.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::Off => Self::Processes,
            Self::Processes => Self::Containers,
            Self::Containers => Self::Off,
        }
    }

    /// Short human-readable label for the side pane mode.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Processes => "procs",
            Self::Containers => "containers",
        }
    }
}

/// Kind filter for the Containers view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CgroupKindFilter {
    /// Show all classified cgroup kinds.
    #[default]
    All,
    /// Incus / LXC containers ([`ct_proto::CgroupKind::IncusLxc`]).
    IncusLxc,
    /// Docker containers ([`ct_proto::CgroupKind::Docker`]).
    Docker,
    /// Podman containers ([`ct_proto::CgroupKind::Podman`]).
    Podman,
    /// `systemd-nspawn` containers ([`ct_proto::CgroupKind::Nspawn`]).
    Nspawn,
    /// Kubernetes pods ([`ct_proto::CgroupKind::Kubernetes`]).
    Kubernetes,
    /// Systemd service units ([`ct_proto::CgroupKind::SystemdUnit`]).
    SystemdUnit,
    /// Systemd per-user slices ([`ct_proto::CgroupKind::SystemdUser`]).
    SystemdUser,
}

impl CgroupKindFilter {
    /// Cycles through all container kind filters and back to [`CgroupKindFilter::All`].
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::All => Self::IncusLxc,
            Self::IncusLxc => Self::Docker,
            Self::Docker => Self::Podman,
            Self::Podman => Self::Nspawn,
            Self::Nspawn => Self::Kubernetes,
            Self::Kubernetes => Self::SystemdUnit,
            Self::SystemdUnit => Self::SystemdUser,
            Self::SystemdUser => Self::All,
        }
    }

    /// Returns `true` when `kind` passes this filter.
    #[must_use]
    pub const fn matches(self, kind: ct_proto::CgroupKind) -> bool {
        match self {
            Self::All => true,
            Self::IncusLxc => matches!(kind, ct_proto::CgroupKind::IncusLxc),
            Self::Docker => matches!(kind, ct_proto::CgroupKind::Docker),
            Self::Podman => matches!(kind, ct_proto::CgroupKind::Podman),
            Self::Nspawn => matches!(kind, ct_proto::CgroupKind::Nspawn),
            Self::Kubernetes => matches!(kind, ct_proto::CgroupKind::Kubernetes),
            Self::SystemdUnit => matches!(kind, ct_proto::CgroupKind::SystemdUnit),
            Self::SystemdUser => matches!(kind, ct_proto::CgroupKind::SystemdUser),
        }
    }

    /// Short human-readable label for the kind filter.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::IncusLxc => "incus",
            Self::Docker => "docker",
            Self::Podman => "podman",
            Self::Nspawn => "nspawn",
            Self::Kubernetes => "k8s",
            Self::SystemdUnit => "unit",
            Self::SystemdUser => "user",
        }
    }
}

/// Grouping mode for the Containers tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CgroupGroup {
    /// Flat list across all nodes and kinds.
    #[default]
    None,
    /// Container runtimes grouped by runtime kind (`Incus`, `Docker`, `Podman`, `nspawn`, `k8s`).
    Container,
    /// Systemd service units (`*.service`).
    Unit,
    /// Systemd per-user slices (`user@<uid>.service`) and their rootless containers.
    User,
    /// All classified cgroups grouped under per-node headers.
    Node,
}

impl CgroupGroup {
    /// Cycles to the next cgroup grouping mode.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::None => Self::Container,
            Self::Container => Self::Unit,
            Self::Unit => Self::User,
            Self::User => Self::Node,
            Self::Node => Self::None,
        }
    }

    /// Short human-readable label for the grouping mode.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Container => "container",
            Self::Unit => "unit",
            Self::User => "user",
            Self::Node => "node",
        }
    }
}

/// Sort column for the Containers tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CgroupSort {
    /// Sort by CPU utilization percentage.
    #[default]
    Cpu,
    /// Sort by current memory usage in bytes.
    Mem,
    /// Sort by combined block I/O throughput (`read + write`).
    Io,
    /// Sort by combined network throughput (`rx + tx`).
    Net,
    /// Sort by current PID count.
    Pids,
    /// Sort by container/unit display name.
    Name,
    /// Sort by cgroup/runtime kind label.
    Kind,
    /// Sort by node identifier.
    Node,
}

impl CgroupSort {
    /// Cycles to the next container sort column.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::Cpu => Self::Mem,
            Self::Mem => Self::Io,
            Self::Io => Self::Net,
            Self::Net => Self::Pids,
            Self::Pids => Self::Name,
            Self::Name => Self::Kind,
            Self::Kind => Self::Node,
            Self::Node => Self::Cpu,
        }
    }

    /// Short human-readable label for the sort column.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Mem => "mem",
            Self::Io => "io",
            Self::Net => "net",
            Self::Pids => "pids",
            Self::Name => "name",
            Self::Kind => "kind",
            Self::Node => "node",
        }
    }
}

/// Per-node state, latest sample, and live ring buffer.
#[derive(Debug, Clone)]
pub struct NodeView {
    /// Current connection/health state of the node.
    pub state: NodeState,
    /// Most recent computed metric sample, if any.
    pub latest: Option<NodeSample>,
    /// Ring buffer of recent samples (oldest first), bounded by `TuiState::history_cap`.
    pub history: VecDeque<NodeSample>,
    /// Latest on-demand process snapshot for this node (empty when process table is hidden).
    pub processes: Vec<ProcessSample>,
    /// Latest on-demand cgroup/container snapshot for this node (empty when Containers tab is hidden).
    pub cgroups: Vec<CgroupSample>,
    /// Processes the latest scan left out of `processes`.
    pub processes_omitted: usize,
    /// Cgroups the latest scan left out of `cgroups`.
    pub cgroups_omitted: usize,
    /// Cgroups in `cgroups` whose rates are unknown (no previous values).
    pub cgroups_no_rates: HashSet<CgroupId>,
    /// Reason an agent tier fell back to Tier 0 (e.g. protocol version mismatch).
    pub tier_fallback: Option<FallbackReason>,
    /// Agent of the current connection; `None` on Tier 0 and while not connected.
    pub agent: Option<AgentRelease>,
}

impl NodeView {
    /// Creates a new [`NodeView`] in [`NodeState::Connecting`] with capacity `cap`.
    #[must_use]
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            state: NodeState::Connecting,
            latest: None,
            history: VecDeque::with_capacity(cap),
            processes: Vec::new(),
            cgroups: Vec::new(),
            processes_omitted: 0,
            cgroups_omitted: 0,
            cgroups_no_rates: HashSet::new(),
            tier_fallback: None,
            agent: None,
        }
    }

    /// Pushes a new sample into the ring buffer, evicting the oldest if at `cap`.
    pub fn push_sample(&mut self, sample: NodeSample, cap: usize) {
        if cap == 0 {
            self.history.clear();
        } else {
            while self.history.len() >= cap {
                self.history.pop_front();
            }
            self.history.push_back(sample.clone());
        }
        self.latest = Some(sample);
    }

    /// Trims the ring buffer to hold at most `cap` most recent samples.
    pub fn resize_history(&mut self, cap: usize) {
        if cap == 0 {
            self.history.clear();
            return;
        }
        while self.history.len() > cap {
            self.history.pop_front();
        }
    }
}

/// Snapshot of toggleable TUI view/layout preferences persisted under `[view]`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors independent boolean view toggles in TuiState"
)]
pub struct ViewStateSnapshot {
    /// Active CPU chart display mode (`stacked` or `normalized`).
    pub cpu_mode: CpuViewMode,
    /// Active Network chart display mode (`sum` or `per-node`).
    pub net_mode: NetViewMode,
    /// Optional side pane next to the CPU chart (`off`, `processes`, or `containers`).
    pub side_pane: SidePaneMode,
    /// Whether the full merged process table is shown.
    pub show_processes: bool,
    /// Optional per-node process row limit (`Some(1 | 2 | 3 | 5 | ...)`).
    pub proc_per_node_limit: Option<usize>,
    /// Whether process executable paths are shortened to basenames.
    pub proc_basename: bool,
    /// Active process table sort column.
    pub proc_sort: ProcSort,
    /// Whether process sorting is descending.
    pub proc_sort_desc: bool,
    /// Whether per-node `ppid` tree indentation is enabled.
    pub proc_tree: bool,
    /// Whether kernel threads are shown in process tree mode.
    pub proc_show_kthreads: bool,
    /// Active grouping mode for the Containers tab.
    pub cgroup_group: CgroupGroup,
    /// Active kind filter for the Containers tab and side pane.
    pub cgroup_kind_filter: CgroupKindFilter,
    /// Active sort column for the Containers tab.
    pub cgroup_sort: CgroupSort,
    /// Whether container sorting is descending.
    pub cgroup_sort_desc: bool,
}

impl Default for ViewStateSnapshot {
    fn default() -> Self {
        Self {
            cpu_mode: CpuViewMode::default(),
            net_mode: NetViewMode::default(),
            side_pane: SidePaneMode::default(),
            show_processes: false,
            proc_per_node_limit: None,
            proc_basename: false,
            proc_sort: ProcSort::default(),
            proc_sort_desc: true,
            proc_tree: false,
            proc_show_kthreads: false,
            cgroup_group: CgroupGroup::default(),
            cgroup_kind_filter: CgroupKindFilter::default(),
            cgroup_sort: CgroupSort::default(),
            cgroup_sort_desc: true,
        }
    }
}

enum LeftClickTarget {
    Tab(usize),
    CpuModeToggle,
    NetModeToggle,
    ProcHeader(ProcSort),
    CgroupHeader(CgroupSort),
    ProcRow(NodeId, u32),
    CgroupRow(usize, NodeId, CgroupId),
    ConfigGlobalInterval,
    ConfigGlobalTheme,
    ConfigNodeRow(usize),
}

/// Hit-test regions populated during rendering for mouse interaction.
#[derive(Debug, Clone, Default)]
pub(crate) struct HitMap {
    pub(crate) tabs: Vec<(Rect, usize)>,
    pub(crate) cpu_mode_toggle: Option<Rect>,
    pub(crate) cpu_area: Option<Rect>,
    pub(crate) cpu_max_scroll: usize,
    pub(crate) net_mode_toggle: Option<Rect>,
    pub(crate) net_area: Option<Rect>,
    pub(crate) net_max_scroll: usize,
    pub(crate) proc_headers: Vec<(Rect, ProcSort)>,
    pub(crate) proc_area: Option<Rect>,
    pub(crate) proc_max_scroll: usize,
    pub(crate) proc_rows: Vec<(Rect, NodeId, u32)>,
    pub(crate) cgroup_headers: Vec<(Rect, CgroupSort)>,
    pub(crate) cgroup_area: Option<Rect>,
    pub(crate) cgroup_rows: Vec<(Rect, usize, NodeId, CgroupId)>,
    pub(crate) node_rows: Vec<(Rect, usize)>,
    pub(crate) config_global_interval: Option<Rect>,
    pub(crate) config_global_theme: Option<Rect>,
    pub(crate) config_node_rows: Vec<(Rect, usize)>,
}

impl HitMap {
    pub(crate) fn clear(&mut self) {
        self.tabs.clear();
        self.cpu_mode_toggle = None;
        self.cpu_area = None;
        self.cpu_max_scroll = 0;
        self.net_mode_toggle = None;
        self.net_area = None;
        self.net_max_scroll = 0;
        self.proc_headers.clear();
        self.proc_area = None;
        self.proc_max_scroll = 0;
        self.proc_rows.clear();
        self.cgroup_headers.clear();
        self.cgroup_area = None;
        self.cgroup_rows.clear();
        self.node_rows.clear();
        self.config_global_interval = None;
        self.config_global_theme = None;
        self.config_node_rows.clear();
    }
}

/// Multi-node TUI application state.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct TuiState {
    /// Nodes in config/CLI order.
    pub node_order: Vec<NodeId>,
    /// Per-node view state keyed by [`NodeId`].
    pub nodes: HashMap<NodeId, NodeView>,
    /// Last applied SSH host/target per [`NodeId`] to detect host edits.
    node_hosts: HashMap<NodeId, String>,
    /// Optional per-node `#rrggbb` color overrides keyed by [`NodeId`].
    pub node_colors: HashMap<NodeId, ThemeColor>,
    /// Active CPU chart display mode.
    pub cpu_mode: CpuViewMode,
    /// Active Network chart display mode.
    pub net_mode: NetViewMode,
    /// Maximum number of samples stored in each node's ring buffer (`chart_width * 2`).
    pub history_cap: usize,
    /// Active color theme.
    pub theme: Theme,
    /// Available themes for `t` cycling (built-ins + custom themes).
    themes: Vec<Theme>,
    /// Whether the terminal supports 24-bit truecolor (`COLORTERM`).
    pub truecolor: bool,
    /// Active tab index (`0` = `All`, `1..=node_order.len()` = per-node tab, `node_order.len() + 1` = `Containers`).
    pub active_tab: usize,
    /// Whether the centered help overlay is currently visible.
    pub show_help: bool,
    /// Whether the merged process table is currently visible (drives on-demand scan).
    pub show_processes: bool,
    /// Optional side pane displayed next to the CPU chart on Overview and node tabs.
    pub side_pane: SidePaneMode,
    /// Active sort column for the process table.
    pub proc_sort: ProcSort,
    /// Whether process sorting is descending (`true`) or ascending (`false`).
    pub proc_sort_desc: bool,
    /// Optional per-node limit (`Some(1 | 2 | 3 | 5)`) for the process table.
    pub proc_per_node_limit: Option<usize>,
    /// Whether executable paths (`argv[0]`) are shortened to their basename.
    pub proc_basename: bool,
    /// Case-insensitive filter string for the process table.
    pub proc_filter: String,
    /// Whether `/` filter input mode is currently active for processes.
    pub proc_filter_active: bool,
    /// Whether per-node `ppid` tree indentation (`T`) is enabled.
    pub proc_tree: bool,
    /// Whether kernel threads are shown in tree mode (`x`); hidden by default.
    pub proc_show_kthreads: bool,
    /// Optional drill-down cgroup filter `(node, cgroup_id)` for the process table.
    pub proc_cgroup_filter: Option<(NodeId, CgroupId)>,
    /// Currently selected process `(node, pid)` in the process table, if any.
    pub proc_selected: Option<(NodeId, u32)>,
    /// Vertical scroll offset (in rows) for the process table.
    pub proc_scroll: usize,
    /// Vertical scroll offset (in nodes) for `Net [per-node]` when overflowing.
    ///
    /// Clamped on render and reset to `0` when all nodes fit or when toggling net mode.
    pub net_scroll: usize,
    /// Vertical scroll offset (in nodes) for `CPU [normalized]` when overflowing.
    ///
    /// Clamped on render and reset to `0` when all nodes fit or when toggling CPU mode.
    pub cpu_scroll: usize,
    /// Hit-test regions populated during the latest render pass.
    pub(crate) hit_map: RefCell<HitMap>,
    /// Bounded CPU% sparkline history per `(NodeId, CgroupId)` on the Containers tab.
    pub cgroup_history: HashMap<(NodeId, CgroupId), VecDeque<f64>>,
    /// Active grouping mode for the Containers tab.
    pub cgroup_group: CgroupGroup,
    /// Active kind filter for the Containers tab and Containers side pane.
    pub cgroup_kind_filter: CgroupKindFilter,
    /// Active sort column for the Containers tab.
    pub cgroup_sort: CgroupSort,
    /// Whether container sorting is descending (`true`) or ascending (`false`).
    pub cgroup_sort_desc: bool,
    /// Case-insensitive filter string for the Containers tab.
    pub cgroup_filter: String,
    /// Whether `/` filter input mode is currently active on the Containers tab.
    pub cgroup_filter_active: bool,
    /// Currently highlighted row index in the Containers table.
    pub cgroup_selected: usize,
    /// Identity of the selected container; the row index is re-resolved from this
    /// on every render/keypress so re-sorting keeps the same container selected.
    pub cgroup_selected_key: Option<(NodeId, CgroupId)>,
    /// Optional watch channel notifying the on-demand process scan manager.
    proc_visible_tx: Option<watch::Sender<bool>>,
    /// Optional watch channel notifying the on-demand cgroup scan manager.
    cgroup_visible_tx: Option<watch::Sender<bool>>,
    /// State for the Config tab (node list, suggestions, modals, status).
    pub config_ui: ConfigUiState,
    /// Optional channel emitting live `Apply` / `Save` config actions.
    config_action_tx: Option<mpsc::UnboundedSender<ConfigAction>>,
    /// Optional watch channel receiving `Save` status feedback.
    config_feedback_rx: Option<watch::Receiver<Option<ConfigFeedback>>>,
    /// Optional CLI `--interval` override active until the Config tab applies changes.
    cli_interval_override: Option<f64>,
    /// Set to `true` when the user requests exit (`q` or `Ctrl-C`).
    pub should_quit: bool,
    /// Displayed version string (defaults to `CARGO_PKG_VERSION`; overridable in tests).
    pub version: String,
}

impl TuiState {
    /// Creates a new [`TuiState`] for `nodes` (deduplicated, preserving order) in [`NodeState::Connecting`].
    #[must_use]
    pub fn new(nodes: Vec<NodeId>, theme: Theme) -> Self {
        let mut node_order = Vec::new();
        let mut node_map = HashMap::new();
        for id in nodes {
            if !node_map.contains_key(&id) {
                node_map.insert(id.clone(), NodeView::with_capacity(DEFAULT_HISTORY_CAP));
                node_order.push(id);
            }
        }
        let mut themes = Theme::all_builtins();
        if !themes
            .iter()
            .any(|t| t.name.eq_ignore_ascii_case(&theme.name))
        {
            themes.push(theme.clone());
        }
        let mut node_hosts = HashMap::new();
        for id in &node_order {
            node_hosts.insert(id.clone(), id.as_str().to_owned());
        }
        let initial_nodes: Vec<ConfigNodeEntry> = node_order
            .iter()
            .map(|id| ConfigNodeEntry {
                name: id.as_str().to_owned(),
                host: id.as_str().to_owned(),
                enabled: true,
                interval_secs: None,
                tier: ConfigTier::Auto,
                color: None,
            })
            .collect();
        let default_view = ViewStateSnapshot::default();
        let config_ui = ConfigUiState::new(
            ConfigSnapshot {
                interval_secs: 2.0,
                theme: Some(theme.name.clone()),
                palette: "okabe-ito".to_owned(),
                nodes: initial_nodes,
                view: default_view.clone(),
            },
            Vec::new(),
            0,
        );
        Self {
            node_order,
            nodes: node_map,
            node_hosts,
            node_colors: HashMap::new(),
            cpu_mode: default_view.cpu_mode,
            net_mode: default_view.net_mode,
            history_cap: DEFAULT_HISTORY_CAP,
            theme,
            themes,
            truecolor: supports_truecolor(),
            active_tab: 0,
            show_help: false,
            show_processes: default_view.show_processes,
            side_pane: default_view.side_pane,
            proc_sort: default_view.proc_sort,
            proc_sort_desc: default_view.proc_sort_desc,
            proc_per_node_limit: default_view.proc_per_node_limit,
            proc_basename: default_view.proc_basename,
            proc_filter: String::new(),
            proc_filter_active: false,
            proc_tree: default_view.proc_tree,
            proc_show_kthreads: default_view.proc_show_kthreads,
            proc_cgroup_filter: None,
            proc_selected: None,
            proc_scroll: 0,
            net_scroll: 0,
            cpu_scroll: 0,
            hit_map: RefCell::new(HitMap::default()),
            cgroup_history: HashMap::new(),
            cgroup_group: default_view.cgroup_group,
            cgroup_kind_filter: default_view.cgroup_kind_filter,
            cgroup_sort: default_view.cgroup_sort,
            cgroup_sort_desc: default_view.cgroup_sort_desc,
            cgroup_filter: String::new(),
            cgroup_filter_active: false,
            cgroup_selected: 0,
            cgroup_selected_key: None,
            proc_visible_tx: None,
            cgroup_visible_tx: None,
            config_ui,
            config_action_tx: None,
            config_feedback_rx: None,
            cli_interval_override: None,
            should_quit: false,
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }

    /// Sets per-node [`ThemeColor`] overrides (builder style).
    #[must_use]
    pub fn with_node_colors(mut self, colors: HashMap<NodeId, ThemeColor>) -> Self {
        self.set_node_colors(colors);
        self
    }

    /// Replaces per-node [`ThemeColor`] overrides.
    pub fn set_node_colors(&mut self, colors: HashMap<NodeId, ThemeColor>) {
        self.node_colors = colors;
    }

    /// Sets an initial CLI `--interval` override (builder style).
    #[must_use]
    pub fn with_cli_interval(mut self, interval_secs: Option<f64>) -> Self {
        self.cli_interval_override = interval_secs.filter(|s| s.is_finite() && *s > 0.0);
        self
    }

    /// Sets initial [`ConfigUiState`] for the Config tab (builder style).
    #[must_use]
    pub fn with_config_ui(mut self, config_ui: ConfigUiState) -> Self {
        self.node_hosts = config_ui
            .snapshot
            .nodes
            .iter()
            .filter(|n| n.enabled)
            .map(|n| (NodeId::from(n.name.as_str()), n.host.clone()))
            .collect();
        self.config_ui = config_ui;
        self
    }

    /// Returns a snapshot of the current toggleable view/layout settings.
    #[must_use]
    pub fn view_snapshot(&self) -> ViewStateSnapshot {
        ViewStateSnapshot {
            cpu_mode: self.cpu_mode,
            net_mode: self.net_mode,
            side_pane: self.side_pane,
            show_processes: self.show_processes,
            proc_per_node_limit: self.proc_per_node_limit,
            proc_basename: self.proc_basename,
            proc_sort: self.proc_sort,
            proc_sort_desc: self.proc_sort_desc,
            proc_tree: self.proc_tree,
            proc_show_kthreads: self.proc_show_kthreads,
            cgroup_group: self.cgroup_group,
            cgroup_kind_filter: self.cgroup_kind_filter,
            cgroup_sort: self.cgroup_sort,
            cgroup_sort_desc: self.cgroup_sort_desc,
        }
    }

    /// Applies a [`ViewStateSnapshot`] to this state (builder style).
    #[must_use]
    pub fn with_view_snapshot(mut self, view: ViewStateSnapshot) -> Self {
        self.set_view_snapshot(view);
        self
    }

    /// Applies a [`ViewStateSnapshot`] to this state and syncs scan visibility watches.
    pub fn set_view_snapshot(&mut self, view: ViewStateSnapshot) {
        self.cpu_mode = view.cpu_mode;
        self.net_mode = view.net_mode;
        self.side_pane = view.side_pane;
        self.show_processes = view.show_processes;
        self.proc_per_node_limit = view.proc_per_node_limit;
        self.proc_basename = view.proc_basename;
        self.proc_sort = view.proc_sort;
        self.proc_sort_desc = view.proc_sort_desc;
        self.proc_tree = view.proc_tree;
        self.proc_show_kthreads = view.proc_show_kthreads;
        self.cgroup_group = view.cgroup_group;
        self.cgroup_kind_filter = view.cgroup_kind_filter;
        self.cgroup_sort = view.cgroup_sort;
        self.cgroup_sort_desc = view.cgroup_sort_desc;
        self.config_ui.snapshot.view = view;
        self.sync_scan_visibility();
    }

    /// Synchronizes both process and cgroup scan visibility watch channels with current state.
    pub fn sync_scan_visibility(&mut self) {
        self.notify_proc_visibility();
        self.notify_cgroup_visibility();
    }

    /// Attaches an unbounded channel receiving [`ConfigAction`] events from the Config tab.
    pub fn set_config_action_tx(&mut self, tx: mpsc::UnboundedSender<ConfigAction>) {
        self.config_action_tx = Some(tx);
    }

    /// Drops the attached [`ConfigAction`] sender so the background config manager can exit cleanly.
    pub fn close_config_action_tx(&mut self) {
        self.config_action_tx = None;
    }

    /// Attaches a watch receiver delivering save/error feedback to the Config tab.
    pub fn set_config_feedback_rx(&mut self, rx: watch::Receiver<Option<ConfigFeedback>>) {
        self.config_feedback_rx = Some(rx);
    }

    /// Returns the terminal [`Color`] for `node` at `idx` in `node_order`,
    /// using the configured per-node [`ThemeColor`] override if set or falling
    /// back to [`okabe_ito_color`].
    #[must_use]
    pub fn node_color(&self, node: &NodeId, idx: usize) -> Color {
        self.node_colors.get(node).copied().map_or_else(
            || okabe_ito_color(idx, self.truecolor),
            |c| c.to_terminal_color(self.truecolor),
        )
    }

    /// Returns the terminal [`Color`] for the node at `idx` in `node_order`,
    /// falling back to [`okabe_ito_color`].
    #[must_use]
    pub fn node_color_by_index(&self, idx: usize) -> Color {
        self.node_order
            .get(idx)
            .and_then(|id| self.node_colors.get(id).copied())
            .map_or_else(
                || okabe_ito_color(idx, self.truecolor),
                |c| c.to_terminal_color(self.truecolor),
            )
    }

    /// Returns `true` when the active tab is `All` or a per-node tab.
    #[must_use]
    pub fn is_overview_or_node_tab(&self) -> bool {
        !self.is_containers_tab() && !self.is_config_tab()
    }

    fn proc_scan_needed(&self) -> bool {
        self.show_processes
            || (self.is_overview_or_node_tab() && self.side_pane == SidePaneMode::Processes)
    }

    fn cgroup_scan_needed(&self) -> bool {
        self.is_containers_tab()
            || (self.is_overview_or_node_tab()
                && !self.show_processes
                && self.side_pane == SidePaneMode::Containers)
    }

    fn notify_proc_visibility(&mut self) {
        let wanted = self.proc_scan_needed();
        if !wanted {
            self.proc_filter_active = false;
            for view in self.nodes.values_mut() {
                view.processes.clear();
                view.processes_omitted = 0;
            }
        }
        if let Some(tx) = &self.proc_visible_tx {
            tx.send_if_modified(|current| {
                if *current == wanted {
                    false
                } else {
                    *current = wanted;
                    true
                }
            });
        }
    }

    fn notify_cgroup_visibility(&mut self) {
        let wanted = self.cgroup_scan_needed();
        if !wanted {
            self.cgroup_filter_active = false;
            for view in self.nodes.values_mut() {
                view.cgroups.clear();
                view.cgroups_omitted = 0;
                view.cgroups_no_rates.clear();
            }
            self.cgroup_history.clear();
        }
        if let Some(tx) = &self.cgroup_visible_tx {
            tx.send_if_modified(|current| {
                if *current == wanted {
                    false
                } else {
                    *current = wanted;
                    true
                }
            });
        }
    }

    /// Attaches a `watch::Sender<bool>` notified whenever process scan visibility changes.
    pub fn set_proc_visible_tx(&mut self, tx: watch::Sender<bool>) {
        let _ = tx.send(self.proc_scan_needed());
        self.proc_visible_tx = Some(tx);
    }

    /// Attaches a `watch::Sender<bool>` notified whenever cgroup scan visibility changes.
    pub fn set_cgroup_visible_tx(&mut self, tx: watch::Sender<bool>) {
        let _ = tx.send(self.cgroup_scan_needed());
        self.cgroup_visible_tx = Some(tx);
    }

    /// Toggles process table visibility (`p`), clearing cached processes when hidden
    /// and notifying the on-demand scan manager.
    pub fn toggle_processes(&mut self) {
        self.show_processes = !self.show_processes;
        self.notify_proc_visibility();
        self.notify_cgroup_visibility();
    }

    /// Cycles the overview/node side pane (`Off -> Processes -> Containers -> Off`).
    pub fn cycle_side_pane(&mut self) {
        self.side_pane = self.side_pane.cycle();
        self.notify_proc_visibility();
        self.notify_cgroup_visibility();
    }

    /// Cycles the process table sort column (`s`).
    pub fn cycle_proc_sort(&mut self) {
        self.proc_sort = self.proc_sort.cycle();
        self.proc_scroll = 0;
    }

    /// Reverses the process table sort direction (`r`).
    pub fn reverse_proc_sort(&mut self) {
        self.proc_sort_desc = !self.proc_sort_desc;
        self.proc_scroll = 0;
    }

    /// Cycles the per-node process limit (`All -> 1 -> 2 -> 3 -> 5 -> All`) via `n`.
    pub fn cycle_proc_per_node_limit(&mut self) {
        self.proc_per_node_limit = match self.proc_per_node_limit {
            None => Some(1),
            Some(1) => Some(2),
            Some(2) => Some(3),
            Some(3) => Some(5),
            Some(_) => None,
        };
        self.proc_scroll = 0;
    }

    /// Toggles process command basename shortening (`b`).
    pub fn toggle_proc_basename(&mut self) {
        self.proc_basename = !self.proc_basename;
    }

    /// Toggles per-node `ppid` tree indentation (`T`).
    pub fn toggle_proc_tree(&mut self) {
        self.proc_tree = !self.proc_tree;
        self.proc_scroll = 0;
    }

    /// Toggles kernel-thread rows in the process tree (`x`).
    pub fn toggle_proc_kthreads(&mut self) {
        self.proc_show_kthreads = !self.proc_show_kthreads;
        self.proc_scroll = 0;
    }

    /// Currently selected container identity (test/inspection helper).
    #[doc(hidden)]
    #[must_use]
    pub fn selected_cgroup_target_for_test(&self) -> Option<(NodeId, CgroupId)> {
        crate::view::selected_cgroup_target(self)
    }

    /// Cycles the Containers tab grouping mode (`g`).
    pub fn cycle_cgroup_group(&mut self) {
        self.cgroup_group = self.cgroup_group.cycle();
        self.cgroup_selected = 0;
        self.cgroup_selected_key = None;
    }

    /// Cycles the Containers kind filter (`f`).
    pub fn cycle_cgroup_kind_filter(&mut self) {
        self.cgroup_kind_filter = self.cgroup_kind_filter.cycle();
        self.cgroup_selected = 0;
        self.cgroup_selected_key = None;
    }

    /// Cycles the Containers tab sort column (`s`).
    pub fn cycle_cgroup_sort(&mut self) {
        self.cgroup_sort = self.cgroup_sort.cycle();
    }

    /// Reverses the Containers tab sort direction (`r`).
    pub fn reverse_cgroup_sort(&mut self) {
        self.cgroup_sort_desc = !self.cgroup_sort_desc;
    }

    /// Tab index of the `Containers` tab (`node_order.len() + 1`).
    #[must_use]
    pub fn containers_tab_index(&self) -> usize {
        1 + self.node_order.len()
    }

    /// Returns `true` when the `Containers` tab is currently active.
    #[must_use]
    pub fn is_containers_tab(&self) -> bool {
        self.active_tab == self.containers_tab_index()
    }

    /// Tab index of the `Config` tab (`node_order.len() + 2`).
    #[must_use]
    pub fn config_tab_index(&self) -> usize {
        2 + self.node_order.len()
    }

    /// Returns `true` when the `Config` tab is currently active.
    #[must_use]
    pub fn is_config_tab(&self) -> bool {
        self.active_tab == self.config_tab_index()
    }

    /// Total number of tabs (`All` + one tab per node + `Containers` + `Config`).
    #[must_use]
    pub fn tab_count(&self) -> usize {
        3 + self.node_order.len()
    }

    /// Returns the active node and its [`NodeView`] when a per-node tab (`1..=node_order.len()`) is selected.
    #[must_use]
    pub fn active_node(&self) -> Option<(&NodeId, &NodeView)> {
        let idx = self.active_tab.checked_sub(1)?;
        let id = self.node_order.get(idx)?;
        self.nodes.get(id).map(|view| (id, view))
    }

    fn set_active_tab(&mut self, new_tab: usize) {
        let was_proc = self.proc_scan_needed();
        let was_cgroup = self.cgroup_scan_needed();
        self.active_tab = new_tab;
        self.proc_scroll = 0;
        self.proc_filter_active = false;
        self.cgroup_filter_active = false;
        self.config_ui.global_interval_input = None;
        self.config_ui.global_error = None;
        if was_proc != self.proc_scan_needed() {
            self.notify_proc_visibility();
        }
        if was_cgroup != self.cgroup_scan_needed() {
            self.notify_cgroup_visibility();
        }
    }

    /// Advances to the next tab, wrapping around to `All`.
    pub fn next_tab(&mut self) {
        let count = self.tab_count();
        self.set_active_tab((self.active_tab + 1) % count);
    }

    /// Moves to the previous tab, wrapping around to `Containers`.
    pub fn prev_tab(&mut self) {
        let count = self.tab_count();
        self.set_active_tab((self.active_tab + count - 1) % count);
    }

    /// Selects tab `index` (`0` = `All`, `1..=node_order.len()` = node tabs,
    /// `node_order.len() + 1` = `Containers`) if it is within range.
    pub fn select_tab(&mut self, index: usize) {
        if index < self.tab_count() {
            self.set_active_tab(index);
        }
    }

    /// Drills down from the currently selected cgroup on the `Containers` tab into the
    /// `Processes` panel on the `All` tab, filtered by `(NodeId, CgroupId)`.
    pub fn drill_down_selected_cgroup(&mut self) {
        let Some((node, cg_id)) = crate::view::selected_cgroup_target(self) else {
            return;
        };
        self.proc_cgroup_filter = Some((node, cg_id));
        self.set_active_tab(0);
        if !self.show_processes {
            self.toggle_processes();
        }
    }

    /// Toggles the centered help overlay.
    pub fn toggle_help(&mut self) {
        self.show_help = !self.show_help;
    }

    /// Returns the first node in config order and its [`NodeView`], if any.
    #[must_use]
    pub fn primary_node(&self) -> Option<(&NodeId, &NodeView)> {
        let id = self.node_order.first()?;
        self.nodes.get(id).map(|view| (id, view))
    }

    /// Applies an incoming [`NodeEvent`] to the matching node, if present.
    pub fn apply_event(&mut self, event: NodeEvent) {
        self.apply_event_dirty(event);
    }

    /// Returns `true` when `node` is shown on the currently active tab's dashboard/header.
    fn is_sample_visible(&self, node: &NodeId) -> bool {
        if self.active_tab == 0 {
            return true;
        }
        if let Some(active_idx) = self.active_tab.checked_sub(1) {
            if let Some(active_id) = self.node_order.get(active_idx) {
                return active_id == node;
            }
        }
        // Single-node mode displays the primary node's sample fields in the header on every tab.
        self.node_order.len() == 1 && self.node_order.first() == Some(node)
    }

    /// Returns `true` when `node`'s process list is currently visible.
    fn is_processes_visible(&self, node: &NodeId) -> bool {
        if !self.is_overview_or_node_tab() {
            return false;
        }
        if !self.show_processes && self.side_pane != SidePaneMode::Processes {
            return false;
        }
        if self.active_tab == 0 {
            return true;
        }
        self.active_tab
            .checked_sub(1)
            .and_then(|idx| self.node_order.get(idx))
            .is_some_and(|active_id| active_id == node)
    }

    /// Returns `true` when `node`'s cgroup/container list is currently visible.
    fn is_cgroups_visible(&self, node: &NodeId) -> bool {
        if self.is_containers_tab() {
            return true;
        }
        if self.is_overview_or_node_tab()
            && !self.show_processes
            && self.side_pane == SidePaneMode::Containers
        {
            if self.active_tab == 0 {
                return true;
            }
            return self
                .active_tab
                .checked_sub(1)
                .and_then(|idx| self.node_order.get(idx))
                .is_some_and(|active_id| active_id == node);
        }
        false
    }

    /// Returns the steady-state metric display cadence for synchronized UI snapshots,
    /// derived from the CLI override or the minimum active node interval in `config_ui.snapshot`
    /// and clamped to `200ms..=5s`.
    #[must_use]
    pub fn display_cadence(&self) -> Duration {
        if let Some(cli_secs) = self.cli_interval_override {
            return clamp_display_cadence_secs(cli_secs);
        }
        let global = self.config_ui.snapshot.interval_secs;
        let min_node = self
            .config_ui
            .snapshot
            .nodes
            .iter()
            .filter(|n| n.enabled)
            .map(|n| n.interval_secs.unwrap_or(global))
            .filter(|secs| secs.is_finite() && *secs > 0.0)
            .fold(f64::INFINITY, f64::min);
        let effective = if min_node.is_finite() {
            min_node
        } else {
            global
        };
        clamp_display_cadence_secs(effective)
    }

    /// Returns the configured chart time-bucket width in milliseconds for `visible_nodes`,
    /// derived from `cli_interval_override` or the minimum configured interval of matching
    /// enabled nodes in `config_ui.snapshot` (falling back to all enabled nodes / global
    /// `interval_secs`), rounded to ms and clamped to `100..=10_000`.
    #[must_use]
    pub fn chart_bucket_ms(&self, visible_nodes: &[&NodeId]) -> u64 {
        let secs = if let Some(cli_secs) = self.cli_interval_override {
            cli_secs
        } else {
            let global = self.config_ui.snapshot.interval_secs;
            let min_visible = self
                .config_ui
                .snapshot
                .nodes
                .iter()
                .filter(|n| n.enabled && visible_nodes.iter().any(|id| id.as_str() == n.name))
                .map(|n| n.interval_secs.unwrap_or(global))
                .filter(|s| s.is_finite() && *s > 0.0)
                .fold(f64::INFINITY, f64::min);
            if min_visible.is_finite() {
                min_visible
            } else {
                let min_any = self
                    .config_ui
                    .snapshot
                    .nodes
                    .iter()
                    .filter(|n| n.enabled)
                    .map(|n| n.interval_secs.unwrap_or(global))
                    .filter(|s| s.is_finite() && *s > 0.0)
                    .fold(f64::INFINITY, f64::min);
                if min_any.is_finite() {
                    min_any
                } else {
                    global
                }
            }
        };
        if !secs.is_finite() || secs <= 0.0 {
            return crate::net_chart::DEFAULT_BUCKET_MS;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let ms = (secs * 1000.0).round() as u64;
        ms.clamp(
            crate::net_chart::MIN_BUCKET_MS,
            crate::net_chart::MAX_BUCKET_MS,
        )
    }

    /// Returns `true` during initial startup while any node is still `Connecting`
    /// or `Up` without having delivered its first metric sample yet.
    #[must_use]
    pub fn is_startup_pending(&self) -> bool {
        self.node_order.iter().any(|id| {
            self.nodes.get(id).is_some_and(|view| {
                matches!(view.state, NodeState::Connecting)
                    || (matches!(view.state, NodeState::Up { .. }) && view.latest.is_none())
            })
        })
    }

    /// Applies an incoming [`NodeEvent`] and returns `true` if it affects the visible view.
    pub(crate) fn apply_event_dirty(&mut self, event: NodeEvent) -> bool {
        self.apply_event_with_impact(event).dirty
    }

    /// Applies an incoming [`NodeEvent`] and returns both visibility (`dirty`) and
    /// whether it represents a state/startup transition (`urgent`).
    pub(crate) fn apply_event_with_impact(&mut self, event: NodeEvent) -> EventImpact {
        match event {
            NodeEvent::StateChanged { node, state } => {
                let is_sample_vis = self.is_sample_visible(&node);
                let active_tab = self.active_tab;
                let single_node = self.node_order.len() == 1;
                let Some(view) = self.nodes.get_mut(&node) else {
                    return EventImpact::default();
                };
                let was_up = matches!(view.state, NodeState::Up { .. });
                let is_up = matches!(state, NodeState::Up { .. });
                let clear_fallback = matches!(state, NodeState::Up { tier } if tier != Tier::Tier0)
                    && view.tier_fallback.is_some();
                // An agent only describes the connection that announced it.
                let clear_agent = matches!(
                    state,
                    NodeState::Connecting
                        | NodeState::Down { .. }
                        | NodeState::Up { tier: Tier::Tier0 }
                ) && view.agent.is_some();
                let changed = view.state != state || clear_fallback || clear_agent;
                if clear_agent {
                    view.agent = None;
                }
                if clear_fallback {
                    view.tier_fallback = None;
                }
                view.state = state;
                let dirty =
                    changed && (active_tab == 0 || is_sample_vis || single_node || was_up != is_up);
                EventImpact {
                    dirty,
                    urgent: dirty,
                }
            }
            NodeEvent::Sample { node, sample } => {
                let visible = self.is_sample_visible(&node);
                if let Some(view) = self.nodes.get_mut(&node) {
                    let was_first = view.latest.is_none();
                    view.push_sample(sample, self.history_cap);
                    EventImpact {
                        dirty: visible,
                        urgent: visible && was_first,
                    }
                } else {
                    EventImpact::default()
                }
            }
            NodeEvent::Processes {
                node,
                processes,
                omitted,
            } => {
                let visible = self.is_processes_visible(&node);
                if let Some(view) = self.nodes.get_mut(&node) {
                    let initial_fill = view.processes.is_empty() && !processes.is_empty();
                    view.processes = processes;
                    view.processes_omitted = omitted;
                    EventImpact {
                        dirty: visible,
                        urgent: visible && initial_fill,
                    }
                } else {
                    EventImpact::default()
                }
            }
            NodeEvent::Cgroups {
                node,
                cgroups,
                omitted,
                no_rates,
            } => {
                if let Some(view) = self.nodes.get_mut(&node) {
                    view.cgroups_omitted = omitted;
                }
                self.apply_cgroups_event(&node, cgroups, &no_rates)
            }
            NodeEvent::AgentConnected { node, agent } => {
                self.apply_connection_info(&node, |view| {
                    let changed = view.agent.as_ref() != Some(&agent);
                    view.agent = Some(agent);
                    changed
                })
            }
            NodeEvent::TierFallback { node, reason } => self.apply_connection_info(&node, |view| {
                let changed = view.tier_fallback != reason;
                view.tier_fallback = reason;
                changed
            }),
        }
    }

    /// Stores a fact about a node's connection; `update` returns whether it changed.
    fn apply_connection_info(
        &mut self,
        node: &NodeId,
        update: impl FnOnce(&mut NodeView) -> bool,
    ) -> EventImpact {
        let shown =
            self.active_tab == 0 || self.is_sample_visible(node) || self.node_order.len() == 1;
        let Some(view) = self.nodes.get_mut(node) else {
            return EventImpact::default();
        };
        let dirty = update(view) && shown;
        EventImpact {
            dirty,
            urgent: dirty,
        }
    }

    fn apply_cgroups_event(
        &mut self,
        node: &NodeId,
        cgroups: Vec<CgroupSample>,
        no_rates: &[u32],
    ) -> EventImpact {
        let visible = self.is_cgroups_visible(node);
        let Some(view) = self.nodes.get_mut(node) else {
            return EventImpact::default();
        };
        let initial_fill = view.cgroups.is_empty() && !cgroups.is_empty();
        let active_ids: HashSet<&CgroupId> = cgroups.iter().map(|c| &c.id).collect();
        let flagged: HashSet<CgroupId> = no_rates
            .iter()
            .filter_map(|&idx| cgroups.get(idx as usize).map(|c| c.id.clone()))
            .collect();
        for cg in &cgroups {
            if flagged.contains(&cg.id) {
                continue;
            }
            let cpu = if cg.cpu_pct.is_finite() && cg.cpu_pct >= 0.0 {
                cg.cpu_pct
            } else {
                0.0
            };
            let key: (&NodeId, &CgroupId) = (node, &cg.id);
            let hist = if let Some(existing) = self.cgroup_history.get_mut(&key as &dyn CgroupKey) {
                existing
            } else {
                self.cgroup_history
                    .entry((node.clone(), cg.id.clone()))
                    .or_insert_with(|| VecDeque::with_capacity(CGROUP_SPARKLINE_CAP))
            };
            while hist.len() >= CGROUP_SPARKLINE_CAP {
                hist.pop_front();
            }
            hist.push_back(cpu);
        }
        self.cgroup_history
            .retain(|(n, id), _| n != node || (active_ids.contains(id) && !flagged.contains(id)));
        view.cgroups = cgroups;
        view.cgroups_no_rates = flagged;
        EventImpact {
            dirty: visible,
            urgent: visible && initial_fill,
        }
    }

    /// Updates ring buffer capacity to `chart_width * 2` (2 braille columns per cell).
    pub fn set_chart_width(&mut self, chart_width: u16) {
        self.resize_history(usize::from(chart_width).saturating_mul(2));
    }

    /// Resizes all node ring buffers to hold at most `cap` samples.
    pub fn resize_history(&mut self, cap: usize) {
        self.history_cap = cap;
        for view in self.nodes.values_mut() {
            view.resize_history(cap);
        }
    }

    /// Registers custom themes alongside the built-in themes for `t` cycling.
    ///
    /// If a custom theme has the same name (case-insensitive) as a built-in theme,
    /// it replaces that built-in entry in place.
    pub fn set_custom_themes(&mut self, custom: Vec<Theme>) {
        let mut themes = Theme::all_builtins();
        for c in custom {
            if let Some(slot) = themes
                .iter_mut()
                .find(|t| t.name.eq_ignore_ascii_case(&c.name))
            {
                *slot = c;
            } else {
                themes.push(c);
            }
        }
        if !themes
            .iter()
            .any(|t| t.name.eq_ignore_ascii_case(&self.theme.name))
        {
            themes.push(self.theme.clone());
        }
        self.themes = themes;
    }

    /// Builder-style helper to register custom themes alongside built-in themes.
    #[must_use]
    pub fn with_custom_themes(mut self, custom: Vec<Theme>) -> Self {
        self.set_custom_themes(custom);
        self
    }

    /// Returns all available themes (built-ins plus any registered custom themes).
    #[must_use]
    pub fn available_themes(&self) -> &[Theme] {
        &self.themes
    }

    /// Cycles to the next available theme (built-ins + custom themes).
    pub fn cycle_theme(&mut self) {
        if self.themes.is_empty() {
            self.theme = Theme::next(&self.theme.name);
            self.config_ui.snapshot.theme = Some(self.theme.name.clone());
            return;
        }
        let idx = self
            .themes
            .iter()
            .position(|t| t.name.eq_ignore_ascii_case(&self.theme.name))
            .map_or(0, |i| (i + 1) % self.themes.len());
        self.theme = self.themes[idx].clone();
        self.config_ui.snapshot.theme = Some(self.theme.name.clone());
    }

    /// Toggles [`CpuViewMode`] between stacked cores and normalized per-node stripes.
    pub fn toggle_cpu_mode(&mut self) {
        self.cpu_mode = self.cpu_mode.toggle();
        self.cpu_scroll = 0;
    }

    /// Toggles [`NetViewMode`] between summed and per-node stripes.
    pub fn toggle_net_mode(&mut self) {
        self.net_mode = self.net_mode.toggle();
        self.net_scroll = 0;
    }

    /// Handles a terminal keyboard event (`q`/`Ctrl-C` quit, `t` theme, `c` CPU mode,
    /// `p` processes, `s`/`r`/`/`/`T` process controls, `Tab`/`BackTab`/`Left`/`Right`/`1..=9` tabs,
    /// `?`/`h`/`Esc` help).
    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        let has_ctrl_or_alt = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if matches!(key.code, KeyCode::Char('c' | 'C'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            self.should_quit = true;
            return;
        }
        if self.show_help {
            if !has_ctrl_or_alt {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('?' | 'h' | 'H') => self.show_help = false,
                    KeyCode::Char('q' | 'Q') => self.should_quit = true,
                    _ => {}
                }
            }
            return;
        }
        if self.proc_filter_active {
            if Self::handle_filter_key(
                key.code,
                has_ctrl_or_alt,
                &mut self.proc_filter,
                &mut self.proc_filter_active,
            ) {
                self.proc_scroll = 0;
            }
            return;
        }
        if self.cgroup_filter_active {
            if Self::handle_filter_key(
                key.code,
                has_ctrl_or_alt,
                &mut self.cgroup_filter,
                &mut self.cgroup_filter_active,
            ) {
                self.cgroup_selected = 0;
                self.cgroup_selected_key = None;
            }
            return;
        }
        if !has_ctrl_or_alt && self.is_containers_tab() && self.handle_containers_key(key.code) {
            return;
        }
        if self.is_config_tab() {
            if self.handle_config_key(key.code, has_ctrl_or_alt) {
                return;
            }
            if !has_ctrl_or_alt {
                match key.code {
                    KeyCode::Char('q' | 'Q') => self.should_quit = true,
                    KeyCode::Esc if self.proc_cgroup_filter.is_some() => {
                        self.proc_cgroup_filter = None;
                    }
                    KeyCode::Char('?' | 'h' | 'H') => self.toggle_help(),
                    KeyCode::Char('T') => self.toggle_proc_tree(),
                    KeyCode::Char('x' | 'X') => self.toggle_proc_kthreads(),
                    KeyCode::Tab | KeyCode::Right => self.next_tab(),
                    KeyCode::BackTab | KeyCode::Left => self.prev_tab(),
                    KeyCode::Char(d @ '1'..='9') => {
                        let idx = (d as usize) - ('1' as usize);
                        self.select_tab(idx);
                    }
                    _ => {}
                }
            }
            return;
        }
        if !has_ctrl_or_alt {
            self.handle_dashboard_key(key.code);
        }
    }

    fn handle_dashboard_key(&mut self, code: KeyCode) {
        let procs_vis = self.show_processes || self.side_pane == SidePaneMode::Processes;
        let side_cgroups_vis = !self.show_processes && self.side_pane == SidePaneMode::Containers;
        match code {
            KeyCode::Char('q' | 'Q') => self.should_quit = true,
            KeyCode::Esc if self.proc_cgroup_filter.is_some() => {
                self.proc_cgroup_filter = None;
            }
            KeyCode::Char('?' | 'h' | 'H') => self.toggle_help(),
            KeyCode::Char('c' | 'C') => self.toggle_cpu_mode(),
            KeyCode::Char('t') => self.cycle_theme(),
            KeyCode::Char('W') => self.emit_config_save(),
            KeyCode::Char('T') => self.toggle_proc_tree(),
            KeyCode::Char('x' | 'X') => self.toggle_proc_kthreads(),
            KeyCode::Char('p' | 'P') => self.toggle_processes(),
            KeyCode::Char('v' | 'V') if !self.show_processes => self.cycle_side_pane(),
            KeyCode::Char('n' | 'N') => self.toggle_net_mode(),
            KeyCode::Char('l' | 'L') if procs_vis => self.cycle_proc_per_node_limit(),
            KeyCode::Char('b' | 'B') if procs_vis => self.toggle_proc_basename(),
            KeyCode::Char('f' | 'F') if side_cgroups_vis => self.cycle_cgroup_kind_filter(),
            KeyCode::Char('s' | 'S') => {
                if side_cgroups_vis {
                    self.cycle_cgroup_sort();
                } else {
                    self.cycle_proc_sort();
                }
            }
            KeyCode::Char('r' | 'R') => {
                if side_cgroups_vis {
                    self.reverse_cgroup_sort();
                } else {
                    self.reverse_proc_sort();
                }
            }
            KeyCode::Char('/') if procs_vis => self.proc_filter_active = true,
            KeyCode::Char('/') if side_cgroups_vis => self.cgroup_filter_active = true,
            KeyCode::Tab | KeyCode::Right => self.next_tab(),
            KeyCode::BackTab | KeyCode::Left => self.prev_tab(),
            KeyCode::Char(d @ '1'..='9') => {
                let idx = (d as usize) - ('1' as usize);
                self.select_tab(idx);
            }
            _ => {}
        }
    }

    fn handle_filter_key(
        code: KeyCode,
        has_ctrl_or_alt: bool,
        filter: &mut String,
        active: &mut bool,
    ) -> bool {
        match code {
            KeyCode::Esc => {
                filter.clear();
                *active = false;
                true
            }
            KeyCode::Enter => {
                *active = false;
                false
            }
            KeyCode::Backspace => {
                filter.pop();
                true
            }
            KeyCode::Char(c) if !has_ctrl_or_alt => {
                filter.push(c);
                true
            }
            _ => false,
        }
    }

    fn handle_containers_key(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Char('g' | 'G') => self.cycle_cgroup_group(),
            KeyCode::Char('f' | 'F') => self.cycle_cgroup_kind_filter(),
            KeyCode::Char('s' | 'S') => self.cycle_cgroup_sort(),
            KeyCode::Char('r' | 'R') => self.reverse_cgroup_sort(),
            KeyCode::Char('/') => self.cgroup_filter_active = true,
            KeyCode::Up | KeyCode::Char('k') => crate::view::move_cgroup_selection(self, -1),
            KeyCode::Down | KeyCode::Char('j') => crate::view::move_cgroup_selection(self, 1),
            KeyCode::PageUp => crate::view::move_cgroup_selection(self, -10),
            KeyCode::PageDown => crate::view::move_cgroup_selection(self, 10),
            KeyCode::Enter => self.drill_down_selected_cgroup(),
            _ => return false,
        }
        true
    }

    fn apply_config_snapshot(&mut self) {
        let was_config = self.is_config_tab();
        let mut new_order = Vec::new();
        let mut new_colors = HashMap::new();
        let mut new_hosts = HashMap::new();
        let mut seen = HashSet::new();

        for entry in &self.config_ui.snapshot.nodes {
            if !entry.enabled {
                continue;
            }
            let id = NodeId::from(entry.name.as_str());
            if seen.insert(id.clone()) {
                new_order.push(id.clone());
                new_hosts.insert(id.clone(), entry.host.clone());
                if let Some(color) = entry.color {
                    new_colors.insert(id, color);
                }
            }
        }

        let mut new_nodes = HashMap::with_capacity(new_order.len());
        for id in &new_order {
            let same_host = self.node_hosts.get(id) == new_hosts.get(id);
            let existing = if same_host {
                self.nodes.remove(id)
            } else {
                None
            };
            new_nodes.insert(
                id.clone(),
                existing.unwrap_or_else(|| NodeView::with_capacity(self.history_cap)),
            );
        }

        self.node_order = new_order;
        self.nodes = new_nodes;
        self.node_hosts = new_hosts;
        self.node_colors = new_colors;
        if self
            .proc_cgroup_filter
            .as_ref()
            .is_some_and(|(filter_node, _)| !self.node_order.contains(filter_node))
        {
            self.proc_cgroup_filter = None;
        }

        if let Some(theme_name) = self.config_ui.snapshot.theme.as_deref() {
            if let Some(found) = self
                .themes
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(theme_name))
                .cloned()
            {
                self.theme = found;
            }
        } else if let Some(default_theme) = self
            .themes
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case("btop-default"))
            .cloned()
        {
            self.theme = default_theme;
        }

        if was_config {
            self.active_tab = self.config_tab_index();
        } else if self.active_tab >= self.tab_count() {
            self.active_tab = 0;
        }
        self.config_ui.clamp_selected();
        self.cli_interval_override = None;
        self.config_ui.snapshot.view = self.view_snapshot();

        if let Some(tx) = &self.config_action_tx {
            let _ = tx.send(ConfigAction::Apply(self.config_ui.snapshot.clone()));
        }
    }

    fn emit_config_save(&mut self) {
        self.config_ui.snapshot.view = self.view_snapshot();
        if let Some(tx) = &self.config_action_tx {
            self.config_ui.status_message = Some(("Saving config...".to_owned(), false));
            let _ = tx.send(ConfigAction::Save(self.config_ui.snapshot.clone()));
        } else {
            self.config_ui.status_message =
                Some(("Config save channel not attached".to_owned(), true));
        }
    }

    fn cycle_global_theme(&mut self, forward: bool) {
        let total = 1 + self.themes.len();
        let current = self
            .config_ui
            .snapshot
            .theme
            .as_deref()
            .and_then(|name| {
                self.themes
                    .iter()
                    .position(|t| t.name.eq_ignore_ascii_case(name))
                    .map(|idx| idx + 1)
            })
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % total
        } else {
            (current + total - 1) % total
        };
        self.config_ui.snapshot.theme = next
            .checked_sub(1)
            .and_then(|idx| self.themes.get(idx))
            .map(|t| t.name.clone());
        self.apply_config_snapshot();
    }

    fn handle_config_interval_edit_key(&mut self, code: KeyCode, has_ctrl_or_alt: bool) {
        match code {
            KeyCode::Esc => {
                self.config_ui.global_interval_input = None;
                self.config_ui.global_error = None;
            }
            KeyCode::Up | KeyCode::Down if !has_ctrl_or_alt => {
                let delta = if code == KeyCode::Up { 1.0 } else { -1.0 };
                let base = self
                    .config_ui
                    .global_interval_input
                    .as_deref()
                    .and_then(|raw| parse_duration_secs(raw).ok())
                    .unwrap_or(self.config_ui.snapshot.interval_secs);
                let next = (base + delta).clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS);
                self.config_ui.global_interval_input = Some(format_duration_secs(next));
                self.config_ui.global_error = None;
            }
            KeyCode::Backspace if !has_ctrl_or_alt => {
                if let Some(buf) = &mut self.config_ui.global_interval_input {
                    buf.pop();
                }
                self.config_ui.global_error = None;
            }
            KeyCode::Char(c) if !has_ctrl_or_alt => {
                if let Some(buf) = &mut self.config_ui.global_interval_input {
                    buf.push(c);
                }
                self.config_ui.global_error = None;
            }
            KeyCode::Enter => {
                let raw = self
                    .config_ui
                    .global_interval_input
                    .clone()
                    .unwrap_or_default();
                match parse_duration_secs(&raw) {
                    Ok(secs) => {
                        self.config_ui.snapshot.interval_secs = secs;
                        self.config_ui.global_interval_input = None;
                        self.config_ui.global_error = None;
                        self.apply_config_snapshot();
                    }
                    Err(err) => {
                        self.config_ui.global_error = Some(err);
                    }
                }
            }
            _ => {}
        }
    }

    fn move_config_focus(&mut self, down: bool) {
        let len = self.config_ui.snapshot.nodes.len();
        if down {
            match self.config_ui.focus {
                ConfigFocus::GlobalInterval => {
                    self.config_ui.focus = ConfigFocus::GlobalTheme;
                }
                ConfigFocus::GlobalTheme => {
                    if len > 0 {
                        self.config_ui.focus = ConfigFocus::Nodes;
                        self.config_ui.selected = 0;
                    }
                }
                ConfigFocus::Nodes => {
                    if len > 0 {
                        self.config_ui.selected = (self.config_ui.selected + 1).min(len - 1);
                    }
                }
            }
        } else {
            match self.config_ui.focus {
                ConfigFocus::GlobalInterval => {}
                ConfigFocus::GlobalTheme => {
                    self.config_ui.focus = ConfigFocus::GlobalInterval;
                }
                ConfigFocus::Nodes => {
                    if len == 0 || self.config_ui.selected == 0 {
                        self.config_ui.focus = ConfigFocus::GlobalTheme;
                    } else {
                        self.config_ui.selected -= 1;
                    }
                }
            }
        }
    }

    fn activate_config_focus(&mut self, is_enter: bool) {
        match self.config_ui.focus {
            ConfigFocus::GlobalInterval => {
                let current = format_duration_secs(self.config_ui.snapshot.interval_secs);
                self.config_ui.global_interval_input = Some(current);
                self.config_ui.global_error = None;
            }
            ConfigFocus::GlobalTheme => {
                if is_enter {
                    self.cycle_global_theme(true);
                }
            }
            ConfigFocus::Nodes => {
                if let Some(entry) = self.config_ui.snapshot.nodes.get(self.config_ui.selected) {
                    self.config_ui.modal = ConfigModal::EditNode(EditNodeFormState::from_entry(
                        self.config_ui.selected,
                        entry,
                    ));
                }
            }
        }
    }

    fn handle_config_key(&mut self, code: KeyCode, has_ctrl_or_alt: bool) -> bool {
        if !matches!(self.config_ui.modal, ConfigModal::None) {
            return self.handle_config_modal_key(code, has_ctrl_or_alt);
        }
        if self.config_ui.global_interval_input.is_some() {
            self.handle_config_interval_edit_key(code, has_ctrl_or_alt);
            return true;
        }
        if has_ctrl_or_alt {
            return false;
        }
        let len = self.config_ui.snapshot.nodes.len();
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.move_config_focus(false),
            KeyCode::Down | KeyCode::Char('j') => self.move_config_focus(true),
            KeyCode::Left if self.config_ui.focus == ConfigFocus::GlobalTheme => {
                self.cycle_global_theme(false);
            }
            KeyCode::Right if self.config_ui.focus == ConfigFocus::GlobalTheme => {
                self.cycle_global_theme(true);
            }
            KeyCode::Char(' ') => match self.config_ui.focus {
                ConfigFocus::GlobalTheme => self.cycle_global_theme(true),
                ConfigFocus::Nodes => {
                    if let Some(node) = self
                        .config_ui
                        .snapshot
                        .nodes
                        .get_mut(self.config_ui.selected)
                    {
                        node.enabled = !node.enabled;
                        self.apply_config_snapshot();
                    }
                }
                ConfigFocus::GlobalInterval => {}
            },
            KeyCode::Char('J') if self.config_ui.focus == ConfigFocus::Nodes => {
                let idx = self.config_ui.selected;
                if idx + 1 < len {
                    self.config_ui.snapshot.nodes.swap(idx, idx + 1);
                    self.config_ui.selected = idx + 1;
                    self.apply_config_snapshot();
                }
            }
            KeyCode::Char('K') if self.config_ui.focus == ConfigFocus::Nodes => {
                let idx = self.config_ui.selected;
                if idx > 0 && idx < len {
                    self.config_ui.snapshot.nodes.swap(idx, idx - 1);
                    self.config_ui.selected = idx - 1;
                    self.apply_config_snapshot();
                }
            }
            KeyCode::Char('a' | 'A') => {
                self.config_ui.modal = ConfigModal::AddNode(AddNodeModalState::default());
            }
            KeyCode::Char('e' | 'E') => self.activate_config_focus(false),
            KeyCode::Enter => self.activate_config_focus(true),
            KeyCode::Char('d' | 'D') if self.config_ui.focus == ConfigFocus::Nodes => {
                if let Some(entry) = self.config_ui.snapshot.nodes.get(self.config_ui.selected) {
                    self.config_ui.modal = ConfigModal::ConfirmDelete {
                        index: self.config_ui.selected,
                        name: entry.name.clone(),
                        host: entry.host.clone(),
                    };
                }
            }
            KeyCode::Char('s' | 'S') => self.emit_config_save(),
            // Safe here: inline Interval editing swallows every key above, and modals
            // swallow every key above, so `t` can never clash with typing.
            KeyCode::Char('t') => self.cycle_theme(),
            _ => return false,
        }
        true
    }

    fn handle_config_modal_key(&mut self, code: KeyCode, has_ctrl_or_alt: bool) -> bool {
        match &mut self.config_ui.modal {
            ConfigModal::None => false,
            ConfigModal::AddNode(_) => self.handle_add_node_modal_key(code, has_ctrl_or_alt),
            ConfigModal::EditNode(_) => self.handle_edit_node_modal_key(code, has_ctrl_or_alt),
            ConfigModal::ConfirmDelete { .. } => {
                self.handle_confirm_delete_key(code, has_ctrl_or_alt)
            }
        }
    }

    fn handle_add_node_modal_key(&mut self, code: KeyCode, has_ctrl_or_alt: bool) -> bool {
        let ConfigModal::AddNode(mut modal) = std::mem::take(&mut self.config_ui.modal) else {
            return true;
        };
        let filtered_hosts: Vec<String> = self
            .config_ui
            .filtered_suggestions(&modal.filter)
            .into_iter()
            .map(|s| s.host.clone())
            .collect();
        // Total rows = filtered suggestions + 1 custom row at the end.
        let total_rows = filtered_hosts.len() + 1;
        modal.selected = modal.selected.min(total_rows.saturating_sub(1));

        match code {
            KeyCode::Esc => {
                self.config_ui.modal = ConfigModal::None;
            }
            KeyCode::Up => {
                modal.selected = modal.selected.saturating_sub(1);
                modal.error = None;
                self.config_ui.modal = ConfigModal::AddNode(modal);
            }
            KeyCode::Down => {
                if modal.selected + 1 < total_rows {
                    modal.selected += 1;
                }
                modal.error = None;
                self.config_ui.modal = ConfigModal::AddNode(modal);
            }
            KeyCode::Tab => {
                self.config_ui.modal =
                    ConfigModal::EditNode(EditNodeFormState::new_custom(&modal.filter));
            }
            KeyCode::Backspace if !has_ctrl_or_alt => {
                modal.filter.pop();
                modal.selected = 0;
                modal.error = None;
                self.config_ui.modal = ConfigModal::AddNode(modal);
            }
            KeyCode::Char(c) if !has_ctrl_or_alt => {
                modal.filter.push(c);
                modal.selected = 0;
                modal.error = None;
                self.config_ui.modal = ConfigModal::AddNode(modal);
            }
            KeyCode::Enter => {
                if let Some(host) = filtered_hosts.get(modal.selected) {
                    if self
                        .config_ui
                        .snapshot
                        .nodes
                        .iter()
                        .any(|n| n.name == *host)
                    {
                        modal.error = Some(format!("Node name '{host}' already exists"));
                        self.config_ui.modal = ConfigModal::AddNode(modal);
                    } else {
                        self.config_ui.snapshot.nodes.push(ConfigNodeEntry {
                            name: host.clone(),
                            host: host.clone(),
                            enabled: true,
                            interval_secs: None,
                            tier: ConfigTier::Auto,
                            color: None,
                        });
                        self.config_ui.selected = self.config_ui.snapshot.nodes.len() - 1;
                        self.config_ui.modal = ConfigModal::None;
                        self.apply_config_snapshot();
                    }
                } else {
                    self.config_ui.modal =
                        ConfigModal::EditNode(EditNodeFormState::new_custom(&modal.filter));
                }
            }
            _ => {
                self.config_ui.modal = ConfigModal::AddNode(modal);
            }
        }
        true
    }

    fn handle_edit_node_modal_key(&mut self, code: KeyCode, has_ctrl_or_alt: bool) -> bool {
        let ConfigModal::EditNode(mut form) = std::mem::take(&mut self.config_ui.modal) else {
            return true;
        };
        match code {
            KeyCode::Esc => {
                self.config_ui.modal = ConfigModal::None;
            }
            KeyCode::Up | KeyCode::BackTab => {
                form.field = form.field.prev();
                self.config_ui.modal = ConfigModal::EditNode(form);
            }
            KeyCode::Down | KeyCode::Tab => {
                form.field = form.field.next();
                self.config_ui.modal = ConfigModal::EditNode(form);
            }
            KeyCode::Left if !has_ctrl_or_alt => {
                match form.field {
                    EditNodeField::Tier => form.tier = form.tier.cycle_prev(),
                    EditNodeField::Enabled => form.enabled = !form.enabled,
                    _ => {}
                }
                self.config_ui.modal = ConfigModal::EditNode(form);
            }
            KeyCode::Right if !has_ctrl_or_alt => {
                match form.field {
                    EditNodeField::Tier => form.tier = form.tier.cycle(),
                    EditNodeField::Enabled => form.enabled = !form.enabled,
                    _ => {}
                }
                self.config_ui.modal = ConfigModal::EditNode(form);
            }
            KeyCode::Char(' ') if !has_ctrl_or_alt && !form.field.is_text() => {
                match form.field {
                    EditNodeField::Tier => form.tier = form.tier.cycle(),
                    EditNodeField::Enabled => form.enabled = !form.enabled,
                    _ => {}
                }
                self.config_ui.modal = ConfigModal::EditNode(form);
            }
            KeyCode::Backspace if !has_ctrl_or_alt => {
                if let Some(buf) = form.active_text_mut() {
                    buf.pop();
                    form.error = None;
                }
                self.config_ui.modal = ConfigModal::EditNode(form);
            }
            KeyCode::Char(c) if !has_ctrl_or_alt && form.field.is_text() => {
                if let Some(buf) = form.active_text_mut() {
                    buf.push(c);
                    form.error = None;
                }
                self.config_ui.modal = ConfigModal::EditNode(form);
            }
            KeyCode::Enter => match form.validate() {
                Ok(entry) => {
                    let duplicate = self
                        .config_ui
                        .snapshot
                        .nodes
                        .iter()
                        .enumerate()
                        .any(|(i, n)| Some(i) != form.edit_index && n.name == entry.name);
                    if duplicate {
                        form.error = Some(format!("Node name '{}' already exists", entry.name));
                        self.config_ui.modal = ConfigModal::EditNode(form);
                        return true;
                    }
                    if let Some(idx) = form.edit_index {
                        if let Some(slot) = self.config_ui.snapshot.nodes.get_mut(idx) {
                            *slot = entry;
                        }
                    } else {
                        self.config_ui.snapshot.nodes.push(entry);
                        self.config_ui.selected = self.config_ui.snapshot.nodes.len() - 1;
                    }
                    self.config_ui.modal = ConfigModal::None;
                    self.apply_config_snapshot();
                }
                Err(err) => {
                    form.error = Some(err);
                    self.config_ui.modal = ConfigModal::EditNode(form);
                }
            },
            _ => {
                self.config_ui.modal = ConfigModal::EditNode(form);
            }
        }
        true
    }

    fn handle_confirm_delete_key(&mut self, code: KeyCode, has_ctrl_or_alt: bool) -> bool {
        let ConfigModal::ConfirmDelete { index, name, host } =
            std::mem::take(&mut self.config_ui.modal)
        else {
            return true;
        };
        if has_ctrl_or_alt {
            self.config_ui.modal = ConfigModal::ConfirmDelete { index, name, host };
            return true;
        }
        match code {
            KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                if index < self.config_ui.snapshot.nodes.len() {
                    self.config_ui.snapshot.nodes.remove(index);
                }
                self.config_ui.clamp_selected();
                self.config_ui.modal = ConfigModal::None;
                self.apply_config_snapshot();
            }
            KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                self.config_ui.modal = ConfigModal::None;
            }
            _ => {
                self.config_ui.modal = ConfigModal::ConfirmDelete { index, name, host };
            }
        }
        true
    }

    /// Handles a terminal mouse event using the hit-test regions from the latest render.
    ///
    /// Returns `true` when application state changed and the screen should be redrawn.
    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> bool {
        if self.show_help {
            if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                self.show_help = false;
                return true;
            }
            return false;
        }
        if !matches!(self.config_ui.modal, ConfigModal::None) {
            return false;
        }

        let pos = Position::new(mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => self.handle_left_click(pos),
            MouseEventKind::ScrollUp => self.handle_scroll(pos, -1),
            MouseEventKind::ScrollDown => self.handle_scroll(pos, 1),
            _ => false,
        }
    }

    fn hit_test_left_click(&self, pos: Position) -> Option<LeftClickTarget> {
        let hm = self.hit_map.borrow();
        if let Some(&(_, idx)) = hm.tabs.iter().find(|(r, _)| r.contains(pos)) {
            Some(LeftClickTarget::Tab(idx))
        } else if hm.cpu_mode_toggle.is_some_and(|r| r.contains(pos)) {
            Some(LeftClickTarget::CpuModeToggle)
        } else if hm.net_mode_toggle.is_some_and(|r| r.contains(pos)) {
            Some(LeftClickTarget::NetModeToggle)
        } else if let Some(&(_, sort)) = hm.proc_headers.iter().find(|(r, _)| r.contains(pos)) {
            Some(LeftClickTarget::ProcHeader(sort))
        } else if let Some(&(_, sort)) = hm.cgroup_headers.iter().find(|(r, _)| r.contains(pos)) {
            Some(LeftClickTarget::CgroupHeader(sort))
        } else if let Some((_, node, pid)) = hm.proc_rows.iter().find(|(r, _, _)| r.contains(pos)) {
            Some(LeftClickTarget::ProcRow(node.clone(), *pid))
        } else if let Some((_, select_idx, node, cg)) =
            hm.cgroup_rows.iter().find(|(r, _, _, _)| r.contains(pos))
        {
            Some(LeftClickTarget::CgroupRow(
                *select_idx,
                node.clone(),
                cg.clone(),
            ))
        } else if hm.config_global_interval.is_some_and(|r| r.contains(pos)) {
            Some(LeftClickTarget::ConfigGlobalInterval)
        } else if hm.config_global_theme.is_some_and(|r| r.contains(pos)) {
            Some(LeftClickTarget::ConfigGlobalTheme)
        } else if let Some(&(_, idx)) = hm.config_node_rows.iter().find(|(r, _)| r.contains(pos)) {
            Some(LeftClickTarget::ConfigNodeRow(idx))
        } else if let Some(&(_, idx)) = hm.node_rows.iter().find(|(r, _)| r.contains(pos)) {
            Some(LeftClickTarget::Tab(idx))
        } else {
            None
        }
    }

    fn handle_left_click(&mut self, pos: Position) -> bool {
        let target = self.hit_test_left_click(pos);

        match target {
            None => false,
            Some(LeftClickTarget::Tab(idx)) => {
                if idx < self.tab_count() && self.active_tab != idx {
                    self.select_tab(idx);
                    true
                } else {
                    false
                }
            }
            Some(LeftClickTarget::CpuModeToggle) => {
                self.toggle_cpu_mode();
                true
            }
            Some(LeftClickTarget::NetModeToggle) => {
                self.toggle_net_mode();
                true
            }
            Some(LeftClickTarget::ProcHeader(sort)) => {
                if self.proc_sort == sort {
                    self.proc_sort_desc = !self.proc_sort_desc;
                } else {
                    self.proc_sort = sort;
                    self.proc_sort_desc = matches!(sort, ProcSort::Cpu | ProcSort::Mem);
                }
                self.proc_scroll = 0;
                true
            }
            Some(LeftClickTarget::CgroupHeader(sort)) => {
                if self.cgroup_sort == sort {
                    self.cgroup_sort_desc = !self.cgroup_sort_desc;
                } else {
                    self.cgroup_sort = sort;
                    self.cgroup_sort_desc =
                        !matches!(sort, CgroupSort::Name | CgroupSort::Kind | CgroupSort::Node);
                }
                true
            }
            Some(LeftClickTarget::ProcRow(node, pid)) => {
                let next = Some((node, pid));
                if self.proc_selected == next {
                    false
                } else {
                    self.proc_selected = next;
                    true
                }
            }
            Some(LeftClickTarget::CgroupRow(select_idx, node, cg)) => {
                let next_key = Some((node, cg));
                if self.cgroup_selected == select_idx && self.cgroup_selected_key == next_key {
                    false
                } else {
                    self.cgroup_selected = select_idx;
                    self.cgroup_selected_key = next_key;
                    true
                }
            }
            Some(LeftClickTarget::ConfigGlobalInterval) => {
                self.config_ui.focus = ConfigFocus::GlobalInterval;
                if self.config_ui.global_interval_input.is_none() {
                    let current = format_duration_secs(self.config_ui.snapshot.interval_secs);
                    self.config_ui.global_interval_input = Some(current);
                    self.config_ui.global_error = None;
                }
                true
            }
            Some(LeftClickTarget::ConfigGlobalTheme) => {
                self.config_ui.focus = ConfigFocus::GlobalTheme;
                self.config_ui.global_interval_input = None;
                self.config_ui.global_error = None;
                self.cycle_global_theme(true);
                true
            }
            Some(LeftClickTarget::ConfigNodeRow(idx)) => {
                if idx >= self.config_ui.snapshot.nodes.len() {
                    return false;
                }
                let changed = self.config_ui.focus != ConfigFocus::Nodes
                    || self.config_ui.selected != idx
                    || self.config_ui.global_interval_input.is_some()
                    || self.config_ui.global_error.is_some();
                self.config_ui.focus = ConfigFocus::Nodes;
                self.config_ui.selected = idx;
                self.config_ui.global_interval_input = None;
                self.config_ui.global_error = None;
                changed
            }
        }
    }

    fn handle_scroll(&mut self, pos: Position, dir: isize) -> bool {
        enum ScrollTarget {
            Proc { max_scroll: usize },
            Cpu { max_scroll: usize },
            Net { max_scroll: usize },
            Cgroup,
        }

        let target = {
            let hm = self.hit_map.borrow();
            if hm.proc_area.is_some_and(|r| r.contains(pos)) {
                Some(ScrollTarget::Proc {
                    max_scroll: hm.proc_max_scroll,
                })
            } else if hm.cpu_area.is_some_and(|r| r.contains(pos)) {
                Some(ScrollTarget::Cpu {
                    max_scroll: hm.cpu_max_scroll,
                })
            } else if hm.net_area.is_some_and(|r| r.contains(pos)) {
                Some(ScrollTarget::Net {
                    max_scroll: hm.net_max_scroll,
                })
            } else if hm.cgroup_area.is_some_and(|r| r.contains(pos)) {
                Some(ScrollTarget::Cgroup)
            } else {
                None
            }
        };

        match target {
            None => false,
            Some(ScrollTarget::Proc { max_scroll }) => {
                let prev = self.proc_scroll;
                let clamped_prev = prev.min(max_scroll);
                let next = clamped_prev
                    .saturating_add_signed(dir.saturating_mul(3))
                    .min(max_scroll);
                self.proc_scroll = next;
                next != prev
            }
            Some(ScrollTarget::Cpu { max_scroll }) => {
                let prev = self.cpu_scroll;
                let clamped_prev = prev.min(max_scroll);
                let next = clamped_prev.saturating_add_signed(dir).min(max_scroll);
                self.cpu_scroll = next;
                next != prev
            }
            Some(ScrollTarget::Net { max_scroll }) => {
                let prev = self.net_scroll;
                let clamped_prev = prev.min(max_scroll);
                let next = clamped_prev.saturating_add_signed(dir).min(max_scroll);
                self.net_scroll = next;
                next != prev
            }
            Some(ScrollTarget::Cgroup) => {
                let prev_idx = self.cgroup_selected;
                let prev_key = self.cgroup_selected_key.clone();
                crate::view::move_cgroup_selection(self, dir);
                self.cgroup_selected != prev_idx || self.cgroup_selected_key != prev_key
            }
        }
    }
}

#[derive(Clone, Copy)]
enum InputEvent {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Resize(u16),
}

static PANIC_HOOK_ONCE: Once = Once::new();

fn install_terminal_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = disable_raw_mode();
            let mut stdout = io::stdout();
            let _ = execute!(stdout, DisableMouseCapture, LeaveAlternateScreen, Show);
            prev(info);
        }));
    });
}

/// RAII guard that enters raw mode + alternate screen + mouse capture and restores the terminal on drop.
struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        install_terminal_panic_hook();
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen, EnableMouseCapture) {
            let _ = execute!(stdout, DisableMouseCapture, LeaveAlternateScreen);
            let _ = disable_raw_mode();
            return Err(err);
        }
        let backend = CrosstermBackend::new(stdout);
        match Terminal::new(backend) {
            Ok(terminal) => Ok(Self { terminal }),
            Err(err) => {
                let mut stdout = io::stdout();
                let _ = execute!(stdout, DisableMouseCapture, LeaveAlternateScreen);
                let _ = disable_raw_mode();
                Err(err)
            }
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            self.terminal.backend_mut(),
            DisableMouseCapture,
            LeaveAlternateScreen
        );
        let _ = self.terminal.show_cursor();
    }
}

/// RAII guard that stops and joins the terminal input reader thread on drop.
struct InputThreadGuard {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for InputThreadGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Runs the interactive terminal event loop until the user quits (`q` / `Ctrl-C`).
///
/// Always restores terminal raw mode and alternate screen on return or panic.
///
/// # Errors
///
/// Returns any terminal I/O error encountered while entering raw mode, drawing,
/// or restoring the terminal.
pub async fn run_tui(state: &mut TuiState, mut rx: mpsc::Receiver<NodeEvent>) -> io::Result<()> {
    let mut guard = TerminalGuard::enter()?;
    if let Ok(size) = guard.terminal.size() {
        state.set_chart_width(estimate_chart_width(size.width));
    }

    let stop = Arc::new(AtomicBool::new(false));
    let (input_tx, mut input_rx) = mpsc::channel::<InputEvent>(32);

    let stop_reader = Arc::clone(&stop);
    let reader_handle = std::thread::Builder::new()
        .name("ct-tui-input".to_owned())
        .spawn(move || {
            while !stop_reader.load(Ordering::Relaxed) {
                match event::poll(Duration::from_millis(50)) {
                    Ok(true) => match event::read() {
                        Ok(Event::Key(key)) => {
                            if input_tx.blocking_send(InputEvent::Key(key)).is_err() {
                                break;
                            }
                        }
                        Ok(Event::Mouse(mouse))
                            if matches!(
                                mouse.kind,
                                MouseEventKind::Down(MouseButton::Left)
                                    | MouseEventKind::ScrollUp
                                    | MouseEventKind::ScrollDown
                            ) =>
                        {
                            if input_tx.blocking_send(InputEvent::Mouse(mouse)).is_err() {
                                break;
                            }
                        }
                        Ok(Event::Resize(w, _h)) => {
                            if input_tx.blocking_send(InputEvent::Resize(w)).is_err() {
                                break;
                            }
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    },
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        })?;
    // Declared after `guard` so the reader thread stops before raw mode is disabled.
    let _input_guard = InputThreadGuard {
        stop,
        handle: Some(reader_handle),
    };

    run_event_loop(&mut guard.terminal, state, &mut rx, &mut input_rx).await
}

async fn wait_config_feedback(
    rx: &mut Option<watch::Receiver<Option<ConfigFeedback>>>,
) -> Option<ConfigFeedback> {
    match rx {
        Some(receiver) => {
            if receiver.changed().await.is_ok() {
                receiver.borrow_and_update().clone()
            } else {
                *rx = None;
                std::future::pending().await
            }
        }
        None => std::future::pending().await,
    }
}

fn apply_input_event(state: &mut TuiState, ev: InputEvent) -> bool {
    match ev {
        InputEvent::Key(key) => {
            state.handle_key(key);
            true
        }
        InputEvent::Mouse(mouse) => state.handle_mouse(mouse),
        InputEvent::Resize(w) => {
            state.set_chart_width(estimate_chart_width(w));
            true
        }
    }
}

/// Visibility and urgency impact of applying a [`NodeEvent`] to [`TuiState`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct EventImpact {
    /// Whether the event changed anything currently visible on screen.
    pub dirty: bool,
    /// Whether the event represents a connection-state change or initial payload
    /// that should redraw on [`FRAME_INTERVAL`] instead of waiting for the next cadence tick.
    pub urgent: bool,
}

fn clamp_display_cadence_secs(secs: f64) -> Duration {
    if !secs.is_finite() || secs <= 0.0 {
        return DEFAULT_DISPLAY_CADENCE;
    }
    let clamped = secs.clamp(
        MIN_DISPLAY_CADENCE.as_secs_f64(),
        MAX_DISPLAY_CADENCE.as_secs_f64(),
    );
    Duration::from_secs_f64(clamped)
}

/// Monotonic steady-state snapshot cadence scheduler for synchronized UI ticks.
#[derive(Debug, Clone, Copy)]
struct SnapshotCadence {
    anchor: tokio::time::Instant,
    cadence: Duration,
}

impl SnapshotCadence {
    fn new(anchor: tokio::time::Instant, cadence: Duration) -> Self {
        Self {
            anchor,
            cadence: cadence.clamp(MIN_DISPLAY_CADENCE, MAX_DISPLAY_CADENCE),
        }
    }

    const fn cadence(self) -> Duration {
        self.cadence
    }

    /// Returns the next steady-state grid tick strictly after `now`.
    fn next_steady_tick(self, now: tokio::time::Instant) -> tokio::time::Instant {
        if now < self.anchor {
            return self.anchor;
        }
        let elapsed = now.duration_since(self.anchor);
        let step_nanos = self.cadence.as_nanos();
        let steps = (elapsed.as_nanos() / step_nanos) + 1;
        u32::try_from(steps).map_or(now + self.cadence, |s| self.anchor + self.cadence * s)
    }

    /// Computes the next deadline given `fast_path` (startup or state transition).
    fn next_deadline(self, now: tokio::time::Instant, fast_path: bool) -> tokio::time::Instant {
        let steady = self.next_steady_tick(now);
        if fast_path {
            steady.min(now + FRAME_INTERVAL)
        } else {
            steady
        }
    }

    /// Returns the effective deadline to arm, preserving an earlier already-armed
    /// deadline while allowing urgent transitions to shorten a slower steady deadline.
    fn arm_deadline(
        self,
        current_deadline: Option<tokio::time::Instant>,
        now: tokio::time::Instant,
        fast_path: bool,
    ) -> tokio::time::Instant {
        let target = self.next_deadline(now, fast_path);
        match current_deadline {
            Some(existing) => existing.min(target),
            None => target,
        }
    }
}

/// Anchors the monotonic cadence just past the wall-clock interval boundary so
/// wall-clock-aligned `ct-agent` samples across nodes settle into one UI frame.
fn wall_clock_aligned_anchor(now: tokio::time::Instant, cadence: Duration) -> tokio::time::Instant {
    let Ok(cadence_ms_u64) = u64::try_from(cadence.as_millis()) else {
        return now;
    };
    if cadence_ms_u64 == 0 {
        return now;
    }
    let cadence_ms = u128::from(cadence_ms_u64);
    let grace_ms = (cadence_ms / 8).clamp(25, 150);
    let Ok(since_epoch) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
        return now;
    };
    let phase_ms = since_epoch.as_millis() % cadence_ms;
    let delta_ms = if phase_ms < grace_ms {
        grace_ms - phase_ms
    } else {
        cadence_ms - phase_ms + grace_ms
    };
    let delta_u64 = u64::try_from(delta_ms).unwrap_or(cadence_ms_u64);
    now + Duration::from_millis(delta_u64)
}

fn drain_input_events(
    state: &mut TuiState,
    first: InputEvent,
    input_rx: &mut mpsc::Receiver<InputEvent>,
) -> bool {
    let mut changed = apply_input_event(state, first);
    while !state.should_quit {
        match input_rx.try_recv() {
            Ok(extra) => {
                if apply_input_event(state, extra) {
                    changed = true;
                }
            }
            Err(_) => break,
        }
    }
    changed
}

async fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &mut TuiState,
    rx: &mut mpsc::Receiver<NodeEvent>,
    input_rx: &mut mpsc::Receiver<InputEvent>,
) -> io::Result<()> {
    let frame_sleep = tokio::time::sleep(FRAME_INTERVAL);
    tokio::pin!(frame_sleep);
    let mut frame_deadline: Option<tokio::time::Instant> = None;
    let initial_cadence = state.display_cadence();
    let mut cadence = SnapshotCadence::new(
        wall_clock_aligned_anchor(tokio::time::Instant::now(), initial_cadence),
        initial_cadence,
    );
    let mut rx_open = true;
    let mut feedback_rx = state.config_feedback_rx.clone();
    let mut dirty = false;
    let mut urgent_pending = false;
    let mut needs_draw = true;

    loop {
        if state.should_quit {
            break;
        }
        if needs_draw {
            terminal.draw(|frame| render(frame, state))?;
            dirty = false;
            urgent_pending = false;
            needs_draw = false;
            frame_deadline = None;
        }

        tokio::select! {
            maybe_ev = rx.recv(), if rx_open => {
                match maybe_ev {
                    Some(ev) => {
                        let impact = state.apply_event_with_impact(ev);
                        if impact.dirty {
                            dirty = true;
                        }
                        if impact.urgent {
                            urgent_pending = true;
                        }
                        while let Ok(extra) = rx.try_recv() {
                            let extra_impact = state.apply_event_with_impact(extra);
                            if extra_impact.dirty {
                                dirty = true;
                            }
                            if extra_impact.urgent {
                                urgent_pending = true;
                            }
                        }
                        if dirty {
                            let fast_path = urgent_pending || state.is_startup_pending();
                            let now = tokio::time::Instant::now();
                            let deadline = cadence.arm_deadline(frame_deadline, now, fast_path);
                            if deadline <= now {
                                needs_draw = true;
                            } else if frame_deadline != Some(deadline) {
                                frame_deadline = Some(deadline);
                                frame_sleep.as_mut().reset(deadline);
                            }
                        }
                    }
                    None => rx_open = false,
                }
            }
            Some(feedback) = wait_config_feedback(&mut feedback_rx) => {
                state.config_ui.status_message = Some((feedback.message, feedback.is_error));
                needs_draw = true;
            }
            maybe_input = input_rx.recv() => {
                if let Some(ev) = maybe_input {
                    let changed = drain_input_events(state, ev, input_rx);
                    if state.should_quit {
                        break;
                    }
                    let new_cadence = state.display_cadence();
                    if new_cadence != cadence.cadence() {
                        let now = tokio::time::Instant::now();
                        cadence = SnapshotCadence::new(
                            wall_clock_aligned_anchor(now, new_cadence),
                            new_cadence,
                        );
                    }
                    if changed {
                        needs_draw = true;
                    }
                } else {
                    state.should_quit = true;
                    break;
                }
            }
            () = &mut frame_sleep, if frame_deadline.is_some() => {
                frame_deadline = None;
                if dirty {
                    needs_draw = true;
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ct_proto::{CgroupKind, CgroupNet};

    fn empty_sample(ts: u64) -> NodeSample {
        NodeSample {
            timestamp_ms: ts,
            uptime_secs: 10.0,
            interval_secs: 1.0,
            rebooted: false,
            cpu: None,
            mem: None,
            loadavg: None,
            net: Vec::new(),
            disks: Vec::new(),
            kernel: None,
        }
    }

    #[test]
    fn apply_event_dirty_gates_hidden_views_and_inactive_nodes() {
        let node_a = NodeId::new("node-a");
        let node_b = NodeId::new("node-b");
        let mut state = TuiState::new(vec![node_a.clone(), node_b.clone()], Theme::btop_default());

        // Hidden processes and cgroups on All tab do not mark dirty.
        assert!(!state.apply_event_dirty(NodeEvent::Processes {
            node: node_a.clone(),
            processes: Vec::new(),
            omitted: 0,
        }));
        assert!(!state.apply_event_dirty(NodeEvent::Cgroups {
            node: node_a.clone(),
            cgroups: vec![CgroupSample {
                id: CgroupId::from("/system.slice/foo.service"),
                name: "foo".to_owned(),
                kind: CgroupKind::SystemdUnit,
                runtime_id: None,
                parent: None,
                cpu_pct: 1.0,
                mem_bytes: 0,
                mem_anon_bytes: 0,
                mem_file_bytes: 0,
                io_read_bytes_per_sec: 0.0,
                io_write_bytes_per_sec: 0.0,
                net: CgroupNet::Host,
                pids: 1,
            }],
            omitted: 0,
            no_rates: Vec::new(),
        }));
        assert!(!state.cgroup_history.is_empty());

        // Visible sample on All tab marks dirty.
        assert!(state.apply_event_dirty(NodeEvent::Sample {
            node: node_b.clone(),
            sample: empty_sample(1_000),
        }));

        // Switch to node-a tab (tab 1): node-b sample is not visible, node-a is.
        state.select_tab(1);
        assert!(!state.apply_event_dirty(NodeEvent::Sample {
            node: node_b,
            sample: empty_sample(2_000),
        }));
        assert!(state.apply_event_dirty(NodeEvent::Sample {
            node: node_a.clone(),
            sample: empty_sample(2_000),
        }));

        // Switch to Containers tab: cgroups become dirty, multi-node samples do not.
        state.select_tab(state.containers_tab_index());
        assert!(!state.apply_event_dirty(NodeEvent::Sample {
            node: node_a.clone(),
            sample: empty_sample(3_000),
        }));
        assert!(state.apply_event_dirty(NodeEvent::Cgroups {
            node: node_a.clone(),
            cgroups: Vec::new(),
            omitted: 0,
            no_rates: Vec::new(),
        }));

        // Back to Overview with side pane: dirty tracks active side pane and node tab.
        state.select_tab(0);
        state.cycle_side_pane(); // Processes
        assert!(state.apply_event_dirty(NodeEvent::Processes {
            node: node_a.clone(),
            processes: Vec::new(),
            omitted: 0,
        }));
        assert!(!state.apply_event_dirty(NodeEvent::Cgroups {
            node: node_a.clone(),
            cgroups: Vec::new(),
            omitted: 0,
            no_rates: Vec::new(),
        }));

        state.select_tab(1); // node-a tab: node-b processes are not dirty
        assert!(state.apply_event_dirty(NodeEvent::Processes {
            node: node_a.clone(),
            processes: Vec::new(),
            omitted: 0,
        }));
        assert!(!state.apply_event_dirty(NodeEvent::Processes {
            node: NodeId::new("node-b"),
            processes: Vec::new(),
            omitted: 0,
        }));

        state.select_tab(0);
        state.cycle_side_pane(); // Containers
        assert!(state.apply_event_dirty(NodeEvent::Cgroups {
            node: node_a,
            cgroups: Vec::new(),
            omitted: 0,
            no_rates: Vec::new(),
        }));
    }

    #[test]
    fn display_cadence_respects_active_node_min_cli_override_and_clamping() {
        let node_a = NodeId::new("node-a");
        let node_b = NodeId::new("node-b");
        let mut state = TuiState::new(vec![node_a, node_b], Theme::btop_default());

        // Default ConfigSnapshot interval is 2.0s.
        assert_eq!(state.display_cadence(), Duration::from_secs(2));

        // Disabled nodes with shorter intervals are ignored.
        state.config_ui.snapshot.nodes[0].interval_secs = Some(0.5);
        state.config_ui.snapshot.nodes[0].enabled = false;
        assert_eq!(state.display_cadence(), Duration::from_secs(2));

        // Enabled node picks the minimum active interval.
        state.config_ui.snapshot.nodes[0].enabled = true;
        assert_eq!(state.display_cadence(), Duration::from_millis(500));

        // Clamping below 200ms and above 5s.
        state.config_ui.snapshot.nodes[0].interval_secs = Some(0.05);
        assert_eq!(state.display_cadence(), MIN_DISPLAY_CADENCE);

        state.config_ui.snapshot.nodes[0].interval_secs = Some(30.0);
        state.config_ui.snapshot.interval_secs = 12.0;
        assert_eq!(state.display_cadence(), MAX_DISPLAY_CADENCE);

        // Non-finite/non-positive fallback.
        state.config_ui.snapshot.nodes.clear();
        state.config_ui.snapshot.interval_secs = 0.0;
        assert_eq!(state.display_cadence(), DEFAULT_DISPLAY_CADENCE);
        state.config_ui.snapshot.interval_secs = f64::NAN;
        assert_eq!(state.display_cadence(), DEFAULT_DISPLAY_CADENCE);

        // CLI override takes precedence until Config tab applies a snapshot.
        let mut state_with_cli = TuiState::new(vec![NodeId::new("node-a")], Theme::btop_default())
            .with_cli_interval(Some(0.4));
        state_with_cli.config_ui.snapshot.nodes[0].interval_secs = Some(3.0);
        assert_eq!(state_with_cli.display_cadence(), Duration::from_millis(400));
        state_with_cli.apply_config_snapshot();
        assert_eq!(state_with_cli.display_cadence(), Duration::from_secs(3));
    }

    #[test]
    fn chart_bucket_ms_respects_visible_nodes_cli_override_and_clamping() {
        let node_a = NodeId::new("node-a");
        let node_b = NodeId::new("node-b");
        let mut state = TuiState::new(vec![node_a.clone(), node_b.clone()], Theme::btop_default());

        assert_eq!(state.chart_bucket_ms(&[&node_a, &node_b]), 2_000);

        // Only visible enabled nodes contribute.
        state.config_ui.snapshot.nodes[0].interval_secs = Some(0.5);
        assert_eq!(state.chart_bucket_ms(&[&node_b]), 2_000);
        assert_eq!(state.chart_bucket_ms(&[&node_a, &node_b]), 500);

        // Disabled visible node is ignored.
        state.config_ui.snapshot.nodes[0].enabled = false;
        assert_eq!(state.chart_bucket_ms(&[&node_a, &node_b]), 2_000);

        // Clamped to 100..=10_000 ms.
        state.config_ui.snapshot.nodes[0].enabled = true;
        state.config_ui.snapshot.nodes[0].interval_secs = Some(0.02);
        assert_eq!(state.chart_bucket_ms(&[&node_a]), 100);
        state.config_ui.snapshot.nodes[0].interval_secs = Some(30.0);
        assert_eq!(state.chart_bucket_ms(&[&node_a]), 10_000);

        // CLI override takes precedence until cleared.
        let state_cli =
            TuiState::new(vec![node_a.clone()], Theme::btop_default()).with_cli_interval(Some(1.5));
        assert_eq!(state_cli.chart_bucket_ms(&[&node_a]), 1_500);
    }

    #[test]
    fn startup_pending_and_event_impact_transitions() {
        let node_a = NodeId::new("node-a");
        let node_b = NodeId::new("node-b");
        let mut state = TuiState::new(vec![node_a.clone(), node_b.clone()], Theme::btop_default());

        // Initially both nodes are Connecting -> startup fast path active.
        assert!(state.is_startup_pending());

        // StateChanged(Up) is dirty + urgent.
        assert_eq!(
            state.apply_event_with_impact(NodeEvent::StateChanged {
                node: node_a.clone(),
                state: NodeState::Up { tier: Tier::Tier1 },
            }),
            EventImpact {
                dirty: true,
                urgent: true,
            }
        );
        // Duplicate identical StateChanged is neither dirty nor urgent.
        assert_eq!(
            state.apply_event_with_impact(NodeEvent::StateChanged {
                node: node_a.clone(),
                state: NodeState::Up { tier: Tier::Tier1 },
            }),
            EventImpact {
                dirty: false,
                urgent: false,
            }
        );

        // First sample for node-a is dirty + urgent; second sample is dirty but not urgent.
        assert_eq!(
            state.apply_event_with_impact(NodeEvent::Sample {
                node: node_a.clone(),
                sample: empty_sample(1_000),
            }),
            EventImpact {
                dirty: true,
                urgent: true,
            }
        );
        assert_eq!(
            state.apply_event_with_impact(NodeEvent::Sample {
                node: node_a,
                sample: empty_sample(2_000),
            }),
            EventImpact {
                dirty: true,
                urgent: false,
            }
        );
        // node-b is still Connecting.
        assert!(state.is_startup_pending());

        // If node-b goes Up without a sample yet, startup is still pending.
        let _ = state.apply_event_with_impact(NodeEvent::StateChanged {
            node: node_b.clone(),
            state: NodeState::Up { tier: Tier::Tier1 },
        });
        assert!(state.is_startup_pending());

        // Once node-b delivers its first sample, startup is complete.
        let _ = state.apply_event_with_impact(NodeEvent::Sample {
            node: node_b.clone(),
            sample: empty_sample(2_000),
        });
        assert!(!state.is_startup_pending());

        // If a node goes Down (without having delivered a sample), it does not
        // trap steady-state updates on the startup fast path.
        let node_c = NodeId::new("node-c");
        let mut state_with_down =
            TuiState::new(vec![node_b.clone(), node_c.clone()], Theme::btop_default());
        let _ = state_with_down.apply_event_with_impact(NodeEvent::StateChanged {
            node: node_b.clone(),
            state: NodeState::Up { tier: Tier::Tier0 },
        });
        let _ = state_with_down.apply_event_with_impact(NodeEvent::Sample {
            node: node_b,
            sample: empty_sample(1_000),
        });
        let _ = state_with_down.apply_event_with_impact(NodeEvent::StateChanged {
            node: node_c,
            state: NodeState::Down {
                reason: ct_proto::DownReason::ProbeError("timeout".to_owned()),
                retry_at_ms: 5_000,
            },
        });
        assert!(!state_with_down.is_startup_pending());
    }

    #[test]
    fn snapshot_cadence_steady_grid_fast_path_and_clamping() {
        let anchor = tokio::time::Instant::now();
        let cadence = SnapshotCadence::new(anchor, Duration::from_secs(2));
        assert_eq!(cadence.cadence(), Duration::from_secs(2));

        // Clamping inside SnapshotCadence::new.
        assert_eq!(
            SnapshotCadence::new(anchor, Duration::from_millis(10)).cadence(),
            MIN_DISPLAY_CADENCE
        );
        assert_eq!(
            SnapshotCadence::new(anchor, Duration::from_secs(60)).cadence(),
            MAX_DISPLAY_CADENCE
        );

        // Steady-state mode aligns all arrivals within an interval to the same grid tick.
        let t_a = anchor + Duration::from_millis(10);
        let t_b = anchor + Duration::from_millis(85);
        assert_eq!(
            cadence.next_deadline(t_a, false),
            anchor + Duration::from_secs(2)
        );
        assert_eq!(
            cadence.next_deadline(t_b, false),
            anchor + Duration::from_secs(2)
        );

        // Jumping over idle periods stays phase-locked to anchor + k * cadence.
        let t_after_idle = anchor + Duration::from_millis(6_250);
        assert_eq!(
            cadence.next_deadline(t_after_idle, false),
            anchor + Duration::from_secs(8)
        );

        // If anchor is in the future (initial wall-clock phase offset), next tick is anchor.
        let future_anchor = anchor + Duration::from_millis(120);
        let future_cadence = SnapshotCadence::new(future_anchor, Duration::from_secs(2));
        assert_eq!(future_cadence.next_deadline(anchor, false), future_anchor);

        // Fast path caps deadline at FRAME_INTERVAL while respecting an earlier steady tick.
        assert_eq!(cadence.next_deadline(t_a, true), t_a + FRAME_INTERVAL);
        let near_tick = anchor + Duration::from_millis(1_960);
        assert_eq!(
            cadence.next_deadline(near_tick, true),
            anchor + Duration::from_secs(2)
        );

        // arm_deadline preserves an earlier fast deadline, and shortens a slow steady
        // deadline when an urgent transition arrives.
        let steady_deadline = cadence.arm_deadline(None, t_a, false);
        assert_eq!(steady_deadline, anchor + Duration::from_secs(2));
        let urgent_at = anchor + Duration::from_millis(500);
        assert_eq!(
            cadence.arm_deadline(Some(steady_deadline), urgent_at, true),
            urgent_at + FRAME_INTERVAL
        );
        let later_normal = anchor + Duration::from_millis(550);
        assert_eq!(
            cadence.arm_deadline(Some(urgent_at + FRAME_INTERVAL), later_normal, false),
            urgent_at + FRAME_INTERVAL
        );
    }

    #[test]
    fn view_snapshot_round_trip_syncs_scans_theme_and_global_shift_w_save() {
        let nodes = vec![NodeId::new("node-a"), NodeId::new("node-b")];
        let (proc_tx, proc_rx) = watch::channel(false);
        let (cg_tx, cg_rx) = watch::channel(false);
        let (action_tx, mut action_rx) = mpsc::unbounded_channel();

        let custom_view = ViewStateSnapshot {
            cpu_mode: CpuViewMode::NormalizedPerNode,
            net_mode: NetViewMode::PerNode,
            side_pane: SidePaneMode::Containers,
            show_processes: false,
            proc_per_node_limit: Some(3),
            proc_basename: true,
            proc_sort: ProcSort::Mem,
            proc_sort_desc: false,
            proc_tree: true,
            proc_show_kthreads: true,
            cgroup_group: CgroupGroup::User,
            cgroup_kind_filter: CgroupKindFilter::Docker,
            cgroup_sort: CgroupSort::Io,
            cgroup_sort_desc: false,
        };

        let mut state =
            TuiState::new(nodes, Theme::btop_default()).with_view_snapshot(custom_view.clone());
        assert_eq!(state.view_snapshot(), custom_view);
        state.set_proc_visible_tx(proc_tx);
        state.set_cgroup_visible_tx(cg_tx);
        state.sync_scan_visibility();
        assert!(!*proc_rx.borrow());
        assert!(*cg_rx.borrow());

        state.set_config_action_tx(action_tx);

        // Press 't' to cycle theme and verify config_ui.snapshot.theme stays in sync.
        state.handle_key(KeyEvent::from(KeyCode::Char('t')));
        let expected_theme = state.theme.name.clone();
        assert_eq!(
            state.config_ui.snapshot.theme.as_deref(),
            Some(expected_theme.as_str())
        );

        // Press Shift+W on Overview tab, Node tab, and Containers tab.
        for tab in [0, 1, state.containers_tab_index()] {
            state.select_tab(tab);
            state.handle_key(KeyEvent::new(KeyCode::Char('W'), KeyModifiers::SHIFT));
            match action_rx.try_recv().expect("expected ConfigAction::Save") {
                ConfigAction::Save(snap) => {
                    assert_eq!(snap.theme.as_deref(), Some(expected_theme.as_str()));
                    assert_eq!(snap.view, custom_view);
                }
                other @ ConfigAction::Apply(_) => panic!("expected Save, got {other:?}"),
            }
        }

        // Press 't' and 's' on Config tab -> saved snapshot has the cycled theme.
        state.select_tab(state.config_tab_index());
        state.handle_key(KeyEvent::from(KeyCode::Char('t')));
        let second_theme = state.theme.name.clone();
        assert_ne!(second_theme, expected_theme);
        assert_eq!(
            state.config_ui.snapshot.theme.as_deref(),
            Some(second_theme.as_str())
        );
        state.handle_key(KeyEvent::from(KeyCode::Char('s')));
        match action_rx
            .try_recv()
            .expect("expected ConfigAction::Save on Config tab 's'")
        {
            ConfigAction::Save(snap) => {
                assert_eq!(snap.theme.as_deref(), Some(second_theme.as_str()));
                assert_eq!(snap.view, custom_view);
            }
            other @ ConfigAction::Apply(_) => panic!("expected Save, got {other:?}"),
        }
    }

    #[test]
    fn startup_view_snapshot_notifies_proc_and_cgroup_visibility_watches() {
        let nodes = vec![NodeId::new("node-a")];

        // 1) side_pane = Processes enables proc scan only.
        let (proc_tx, proc_rx) = watch::channel(false);
        let (cg_tx, cg_rx) = watch::channel(false);
        let mut s_proc_pane = TuiState::new(nodes.clone(), Theme::btop_default())
            .with_view_snapshot(ViewStateSnapshot {
                side_pane: SidePaneMode::Processes,
                ..ViewStateSnapshot::default()
            });
        s_proc_pane.set_proc_visible_tx(proc_tx);
        s_proc_pane.set_cgroup_visible_tx(cg_tx);
        s_proc_pane.sync_scan_visibility();
        assert!(*proc_rx.borrow());
        assert!(!*cg_rx.borrow());

        // 2) show_processes = true enables proc scan even if side_pane = Containers,
        //    and suppresses side-pane cgroup scan while show_processes is active.
        let (proc_tx, proc_rx) = watch::channel(false);
        let (cg_tx, cg_rx) = watch::channel(false);
        let mut s_show_procs =
            TuiState::new(nodes, Theme::btop_default()).with_view_snapshot(ViewStateSnapshot {
                side_pane: SidePaneMode::Containers,
                show_processes: true,
                ..ViewStateSnapshot::default()
            });
        s_show_procs.set_proc_visible_tx(proc_tx);
        s_show_procs.set_cgroup_visible_tx(cg_tx);
        s_show_procs.sync_scan_visibility();
        assert!(*proc_rx.borrow());
        assert!(!*cg_rx.borrow());
    }
}

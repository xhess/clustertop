//! Application state and terminal event loop for the multi-node TUI.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Stdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ct_proto::{
    CgroupId, CgroupSample, FallbackReason, NodeEvent, NodeId, NodeSample, NodeState,
    ProcessSample, Tier,
};
use ratatui::backend::CrosstermBackend;
use ratatui::style::Color;
use ratatui::Terminal;
use tokio::sync::{mpsc, watch};
use tokio::time::{interval, MissedTickBehavior};

use crate::config_ui::{
    parse_duration_secs, AddNodeModalState, ConfigAction, ConfigFeedback, ConfigModal,
    ConfigNodeEntry, ConfigSnapshot, ConfigTier, ConfigUiState, EditGlobalField,
    EditGlobalFormState, EditNodeField, EditNodeFormState,
};
use crate::cpu_chart::estimate_chart_width;
use crate::theme::{okabe_ito_color, supports_truecolor, Theme, ThemeColor};
use crate::view::render;

/// Default number of samples retained per node in the ring buffer.
pub const DEFAULT_HISTORY_CAP: usize = 240;

/// Number of CPU% samples retained per cgroup for the sparkline column.
pub const CGROUP_SPARKLINE_CAP: usize = 24;

/// Target UI refresh interval (~10 fps).
const FRAME_INTERVAL: Duration = Duration::from_millis(100);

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
            Self::Name => Self::Node,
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
    /// Reason an agent tier fell back to Tier 0 (e.g. protocol version mismatch).
    pub tier_fallback: Option<FallbackReason>,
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
            tier_fallback: None,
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
    /// Active sort column for the process table.
    pub proc_sort: ProcSort,
    /// Whether process sorting is descending (`true`) or ascending (`false`).
    pub proc_sort_desc: bool,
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
    /// Bounded CPU% sparkline history per `(NodeId, CgroupId)` on the Containers tab.
    pub cgroup_history: HashMap<(NodeId, CgroupId), VecDeque<f64>>,
    /// Active grouping mode for the Containers tab.
    pub cgroup_group: CgroupGroup,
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
        let config_ui = ConfigUiState::new(
            ConfigSnapshot {
                interval_secs: 2.0,
                theme: Some(theme.name.clone()),
                palette: "okabe-ito".to_owned(),
                nodes: initial_nodes,
            },
            Vec::new(),
            0,
        );
        Self {
            node_order,
            nodes: node_map,
            node_hosts,
            node_colors: HashMap::new(),
            cpu_mode: CpuViewMode::default(),
            history_cap: DEFAULT_HISTORY_CAP,
            theme,
            themes,
            truecolor: supports_truecolor(),
            active_tab: 0,
            show_help: false,
            show_processes: false,
            proc_sort: ProcSort::default(),
            proc_sort_desc: true,
            proc_filter: String::new(),
            proc_filter_active: false,
            proc_tree: false,
            proc_show_kthreads: false,
            proc_cgroup_filter: None,
            cgroup_history: HashMap::new(),
            cgroup_group: CgroupGroup::default(),
            cgroup_sort: CgroupSort::default(),
            cgroup_sort_desc: true,
            cgroup_filter: String::new(),
            cgroup_filter_active: false,
            cgroup_selected: 0,
            cgroup_selected_key: None,
            proc_visible_tx: None,
            cgroup_visible_tx: None,
            config_ui,
            config_action_tx: None,
            config_feedback_rx: None,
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

    /// Attaches an unbounded channel receiving [`ConfigAction`] events from the Config tab.
    pub fn set_config_action_tx(&mut self, tx: mpsc::UnboundedSender<ConfigAction>) {
        self.config_action_tx = Some(tx);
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

    /// Attaches a `watch::Sender<bool>` notified whenever `show_processes` changes.
    pub fn set_proc_visible_tx(&mut self, tx: watch::Sender<bool>) {
        let _ = tx.send(self.show_processes);
        self.proc_visible_tx = Some(tx);
    }

    /// Attaches a `watch::Sender<bool>` notified whenever the Containers tab visibility changes.
    pub fn set_cgroup_visible_tx(&mut self, tx: watch::Sender<bool>) {
        let _ = tx.send(self.is_containers_tab());
        self.cgroup_visible_tx = Some(tx);
    }

    /// Toggles process table visibility (`p`), clearing cached processes when hidden
    /// and notifying the on-demand scan manager.
    pub fn toggle_processes(&mut self) {
        self.show_processes = !self.show_processes;
        if !self.show_processes {
            self.proc_filter_active = false;
            for view in self.nodes.values_mut() {
                view.processes.clear();
            }
        }
        if let Some(tx) = &self.proc_visible_tx {
            let _ = tx.send(self.show_processes);
        }
    }

    /// Cycles the process table sort column (`s`).
    pub fn cycle_proc_sort(&mut self) {
        self.proc_sort = self.proc_sort.cycle();
    }

    /// Reverses the process table sort direction (`r`).
    pub fn reverse_proc_sort(&mut self) {
        self.proc_sort_desc = !self.proc_sort_desc;
    }

    /// Toggles per-node `ppid` tree indentation (`T`).
    pub fn toggle_proc_tree(&mut self) {
        self.proc_tree = !self.proc_tree;
    }

    /// Toggles kernel-thread rows in the process tree (`x`).
    pub fn toggle_proc_kthreads(&mut self) {
        self.proc_show_kthreads = !self.proc_show_kthreads;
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
        let was_containers = self.is_containers_tab();
        self.active_tab = new_tab;
        let is_containers = self.is_containers_tab();
        if was_containers != is_containers {
            if !is_containers {
                self.cgroup_filter_active = false;
                for view in self.nodes.values_mut() {
                    view.cgroups.clear();
                }
                self.cgroup_history.clear();
            }
            if let Some(tx) = &self.cgroup_visible_tx {
                let _ = tx.send(is_containers);
            }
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
            self.show_processes = true;
            if let Some(tx) = &self.proc_visible_tx {
                let _ = tx.send(true);
            }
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
        match event {
            NodeEvent::StateChanged { node, state } => {
                if let Some(view) = self.nodes.get_mut(&node) {
                    if matches!(state, NodeState::Up { tier } if tier != Tier::Tier0) {
                        view.tier_fallback = None;
                    }
                    view.state = state;
                }
            }
            NodeEvent::Sample { node, sample } => {
                if let Some(view) = self.nodes.get_mut(&node) {
                    view.push_sample(sample, self.history_cap);
                }
            }
            NodeEvent::Processes { node, processes } => {
                if let Some(view) = self.nodes.get_mut(&node) {
                    view.processes = processes;
                }
            }
            NodeEvent::Cgroups { node, cgroups } => {
                if let Some(view) = self.nodes.get_mut(&node) {
                    let active_ids: HashSet<CgroupId> =
                        cgroups.iter().map(|c| c.id.clone()).collect();
                    for cg in &cgroups {
                        let cpu = if cg.cpu_pct.is_finite() && cg.cpu_pct >= 0.0 {
                            cg.cpu_pct
                        } else {
                            0.0
                        };
                        let hist = self
                            .cgroup_history
                            .entry((node.clone(), cg.id.clone()))
                            .or_insert_with(|| VecDeque::with_capacity(CGROUP_SPARKLINE_CAP));
                        while hist.len() >= CGROUP_SPARKLINE_CAP {
                            hist.pop_front();
                        }
                        hist.push_back(cpu);
                    }
                    self.cgroup_history
                        .retain(|(n, id), _| n != &node || active_ids.contains(id));
                    view.cgroups = cgroups;
                }
            }
            NodeEvent::TierFallback { node, reason } => {
                if let Some(view) = self.nodes.get_mut(&node) {
                    view.tier_fallback = reason;
                }
            }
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
            Self::handle_filter_key(
                key.code,
                has_ctrl_or_alt,
                &mut self.proc_filter,
                &mut self.proc_filter_active,
            );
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
        match key.code {
            KeyCode::Char('q' | 'Q') if !has_ctrl_or_alt => self.should_quit = true,
            KeyCode::Esc if !has_ctrl_or_alt && self.proc_cgroup_filter.is_some() => {
                self.proc_cgroup_filter = None;
            }
            KeyCode::Char('?' | 'h' | 'H') if !has_ctrl_or_alt => self.toggle_help(),
            KeyCode::Char('c' | 'C') if !has_ctrl_or_alt => self.toggle_cpu_mode(),
            KeyCode::Char('t') if !has_ctrl_or_alt => self.cycle_theme(),
            KeyCode::Char('T') if !has_ctrl_or_alt => self.toggle_proc_tree(),
            KeyCode::Char('x' | 'X') if !has_ctrl_or_alt => self.toggle_proc_kthreads(),
            KeyCode::Char('p' | 'P') if !has_ctrl_or_alt => self.toggle_processes(),
            KeyCode::Char('s' | 'S') if !has_ctrl_or_alt => self.cycle_proc_sort(),
            KeyCode::Char('r' | 'R') if !has_ctrl_or_alt => self.reverse_proc_sort(),
            KeyCode::Char('/') if !has_ctrl_or_alt && self.show_processes => {
                self.proc_filter_active = true;
            }
            KeyCode::Tab | KeyCode::Right if !has_ctrl_or_alt => self.next_tab(),
            KeyCode::BackTab | KeyCode::Left if !has_ctrl_or_alt => self.prev_tab(),
            KeyCode::Char(d @ '1'..='9') if !has_ctrl_or_alt => {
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

        if let Some(tx) = &self.config_action_tx {
            let _ = tx.send(ConfigAction::Apply(self.config_ui.snapshot.clone()));
        }
    }

    fn emit_config_save(&mut self) {
        if let Some(tx) = &self.config_action_tx {
            self.config_ui.status_message = Some(("Saving config...".to_owned(), false));
            let _ = tx.send(ConfigAction::Save(self.config_ui.snapshot.clone()));
        } else {
            self.config_ui.status_message =
                Some(("Config save channel not attached".to_owned(), true));
        }
    }

    fn handle_config_key(&mut self, code: KeyCode, has_ctrl_or_alt: bool) -> bool {
        if !matches!(self.config_ui.modal, ConfigModal::None) {
            return self.handle_config_modal_key(code, has_ctrl_or_alt);
        }
        if has_ctrl_or_alt {
            return false;
        }
        let len = self.config_ui.snapshot.nodes.len();
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.config_ui.selected = self.config_ui.selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if len > 0 {
                    self.config_ui.selected = (self.config_ui.selected + 1).min(len - 1);
                }
            }
            KeyCode::Char(' ') => {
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
            KeyCode::Char('J') => {
                let idx = self.config_ui.selected;
                if idx + 1 < len {
                    self.config_ui.snapshot.nodes.swap(idx, idx + 1);
                    self.config_ui.selected = idx + 1;
                    self.apply_config_snapshot();
                }
            }
            KeyCode::Char('K') => {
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
            KeyCode::Char('e' | 'E') | KeyCode::Enter => {
                if let Some(entry) = self.config_ui.snapshot.nodes.get(self.config_ui.selected) {
                    self.config_ui.modal = ConfigModal::EditNode(EditNodeFormState::from_entry(
                        self.config_ui.selected,
                        entry,
                    ));
                }
            }
            KeyCode::Char('g' | 'G') => {
                self.config_ui.modal = ConfigModal::EditGlobal(EditGlobalFormState::from_snapshot(
                    &self.config_ui.snapshot,
                    &self.themes,
                ));
            }
            KeyCode::Char('d' | 'D') => {
                if let Some(entry) = self.config_ui.snapshot.nodes.get(self.config_ui.selected) {
                    self.config_ui.modal = ConfigModal::ConfirmDelete {
                        index: self.config_ui.selected,
                        name: entry.name.clone(),
                        host: entry.host.clone(),
                    };
                }
            }
            KeyCode::Char('s' | 'S') => {
                self.emit_config_save();
            }
            // Safe here: the Config tab has no free-text input outside modals, and modals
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
            ConfigModal::EditGlobal(_) => self.handle_edit_global_modal_key(code, has_ctrl_or_alt),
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

    fn handle_edit_global_modal_key(&mut self, code: KeyCode, has_ctrl_or_alt: bool) -> bool {
        let ConfigModal::EditGlobal(mut form) = std::mem::take(&mut self.config_ui.modal) else {
            return true;
        };
        let total_themes = 1 + self.themes.len();
        match code {
            KeyCode::Esc => {
                self.config_ui.modal = ConfigModal::None;
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab => {
                form.field = form.field.toggle();
                self.config_ui.modal = ConfigModal::EditGlobal(form);
            }
            KeyCode::Left if !has_ctrl_or_alt && form.field == EditGlobalField::Theme => {
                form.theme_idx = (form.theme_idx + total_themes - 1) % total_themes;
                self.config_ui.modal = ConfigModal::EditGlobal(form);
            }
            KeyCode::Right | KeyCode::Char(' ')
                if !has_ctrl_or_alt && form.field == EditGlobalField::Theme =>
            {
                form.theme_idx = (form.theme_idx + 1) % total_themes;
                self.config_ui.modal = ConfigModal::EditGlobal(form);
            }
            KeyCode::Backspace if !has_ctrl_or_alt && form.field == EditGlobalField::Interval => {
                form.interval.pop();
                form.error = None;
                self.config_ui.modal = ConfigModal::EditGlobal(form);
            }
            KeyCode::Char(c) if !has_ctrl_or_alt && form.field == EditGlobalField::Interval => {
                form.interval.push(c);
                form.error = None;
                self.config_ui.modal = ConfigModal::EditGlobal(form);
            }
            KeyCode::Enter => match parse_duration_secs(&form.interval) {
                Ok(secs) => {
                    self.config_ui.snapshot.interval_secs = secs;
                    self.config_ui.snapshot.theme = form.selected_theme_name(&self.themes);
                    self.config_ui.modal = ConfigModal::None;
                    self.apply_config_snapshot();
                }
                Err(err) => {
                    form.error = Some(err);
                    self.config_ui.modal = ConfigModal::EditGlobal(form);
                }
            },
            _ => {
                self.config_ui.modal = ConfigModal::EditGlobal(form);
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
}

enum InputEvent {
    Key(KeyEvent),
    Resize(u16),
}

/// RAII guard that enters raw mode + alternate screen and restores the terminal on drop.
struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(err);
        }
        let backend = CrosstermBackend::new(stdout);
        match Terminal::new(backend) {
            Ok(terminal) => Ok(Self { terminal }),
            Err(err) => {
                let mut stdout = io::stdout();
                let _ = execute!(stdout, LeaveAlternateScreen);
                let _ = disable_raw_mode();
                Err(err)
            }
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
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

async fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &mut TuiState,
    rx: &mut mpsc::Receiver<NodeEvent>,
    input_rx: &mut mpsc::Receiver<InputEvent>,
) -> io::Result<()> {
    let mut frame_tick = interval(FRAME_INTERVAL);
    frame_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut rx_open = true;
    let mut feedback_rx = state.config_feedback_rx.clone();
    let mut dirty = false;
    let mut needs_draw = true;

    loop {
        if needs_draw {
            terminal.draw(|frame| render(frame, state))?;
            dirty = false;
            needs_draw = false;
        }
        if state.should_quit {
            break;
        }

        tokio::select! {
            maybe_ev = rx.recv(), if rx_open => {
                match maybe_ev {
                    Some(ev) => {
                        state.apply_event(ev);
                        while let Ok(extra) = rx.try_recv() {
                            state.apply_event(extra);
                        }
                        dirty = true;
                    }
                    None => rx_open = false,
                }
            }
            Some(feedback) = wait_config_feedback(&mut feedback_rx) => {
                state.config_ui.status_message = Some((feedback.message, feedback.is_error));
                needs_draw = true;
            }
            maybe_input = input_rx.recv() => {
                match maybe_input {
                    Some(InputEvent::Key(key)) => {
                        state.handle_key(key);
                        needs_draw = true;
                    }
                    Some(InputEvent::Resize(w)) => {
                        state.set_chart_width(estimate_chart_width(w));
                        needs_draw = true;
                    }
                    None => {
                        state.should_quit = true;
                        break;
                    }
                }
            }
            _ = frame_tick.tick() => {
                if dirty {
                    needs_draw = true;
                }
            }
        }
    }

    Ok(())
}

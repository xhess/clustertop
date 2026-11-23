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
use ct_proto::{CgroupId, CgroupSample, NodeEvent, NodeId, NodeSample, NodeState, ProcessSample};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::{mpsc, watch};
use tokio::time::{interval, MissedTickBehavior};

use crate::cpu_chart::estimate_chart_width;
use crate::theme::{supports_truecolor, Theme};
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
    /// Optional watch channel notifying the on-demand process scan manager.
    proc_visible_tx: Option<watch::Sender<bool>>,
    /// Optional watch channel notifying the on-demand cgroup scan manager.
    cgroup_visible_tx: Option<watch::Sender<bool>>,
    /// Set to `true` when the user requests exit (`q` or `Ctrl-C`).
    pub should_quit: bool,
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
        Self {
            node_order,
            nodes: node_map,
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
            proc_cgroup_filter: None,
            cgroup_history: HashMap::new(),
            cgroup_group: CgroupGroup::default(),
            cgroup_sort: CgroupSort::default(),
            cgroup_sort_desc: true,
            cgroup_filter: String::new(),
            cgroup_filter_active: false,
            cgroup_selected: 0,
            proc_visible_tx: None,
            cgroup_visible_tx: None,
            should_quit: false,
        }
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

    /// Cycles the Containers tab grouping mode (`g`).
    pub fn cycle_cgroup_group(&mut self) {
        self.cgroup_group = self.cgroup_group.cycle();
        self.cgroup_selected = 0;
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

    /// Total number of tabs (`All` + one tab per node + `Containers`).
    #[must_use]
    pub fn tab_count(&self) -> usize {
        2 + self.node_order.len()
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
            return;
        }
        let idx = self
            .themes
            .iter()
            .position(|t| t.name.eq_ignore_ascii_case(&self.theme.name))
            .map_or(0, |i| (i + 1) % self.themes.len());
        self.theme = self.themes[idx].clone();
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
            }
            return;
        }
        if !has_ctrl_or_alt && self.is_containers_tab() && self.handle_containers_key(key.code) {
            return;
        }
        match key.code {
            KeyCode::Char('q' | 'Q') if !has_ctrl_or_alt => self.should_quit = true,
            KeyCode::Esc if !has_ctrl_or_alt && self.show_help => {
                self.show_help = false;
            }
            KeyCode::Esc if !has_ctrl_or_alt && self.proc_cgroup_filter.is_some() => {
                self.proc_cgroup_filter = None;
            }
            KeyCode::Char('?' | 'h' | 'H') if !has_ctrl_or_alt => self.toggle_help(),
            KeyCode::Char('c' | 'C') if !has_ctrl_or_alt => self.toggle_cpu_mode(),
            KeyCode::Char('t') if !has_ctrl_or_alt => self.cycle_theme(),
            KeyCode::Char('T') if !has_ctrl_or_alt => self.toggle_proc_tree(),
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
            KeyCode::Up | KeyCode::Char('k') => {
                let count = crate::view::cgroup_row_count(self);
                self.cgroup_selected = self
                    .cgroup_selected
                    .min(count.saturating_sub(1))
                    .saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let count = crate::view::cgroup_row_count(self);
                if count > 0 {
                    self.cgroup_selected = (self.cgroup_selected + 1).min(count - 1);
                }
            }
            KeyCode::PageUp => {
                let count = crate::view::cgroup_row_count(self);
                self.cgroup_selected = self
                    .cgroup_selected
                    .min(count.saturating_sub(1))
                    .saturating_sub(10);
            }
            KeyCode::PageDown => {
                let count = crate::view::cgroup_row_count(self);
                if count > 0 {
                    self.cgroup_selected = self.cgroup_selected.saturating_add(10).min(count - 1);
                }
            }
            KeyCode::Enter => self.drill_down_selected_cgroup(),
            _ => return false,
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

async fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &mut TuiState,
    rx: &mut mpsc::Receiver<NodeEvent>,
    input_rx: &mut mpsc::Receiver<InputEvent>,
) -> io::Result<()> {
    let mut frame_tick = interval(FRAME_INTERVAL);
    frame_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut rx_open = true;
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

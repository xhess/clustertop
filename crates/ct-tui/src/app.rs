//! Application state and terminal event loop for the M1 1-node TUI.

use std::collections::VecDeque;
use std::io::{self, Stdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ct_proto::{NodeEvent, NodeId, NodeSample, NodeState};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::mpsc;
use tokio::time::{interval, MissedTickBehavior};

use crate::theme::Theme;
use crate::view::render;

/// Default number of CPU total % samples retained in the ring buffer.
pub const DEFAULT_HISTORY_CAP: usize = 240;

/// Target UI refresh interval (~10 fps).
const FRAME_INTERVAL: Duration = Duration::from_millis(100);

/// State for the minimal 1-node M1 TUI.
#[derive(Debug, Clone)]
pub struct TuiState {
    /// Target node identifier.
    pub node: NodeId,
    /// Current connection/health state of the node.
    pub state: NodeState,
    /// Most recent computed metric sample, if any.
    pub latest: Option<NodeSample>,
    /// Ring buffer of recent CPU total utilization percentages (`0.0..=100.0`).
    pub cpu_history: VecDeque<f64>,
    /// Maximum number of samples stored in `cpu_history`.
    pub history_cap: usize,
    /// Active color theme.
    pub theme: Theme,
    /// Set to `true` when the user requests exit (`q` or `Ctrl-C`).
    pub should_quit: bool,
}

impl TuiState {
    /// Creates a new [`TuiState`] in [`NodeState::Connecting`] with the given [`Theme`].
    #[must_use]
    pub fn new(node: NodeId, theme: Theme) -> Self {
        Self {
            node,
            state: NodeState::Connecting,
            latest: None,
            cpu_history: VecDeque::with_capacity(DEFAULT_HISTORY_CAP),
            history_cap: DEFAULT_HISTORY_CAP,
            theme,
            should_quit: false,
        }
    }

    /// Applies an incoming [`NodeEvent`] if it belongs to `self.node`.
    pub fn apply_event(&mut self, event: NodeEvent) {
        match event {
            NodeEvent::StateChanged { node, state } if node == self.node => {
                self.state = state;
            }
            NodeEvent::Sample { node, sample } if node == self.node => {
                if let Some(cpu) = &sample.cpu {
                    let pct = if cpu.total_pct.is_nan() {
                        0.0
                    } else {
                        cpu.total_pct.clamp(0.0, 100.0)
                    };
                    if self.history_cap > 0 {
                        if self.cpu_history.len() >= self.history_cap {
                            self.cpu_history.pop_front();
                        }
                        self.cpu_history.push_back(pct);
                    }
                }
                self.latest = Some(sample);
            }
            NodeEvent::StateChanged { .. } | NodeEvent::Sample { .. } => {}
        }
    }

    /// Cycles to the next built-in theme.
    pub fn cycle_theme(&mut self) {
        self.theme = Theme::next(&self.theme.name);
    }

    /// Handles a terminal keyboard event (`q`/`Ctrl-C` to quit, `t` to cycle theme).
    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        match key.code {
            KeyCode::Char('q' | 'Q') => self.should_quit = true,
            KeyCode::Char('c' | 'C') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true;
            }
            KeyCode::Char('t' | 'T') => self.cycle_theme(),
            _ => {}
        }
    }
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
    let stop = Arc::new(AtomicBool::new(false));
    let (key_tx, mut key_rx) = mpsc::channel::<KeyEvent>(32);

    let stop_reader = Arc::clone(&stop);
    let reader_handle = std::thread::Builder::new()
        .name("ct-tui-input".to_owned())
        .spawn(move || {
            while !stop_reader.load(Ordering::Relaxed) {
                match event::poll(Duration::from_millis(50)) {
                    Ok(true) => match event::read() {
                        Ok(Event::Key(key)) => {
                            if key_tx.blocking_send(key).is_err() {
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

    run_event_loop(&mut guard.terminal, state, &mut rx, &mut key_rx).await
}

async fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &mut TuiState,
    rx: &mut mpsc::Receiver<NodeEvent>,
    key_rx: &mut mpsc::Receiver<KeyEvent>,
) -> io::Result<()> {
    let mut frame_tick = interval(FRAME_INTERVAL);
    frame_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut rx_open = true;

    loop {
        terminal.draw(|frame| render(frame, state))?;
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
                    }
                    None => rx_open = false,
                }
            }
            maybe_key = key_rx.recv() => {
                if let Some(key) = maybe_key {
                    state.handle_key(key);
                } else {
                    state.should_quit = true;
                    break;
                }
            }
            _ = frame_tick.tick() => {}
        }
    }

    Ok(())
}

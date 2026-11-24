//! CLI entrypoint for `clustertop`.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use clustertop::config::{
    load_config_target, resolve_config_target, Config, ConfigError, EffectiveNode, NodeConfig,
    NodeTier, MAX_INTERVAL_SECS,
};
use clustertop::headless::{all_succeeded, collect_once_with_intervals, OnceTarget};
use clustertop::session::{
    run_cgroup_scan_manager_dynamic, run_proc_scan_manager_dynamic, ManagedNodeSpec, ScanTarget,
    SessionManager,
};
use clustertop::ssh_discovery::{default_ssh_dir, discover_ssh_suggestions};
use clustertop::transport::{
    LocalShTransport, SpawnedAgent, SpawnedProbe, SshTransport, Transport,
};
use ct_proto::{NodeEvent, NodeId, NodeState};
use ct_tui::{
    run_tui, ConfigAction, ConfigFeedback, ConfigNodeEntry, ConfigSnapshot, ConfigTier,
    ConfigUiState, SshSuggestionItem, Theme, ThemeColor, TuiState,
};
use tokio::sync::{mpsc, watch};

#[derive(Debug, Parser)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent clap CLI boolean flags"
)]
#[command(
    name = "clustertop",
    version,
    about = "Read-only multi-node TUI over SSH"
)]
struct Cli {
    /// Config profile name (in config dir) or path to configuration file.
    #[arg(short = 'c', long, value_name = "NAME_OR_PATH")]
    config: Option<String>,

    /// Ephemeral mode: ignore saved config on startup and disable saving.
    #[arg(long, conflicts_with_all = ["config", "reset"])]
    clean: bool,

    /// Ignore existing saved config on startup and overwrite it on save/exit.
    #[arg(long, conflicts_with = "clean")]
    reset: bool,

    /// Target node hostnames or SSH aliases (comma-separated or repeatable).
    #[arg(short = 'n', long = "nodes", value_delimiter = ',')]
    nodes: Vec<String>,

    /// Sampling interval in seconds (> 0, overrides config).
    #[arg(long, value_parser = parse_positive_interval)]
    interval: Option<f64>,

    /// Collect one sample per node and exit.
    #[arg(long)]
    once: bool,

    /// Emit machine-readable JSON output (with --once).
    #[arg(long)]
    json: bool,

    /// Color theme name (built-in or custom from config).
    #[arg(long, value_name = "NAME")]
    theme: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, clap::Subcommand)]
enum Command {
    /// Read-only agent for Tier 1/2 (run on the monitored node).
    Agent(AgentArgs),
}

#[derive(Debug, clap::Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mutually exclusive clap mode flags (ArgGroup `mode`)"
)]
#[command(group(clap::ArgGroup::new("mode").required(true).multiple(false)))]
struct AgentArgs {
    /// Tier 1: serve one client on stdin/stdout (use over `ssh -T`).
    #[arg(long, group = "mode")]
    stdio: bool,

    /// Dispatch entry used by `clustertop` over ssh: print `CTAGENT <tier> <proto>`,
    /// then serve this session.
    #[arg(long, group = "mode")]
    auto: bool,

    /// Tier 2: serve clients on a unix socket (socket-activated by systemd, or bound at
    /// `--socket`); read-only, exits after 60 s without clients.
    #[arg(long, group = "mode")]
    serve: bool,

    /// Bridge stdin/stdout to the Tier 2 daemon socket (use over `ssh -T`).
    #[arg(long, group = "mode")]
    connect: bool,

    /// Socket path for `--serve` (when not socket-activated), `--connect` and `--auto`
    /// (default `/run/clustertop/agent.sock`).
    #[arg(long, value_name = "PATH")]
    socket: Option<PathBuf>,

    /// With `--auto`: force tier 1 or 2 instead of detecting it.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(1..=2), requires = "auto")]
    tier: Option<u8>,
}

#[derive(Debug, Clone)]
enum NodeTransport {
    Local(LocalShTransport),
    Ssh { host: String },
}

impl NodeTransport {
    fn for_host(host: &str) -> Self {
        if is_local_node(host) {
            Self::Local(LocalShTransport)
        } else {
            Self::Ssh {
                host: host.to_owned(),
            }
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn for_node(node: &NodeId) -> Self {
        Self::for_host(node.as_str())
    }
}

fn is_local_node(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(v4) = trimmed.parse::<Ipv4Addr>() {
        return v4.is_loopback();
    }
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if let Ok(v6) = unbracketed.parse::<Ipv6Addr>() {
        return v6.is_loopback();
    }
    false
}

impl Transport for NodeTransport {
    fn spawn_script(
        &self,
        node: &NodeId,
        script: &str,
        interval_secs: f64,
    ) -> io::Result<SpawnedProbe> {
        match self {
            Self::Local(t) => t.spawn_script(node, script, interval_secs),
            Self::Ssh { host } => {
                let target = NodeId::from(host.as_str());
                SshTransport.spawn_script(&target, script, interval_secs)
            }
        }
    }

    fn spawn_agent(&self, node: &NodeId, prelude: &str) -> io::Result<SpawnedAgent> {
        match self {
            Self::Local(t) => t.spawn_agent(node, prelude),
            Self::Ssh { host } => {
                let target = NodeId::from(host.as_str());
                SshTransport.spawn_agent(&target, prelude)
            }
        }
    }
}

fn parse_positive_interval(raw: &str) -> Result<f64, String> {
    let val: f64 = raw
        .parse()
        .map_err(|_| format!("invalid interval '{raw}': expected a positive number"))?;
    if !val.is_finite() || val <= 0.0 || val > MAX_INTERVAL_SECS {
        return Err(format!(
            "invalid interval '{raw}': must be > 0 and <= {MAX_INTERVAL_SECS}"
        ));
    }
    Ok(val)
}

fn run_agent(args: &AgentArgs) -> ExitCode {
    let tier = args.tier;
    let socket = args.socket.clone();
    let result = if args.stdio {
        ct_agent::run_stdio()
    } else if args.serve {
        ct_agent::run_serve(socket.as_deref())
    } else if args.connect {
        ct_agent::run_connect(socket.as_deref())
    } else {
        ct_agent::run_auto(tier, socket.as_deref())
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("clustertop agent: {err}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    // Run agent subcommands before starting the multi-threaded Tokio runtime so
    // `agent --serve` stays within its minimal thread budget (TasksMax).
    if let Some(Command::Agent(args)) = cli.command {
        return run_agent(&args);
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: failed to start async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    rt.block_on(async_main(cli))
}

fn load_startup_config(cli: &Cli) -> Result<(Config, SavePolicy), ConfigError> {
    if cli.clean {
        return Ok((Config::default(), SavePolicy::Clean));
    }
    let target = resolve_config_target(cli.config.as_deref())?;
    let cfg = if cli.reset {
        Config::default()
    } else {
        load_config_target(&target)?
    };
    let policy = SavePolicy::File {
        path: target.path,
        overwrite_fresh: cli.reset,
    };
    Ok((cfg, policy))
}

async fn async_main(cli: Cli) -> ExitCode {
    let (cfg, save_policy) = match load_startup_config(&cli) {
        Ok(loaded) => loaded,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };

    let theme = match cfg.resolve_theme(cli.theme.as_deref()) {
        Ok(theme) => theme,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };

    let global_interval = cli.interval.unwrap_or(cfg.interval_secs);
    let effective_nodes = cfg.resolve_nodes(&cli.nodes, cli.interval);
    let cli_nodes_override = cli.nodes.iter().any(|s| !s.trim().is_empty());

    if !cli.once {
        return run_tui_mode(
            cfg,
            save_policy,
            cli_nodes_override,
            cli.interval,
            cli.theme,
            effective_nodes,
            theme,
        )
        .await;
    }

    let host_map: HashMap<NodeId, String> = effective_nodes
        .iter()
        .map(|n| (n.id.clone(), n.host.clone()))
        .collect();
    let targets: Vec<OnceTarget> = effective_nodes
        .iter()
        .map(|n| OnceTarget {
            node: n.id.clone(),
            interval_secs: n.interval_secs,
            tier: n.tier,
        })
        .collect();
    let max_interval = targets
        .iter()
        .map(|t| t.interval_secs)
        .fold(global_interval, f64::max);
    let timeout = Duration::try_from_secs_f64((max_interval * 5.0).max(15.0))
        .unwrap_or(Duration::from_secs(3600));
    let results = collect_once_with_intervals(&targets, timeout, |id| {
        host_map.get(id).map_or_else(
            || NodeTransport::for_host(id.as_str()),
            |host| NodeTransport::for_host(host),
        )
    })
    .await;
    let ok = all_succeeded(&results);

    if cli.json {
        match serde_json::to_string_pretty(&results) {
            Ok(json) => println!("{json}"),
            Err(err) => {
                eprintln!("error: failed to serialize JSON output: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        for r in &results {
            match (&r.state, &r.sample) {
                (NodeState::Up { .. }, Some(sample)) => {
                    let cpu = sample
                        .cpu
                        .as_ref()
                        .map_or_else(|| "n/a".to_owned(), |c| format!("{:.1}%", c.total_pct));
                    println!(
                        "{}: up (uptime={:.1}s, cpu={cpu})",
                        r.node, sample.uptime_secs
                    );
                }
                (state, _) => println!("{}: {state:?}", r.node),
            }
        }
    }

    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

const fn to_config_tier(tier: NodeTier) -> ConfigTier {
    match tier {
        NodeTier::Auto => ConfigTier::Auto,
        NodeTier::Tier0 => ConfigTier::Tier0,
        NodeTier::Tier1 => ConfigTier::Tier1,
        NodeTier::Tier2 => ConfigTier::Tier2,
    }
}

const fn from_config_tier(tier: ConfigTier) -> NodeTier {
    match tier {
        ConfigTier::Auto => NodeTier::Auto,
        ConfigTier::Tier0 => NodeTier::Tier0,
        ConfigTier::Tier1 => NodeTier::Tier1,
        ConfigTier::Tier2 => NodeTier::Tier2,
    }
}

fn snapshot_to_managed_specs(snapshot: &ConfigSnapshot) -> Vec<ManagedNodeSpec> {
    snapshot
        .nodes
        .iter()
        .filter(|n| n.enabled)
        .map(|n| ManagedNodeSpec {
            id: NodeId::from(n.name.as_str()),
            host: n.host.clone(),
            interval_secs: n.interval_secs.unwrap_or(snapshot.interval_secs),
            tier: from_config_tier(n.tier),
        })
        .collect()
}

fn snapshot_to_scan_targets(snapshot: &ConfigSnapshot) -> Vec<ScanTarget> {
    snapshot
        .nodes
        .iter()
        .filter(|n| n.enabled)
        .map(|n| ScanTarget {
            id: NodeId::from(n.name.as_str()),
            host: n.host.clone(),
            interval_secs: n.interval_secs.unwrap_or(snapshot.interval_secs),
        })
        .collect()
}

/// Runtime-only CLI overrides that must not be persisted by a Config-tab save.
#[derive(Clone, Default)]
struct SaveOverrides {
    /// Custom themes preserved verbatim on save.
    themes: Vec<Theme>,
    /// File nodes to keep when `-n` replaced an existing node list at runtime.
    file_nodes: Option<Vec<NodeConfig>>,
    /// `(cli_interval, file_interval)`: a CLI-only interval is saved as the file value.
    interval: Option<(f64, f64)>,
}

/// Target and write mode for manual (`s` / `W`) and exit config saves.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SavePolicy {
    /// `--clean` mode: never write to disk.
    Clean,
    /// Write to `path` (or error if no config path is resolvable).
    File {
        path: Option<PathBuf>,
        overwrite_fresh: bool,
    },
}

fn snapshot_to_config(
    snapshot: &ConfigSnapshot,
    custom_themes: Vec<Theme>,
    overrides: &SaveOverrides,
) -> Config {
    let interval_secs = match overrides.interval {
        Some((cli, file)) if (snapshot.interval_secs - cli).abs() < f64::EPSILON => file,
        _ => snapshot.interval_secs,
    };
    let nodes = overrides.file_nodes.clone().unwrap_or_else(|| {
        snapshot
            .nodes
            .iter()
            .map(|n| NodeConfig {
                name: n.name.clone(),
                host: n.host.clone(),
                enabled: n.enabled,
                interval_secs: n.interval_secs,
                tier: from_config_tier(n.tier),
                color: n.color,
            })
            .collect()
    });
    Config {
        version: clustertop::config::CONFIG_VERSION,
        interval_secs,
        theme: snapshot.theme.clone(),
        palette: snapshot.palette.clone(),
        nodes,
        themes: custom_themes,
        view: snapshot.view.clone(),
    }
}

fn save_snapshot_with_policy(
    snapshot: &ConfigSnapshot,
    overrides: &SaveOverrides,
    policy: &mut SavePolicy,
) -> Result<Option<PathBuf>, ConfigError> {
    let SavePolicy::File {
        path,
        overwrite_fresh,
    } = policy
    else {
        return Ok(None);
    };
    let target_path = path.as_deref().ok_or_else(|| {
        ConfigError::new("cannot determine config path: neither XDG_CONFIG_HOME nor HOME is set")
    })?;
    let updated_cfg = snapshot_to_config(snapshot, overrides.themes.clone(), overrides);
    if *overwrite_fresh {
        updated_cfg.save_fresh_to_path(target_path)?;
        *overwrite_fresh = false;
    } else {
        updated_cfg.save_to_path(target_path)?;
    }
    Ok(Some(target_path.to_path_buf()))
}

fn save_action_feedback(
    snapshot: &ConfigSnapshot,
    overrides: &SaveOverrides,
    policy: &mut SavePolicy,
) -> ConfigFeedback {
    match save_snapshot_with_policy(snapshot, overrides, policy) {
        Ok(Some(path)) => ConfigFeedback {
            message: format!("Saved to {}", path.display()),
            is_error: false,
        },
        Ok(None) => ConfigFeedback {
            message: "Clean mode: config saving disabled".to_owned(),
            is_error: true,
        },
        Err(err) => ConfigFeedback {
            message: format!("Save failed: {err}"),
            is_error: true,
        },
    }
}

fn build_initial_config_ui(
    cfg: &Config,
    cli_nodes_override: bool,
    cli_interval: Option<f64>,
    cli_theme: Option<&str>,
    nodes: &[EffectiveNode],
) -> ConfigUiState {
    let initial_snapshot_nodes: Vec<ConfigNodeEntry> = if cli_nodes_override {
        nodes
            .iter()
            .map(|n| ConfigNodeEntry {
                name: n.id.as_str().to_owned(),
                host: n.host.clone(),
                enabled: true,
                interval_secs: None,
                tier: to_config_tier(n.tier),
                color: n.color,
            })
            .collect()
    } else {
        cfg.nodes
            .iter()
            .map(|n| ConfigNodeEntry {
                name: n.name.clone(),
                host: n.host.clone(),
                enabled: n.enabled,
                interval_secs: n.interval_secs,
                tier: to_config_tier(n.tier),
                color: n.color,
            })
            .collect()
    };

    let initial_snapshot = ConfigSnapshot {
        interval_secs: cli_interval.unwrap_or(cfg.interval_secs),
        theme: cli_theme.map(str::to_owned).or_else(|| cfg.theme.clone()),
        palette: cfg.palette.clone(),
        nodes: initial_snapshot_nodes,
        view: cfg.view.clone(),
    };

    let discovery = default_ssh_dir()
        .map(|dir| discover_ssh_suggestions(&dir, &[]))
        .unwrap_or_default();
    let suggestions: Vec<SshSuggestionItem> = discovery
        .suggestions
        .into_iter()
        .map(|s| SshSuggestionItem {
            host: s.host,
            source_label: s.detail,
        })
        .collect();
    ConfigUiState::new(initial_snapshot, suggestions, discovery.hashed_count)
}

struct ConfigSaveState {
    prev_nodes: Vec<ConfigNodeEntry>,
    overrides: SaveOverrides,
    policy: SavePolicy,
}

async fn run_config_manager(
    mut session_manager: SessionManager,
    mut config_action_rx: mpsc::UnboundedReceiver<ConfigAction>,
    tx: mpsc::Sender<NodeEvent>,
    scan_targets_tx: watch::Sender<Vec<ScanTarget>>,
    config_feedback_tx: watch::Sender<Option<ConfigFeedback>>,
    mut state: ConfigSaveState,
) -> ConfigSaveState {
    while let Some(action) = config_action_rx.recv().await {
        match action {
            ConfigAction::Apply(snapshot) => {
                if snapshot.nodes != state.prev_nodes {
                    state.overrides.file_nodes = None;
                    state.prev_nodes.clone_from(&snapshot.nodes);
                }
                let specs = snapshot_to_managed_specs(&snapshot);
                session_manager.reconcile(&specs, |spec| NodeTransport::for_host(&spec.host), &tx);
                let targets = snapshot_to_scan_targets(&snapshot);
                let _ = scan_targets_tx.send(targets);
            }
            ConfigAction::Save(snapshot) => {
                let feedback = save_action_feedback(&snapshot, &state.overrides, &mut state.policy);
                let _ = config_feedback_tx.send(Some(feedback));
            }
        }
    }
    state
}

struct ScanManagers {
    proc_visible_tx: watch::Sender<bool>,
    cgroup_visible_tx: watch::Sender<bool>,
    proc_task: tokio::task::JoinHandle<()>,
    cgroup_task: tokio::task::JoinHandle<()>,
}

fn spawn_scan_managers(
    scan_targets_rx: watch::Receiver<Vec<ScanTarget>>,
    tx: &mpsc::Sender<NodeEvent>,
) -> ScanManagers {
    let (proc_visible_tx, proc_visible_rx) = watch::channel(false);
    let proc_tx = tx.clone();
    let proc_targets_rx = scan_targets_rx.clone();
    let proc_task = tokio::spawn(async move {
        run_proc_scan_manager_dynamic(
            proc_targets_rx,
            |target| NodeTransport::for_host(&target.host),
            proc_tx,
            proc_visible_rx,
        )
        .await;
    });

    let (cgroup_visible_tx, cgroup_visible_rx) = watch::channel(false);
    let cgroup_tx = tx.clone();
    let cgroup_task = tokio::spawn(async move {
        run_cgroup_scan_manager_dynamic(
            scan_targets_rx,
            |target| NodeTransport::for_host(&target.host),
            cgroup_tx,
            cgroup_visible_rx,
        )
        .await;
    });

    ScanManagers {
        proc_visible_tx,
        cgroup_visible_tx,
        proc_task,
        cgroup_task,
    }
}

async fn finish_tui_exit_save(
    tui_state: &mut TuiState,
    config_manager_task: tokio::task::JoinHandle<ConfigSaveState>,
    fallback_overrides: SaveOverrides,
    fallback_policy: SavePolicy,
) {
    tui_state.close_config_action_tx();
    let mut final_state = config_manager_task.await.unwrap_or(ConfigSaveState {
        prev_nodes: Vec::new(),
        overrides: fallback_overrides,
        policy: fallback_policy,
    });
    let mut final_snapshot = tui_state.config_ui.snapshot.clone();
    final_snapshot.view = tui_state.view_snapshot();
    if let Err(err) = save_snapshot_with_policy(
        &final_snapshot,
        &final_state.overrides,
        &mut final_state.policy,
    ) {
        eprintln!("warning: failed to save config: {err}");
    }
}

async fn run_tui_mode(
    cfg: Config,
    save_policy: SavePolicy,
    cli_nodes_override: bool,
    cli_interval: Option<f64>,
    cli_theme: Option<String>,
    nodes: Vec<EffectiveNode>,
    theme: Theme,
) -> ExitCode {
    let tui_nodes: Vec<NodeId> = nodes.iter().map(|n| n.id.clone()).collect();
    let node_colors: HashMap<NodeId, ThemeColor> = nodes
        .iter()
        .filter_map(|n| n.color.map(|c| (n.id.clone(), c)))
        .collect();
    let config_ui = build_initial_config_ui(
        &cfg,
        cli_nodes_override,
        cli_interval,
        cli_theme.as_deref(),
        &nodes,
    );
    let initial_nodes = config_ui.snapshot.nodes.clone();

    let (tx, rx) = mpsc::channel::<NodeEvent>(64 * tui_nodes.len().max(1));
    let initial_specs: Vec<ManagedNodeSpec> = nodes
        .iter()
        .map(|n| ManagedNodeSpec {
            id: n.id.clone(),
            host: n.host.clone(),
            interval_secs: n.interval_secs,
            tier: n.tier,
        })
        .collect();
    let mut session_manager = SessionManager::new();
    session_manager.reconcile(
        &initial_specs,
        |spec| NodeTransport::for_host(&spec.host),
        &tx,
    );

    let initial_scan_targets: Vec<ScanTarget> = nodes
        .iter()
        .map(|n| ScanTarget {
            id: n.id.clone(),
            host: n.host.clone(),
            interval_secs: n.interval_secs,
        })
        .collect();
    let (scan_targets_tx, scan_targets_rx) = watch::channel(initial_scan_targets);
    let scans = spawn_scan_managers(scan_targets_rx, &tx);

    let (config_action_tx, config_action_rx) = mpsc::unbounded_channel::<ConfigAction>();
    let (config_feedback_tx, config_feedback_rx) = watch::channel::<Option<ConfigFeedback>>(None);
    let save_overrides = SaveOverrides {
        themes: cfg.themes.clone(),
        file_nodes: (cli_nodes_override && !cfg.nodes.is_empty()).then_some(cfg.nodes),
        interval: cli_interval.map(|cli| (cli, cfg.interval_secs)),
    };
    let initial_view = cfg.view;
    let custom_themes = cfg.themes;
    let initial_save_state = ConfigSaveState {
        prev_nodes: initial_nodes,
        overrides: save_overrides,
        policy: save_policy,
    };
    let fallback_overrides = initial_save_state.overrides.clone();
    let fallback_policy = initial_save_state.policy.clone();
    let config_manager_task = tokio::spawn(run_config_manager(
        session_manager,
        config_action_rx,
        tx,
        scan_targets_tx,
        config_feedback_tx,
        initial_save_state,
    ));

    let mut tui_state = TuiState::new(tui_nodes, theme)
        .with_custom_themes(custom_themes)
        .with_node_colors(node_colors)
        .with_config_ui(config_ui)
        .with_view_snapshot(initial_view)
        .with_cli_interval(cli_interval);
    tui_state.set_proc_visible_tx(scans.proc_visible_tx);
    tui_state.set_cgroup_visible_tx(scans.cgroup_visible_tx);
    tui_state.sync_scan_visibility();
    tui_state.set_config_action_tx(config_action_tx);
    tui_state.set_config_feedback_rx(config_feedback_rx);

    let res = run_tui(&mut tui_state, rx).await;
    scans.cgroup_task.abort();
    scans.proc_task.abort();

    match res {
        Ok(()) => {
            finish_tui_exit_save(
                &mut tui_state,
                config_manager_task,
                fallback_overrides,
                fallback_policy,
            )
            .await;
            ExitCode::SUCCESS
        }
        Err(err) => {
            config_manager_task.abort();
            eprintln!("error: TUI failed: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_transport_selects_local_for_loopback_addresses() {
        for local in [
            "localhost",
            "LOCALHOST",
            "127.0.0.1",
            "127.0.1.5",
            "::1",
            "[::1]",
        ] {
            assert!(
                matches!(
                    NodeTransport::for_node(&NodeId::new(local)),
                    NodeTransport::Local(_)
                ),
                "expected LocalShTransport for {local}"
            );
        }

        for remote in ["node-a", "node-b.internal", "10.0.0.1", "2001:db8::1"] {
            assert!(
                matches!(
                    NodeTransport::for_node(&NodeId::new(remote)),
                    NodeTransport::Ssh { .. }
                ),
                "expected SshTransport for {remote}"
            );
        }
    }

    #[test]
    fn save_keeps_file_nodes_and_file_interval_under_cli_overrides() {
        let file_nodes = vec![NodeConfig {
            name: "node-a".into(),
            host: "node-a".into(),
            enabled: true,
            interval_secs: None,
            tier: from_config_tier(ConfigTier::Auto),
            color: None,
        }];
        let snapshot = ConfigSnapshot {
            interval_secs: 0.5,
            theme: None,
            palette: String::new(),
            nodes: vec![ConfigNodeEntry {
                name: "node-b".into(),
                host: "node-b".into(),
                enabled: true,
                interval_secs: None,
                tier: ConfigTier::Auto,
                color: None,
            }],
            view: ct_tui::ViewStateSnapshot::default(),
        };
        let overrides = SaveOverrides {
            themes: Vec::new(),
            file_nodes: Some(file_nodes),
            interval: Some((0.5, 2.0)),
        };
        let cfg = snapshot_to_config(&snapshot, Vec::new(), &overrides);
        assert_eq!(cfg.nodes.len(), 1);
        assert_eq!(cfg.nodes[0].name, "node-a");
        assert!((cfg.interval_secs - 2.0).abs() < f64::EPSILON);
    }

    #[test]
    fn cli_nodes_without_existing_config_persists_cli_nodes() {
        let cfg_from_disk = Config::default();
        let cli_nodes_override = true;
        let file_nodes =
            (cli_nodes_override && !cfg_from_disk.nodes.is_empty()).then_some(cfg_from_disk.nodes);
        assert!(file_nodes.is_none());

        let snapshot = ConfigSnapshot {
            nodes: vec![
                ConfigNodeEntry {
                    name: "node-a".into(),
                    host: "node-a".into(),
                    enabled: true,
                    interval_secs: None,
                    tier: ConfigTier::Auto,
                    color: None,
                },
                ConfigNodeEntry {
                    name: "node-b".into(),
                    host: "node-b".into(),
                    enabled: true,
                    interval_secs: None,
                    tier: ConfigTier::Auto,
                    color: None,
                },
            ],
            ..ConfigSnapshot::default()
        };
        let overrides = SaveOverrides {
            themes: Vec::new(),
            file_nodes,
            interval: None,
        };
        let saved = snapshot_to_config(&snapshot, Vec::new(), &overrides);
        assert_eq!(saved.nodes.len(), 2);
        assert_eq!(saved.nodes[0].name, "node-a");
        assert_eq!(saved.nodes[1].name, "node-b");
    }

    #[test]
    fn clean_and_reset_save_policies_behave_as_specified() {
        let dir = std::env::temp_dir().join(format!(
            "clustertop-main-policy-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create dir");
        let cfg_path = dir.join("config.toml");

        let snapshot = ConfigSnapshot {
            theme: Some("nord".to_owned()),
            ..ConfigSnapshot::default()
        };
        let overrides = SaveOverrides::default();

        let mut clean_policy = SavePolicy::Clean;
        let clean_fb = save_action_feedback(&snapshot, &overrides, &mut clean_policy);
        assert_eq!(clean_fb.message, "Clean mode: config saving disabled");
        assert!(clean_fb.is_error);
        assert!(!cfg_path.exists());

        std::fs::write(&cfg_path, "# stale\nold_unknown = true\n").expect("write stale");
        let mut reset_policy = SavePolicy::File {
            path: Some(cfg_path.clone()),
            overwrite_fresh: true,
        };
        let reset_fb = save_action_feedback(&snapshot, &overrides, &mut reset_policy);
        assert!(!reset_fb.is_error, "{}", reset_fb.message);
        assert_eq!(
            reset_policy,
            SavePolicy::File {
                path: Some(cfg_path.clone()),
                overwrite_fresh: false,
            }
        );
        let written = std::fs::read_to_string(&cfg_path).expect("read reset config");
        assert!(!written.contains("old_unknown"));
        assert!(written.contains("theme = \"nord\""));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_clean_conflicts_with_config_and_reset() {
        assert!(Cli::try_parse_from(["clustertop", "--clean", "-c", "lab"]).is_err());
        assert!(Cli::try_parse_from(["clustertop", "--clean", "--reset"]).is_err());
        let parsed = Cli::try_parse_from(["clustertop", "-c", "homelab", "--reset"])
            .expect("-c and --reset may combine");
        assert_eq!(parsed.config.as_deref(), Some("homelab"));
        assert!(parsed.reset);
    }

    struct MainTempDir(PathBuf);

    impl MainTempDir {
        fn new(label: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "clustertop-main-test-{label}-{}-{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for MainTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn spawn_exit_save_harness(
        cfg: &Config,
        policy: SavePolicy,
        cli_nodes: &[String],
        cli_interval: Option<f64>,
        cli_theme: Option<&str>,
    ) -> (
        TuiState,
        mpsc::UnboundedSender<ConfigAction>,
        tokio::task::JoinHandle<ConfigSaveState>,
        SaveOverrides,
        SavePolicy,
        mpsc::Receiver<NodeEvent>,
    ) {
        let effective_nodes = cfg.resolve_nodes(cli_nodes, cli_interval);
        let cli_nodes_override = cli_nodes.iter().any(|s| !s.trim().is_empty());
        let theme = cfg.resolve_theme(cli_theme).expect("resolve theme");
        let tui_nodes: Vec<NodeId> = effective_nodes.iter().map(|n| n.id.clone()).collect();
        let config_ui = build_initial_config_ui(
            cfg,
            cli_nodes_override,
            cli_interval,
            cli_theme,
            &effective_nodes,
        );
        let initial_nodes = config_ui.snapshot.nodes.clone();

        let (tx, rx) = mpsc::channel::<NodeEvent>(32);
        let (_scan_targets_tx, scan_targets_rx) = watch::channel(Vec::new());
        let (config_action_tx, config_action_rx) = mpsc::unbounded_channel::<ConfigAction>();
        let (config_feedback_tx, config_feedback_rx) =
            watch::channel::<Option<ConfigFeedback>>(None);
        let save_overrides = SaveOverrides {
            themes: cfg.themes.clone(),
            file_nodes: (cli_nodes_override && !cfg.nodes.is_empty()).then_some(cfg.nodes.clone()),
            interval: cli_interval.map(|cli| (cli, cfg.interval_secs)),
        };
        let initial_save_state = ConfigSaveState {
            prev_nodes: initial_nodes,
            overrides: save_overrides.clone(),
            policy: policy.clone(),
        };
        let config_manager_task = tokio::spawn(run_config_manager(
            SessionManager::new(),
            config_action_rx,
            tx,
            scan_targets_rx_to_tx(scan_targets_rx),
            config_feedback_tx,
            initial_save_state,
        ));

        let mut tui_state = TuiState::new(tui_nodes, theme)
            .with_custom_themes(cfg.themes.clone())
            .with_config_ui(config_ui)
            .with_view_snapshot(cfg.view.clone())
            .with_cli_interval(cli_interval);
        let action_tx_clone = config_action_tx.clone();
        tui_state.set_config_action_tx(config_action_tx);
        tui_state.set_config_feedback_rx(config_feedback_rx);

        (
            tui_state,
            action_tx_clone,
            config_manager_task,
            save_overrides,
            policy,
            rx,
        )
    }

    fn scan_targets_rx_to_tx(
        _rx: watch::Receiver<Vec<ScanTarget>>,
    ) -> watch::Sender<Vec<ScanTarget>> {
        watch::channel(Vec::new()).0
    }

    #[tokio::test]
    async fn exit_save_writes_cli_nodes_when_no_config_existed_and_persists_theme_and_view() {
        let dir = MainTempDir::new("new-cli-nodes");
        let cfg_path = dir.path().join("clustertop/homelab.toml");
        let cfg = Config::default();
        let policy = SavePolicy::File {
            path: Some(cfg_path.clone()),
            overwrite_fresh: false,
        };
        let cli_nodes = vec!["node-a".to_owned(), "node-b".to_owned()];

        let (mut tui_state, action_tx, task, fb_ov, fb_pol, _rx) =
            spawn_exit_save_harness(&cfg, policy, &cli_nodes, None, None);
        drop(action_tx);

        // Cycle theme and toggle CPU mode + processes.
        tui_state.cycle_theme();
        let expected_theme = tui_state.theme.name.clone();
        tui_state.toggle_cpu_mode();
        tui_state.toggle_processes();

        finish_tui_exit_save(&mut tui_state, task, fb_ov, fb_pol).await;

        let reloaded = clustertop::config::load_config(Some(&cfg_path)).expect("reload saved");
        let hosts: Vec<&str> = reloaded.nodes.iter().map(|n| n.host.as_str()).collect();
        assert_eq!(hosts, vec!["node-a", "node-b"]);
        assert_eq!(reloaded.theme.as_deref(), Some(expected_theme.as_str()));
        assert_eq!(
            reloaded.view.cpu_mode,
            ct_tui::CpuViewMode::NormalizedPerNode
        );
        assert!(reloaded.view.show_processes);
    }

    #[tokio::test]
    async fn cli_n_temp_preserves_existing_file_nodes_unless_edited_in_config_tab() {
        let dir = MainTempDir::new("preserve-file-nodes");
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            "# keep comment\nversion = 1\ncustom_key = \"keep\"\n\n[[node]]\nname = \"saved-a\"\nhost = \"node-saved\"\n",
        )
        .expect("write initial");

        let cfg = clustertop::config::load_config(Some(&cfg_path)).expect("load initial");
        let policy = SavePolicy::File {
            path: Some(cfg_path.clone()),
            overwrite_fresh: false,
        };
        let cli_nodes = vec!["temp".to_owned()];

        // Case 1: no node edits in Config tab -> existing file nodes preserved.
        let (mut tui_state, action_tx, task, fb_ov, fb_pol, _rx) =
            spawn_exit_save_harness(&cfg, policy.clone(), &cli_nodes, None, None);
        drop(action_tx);
        tui_state.cycle_theme();
        let cycled_theme = tui_state.theme.name.clone();
        finish_tui_exit_save(&mut tui_state, task, fb_ov, fb_pol).await;

        let after_no_edit = clustertop::config::load_config(Some(&cfg_path)).expect("reload 1");
        assert_eq!(after_no_edit.nodes.len(), 1);
        assert_eq!(after_no_edit.nodes[0].host, "node-saved");
        assert_eq!(after_no_edit.theme.as_deref(), Some(cycled_theme.as_str()));
        let text = std::fs::read_to_string(&cfg_path).expect("read text");
        assert!(text.contains("# keep comment"));
        assert!(text.contains("custom_key = \"keep\""));

        // Case 2: edit nodes via ConfigAction::Apply -> edited list is saved.
        let (mut tui_state2, action_tx2, task2, fb_ov2, fb_pol2, _rx2) =
            spawn_exit_save_harness(&cfg, policy, &cli_nodes, None, None);
        tui_state2.config_ui.snapshot.nodes[0].enabled = false;
        action_tx2
            .send(ConfigAction::Apply(tui_state2.config_ui.snapshot.clone()))
            .expect("send Apply");
        drop(action_tx2);
        finish_tui_exit_save(&mut tui_state2, task2, fb_ov2, fb_pol2).await;

        let after_edit = clustertop::config::load_config(Some(&cfg_path)).expect("reload 2");
        assert_eq!(after_edit.nodes.len(), 1);
        assert_eq!(after_edit.nodes[0].host, "temp");
        assert!(!after_edit.nodes[0].enabled);
    }

    #[tokio::test]
    async fn exit_save_respects_clean_and_reset_policies() {
        let dir = MainTempDir::new("clean-reset-exit");
        let cfg_path = dir.path().join("config.toml");
        let initial_body = "# stale comment\nversion = 1\ntheme = \"dracula\"\nunknown_key = 42\n\n[[node]]\nhost = \"stale-node\"\n\n[view]\nshow_processes = true\n";
        std::fs::write(&cfg_path, initial_body).expect("write initial");

        // Clean mode never touches disk on exit.
        let cfg = Config::default();
        let (mut clean_state, clean_tx, clean_task, clean_ov, clean_pol, _rx1) =
            spawn_exit_save_harness(&cfg, SavePolicy::Clean, &[], None, None);
        drop(clean_tx);
        clean_state.cycle_theme();
        finish_tui_exit_save(&mut clean_state, clean_task, clean_ov, clean_pol).await;
        assert_eq!(
            std::fs::read_to_string(&cfg_path).expect("read after clean"),
            initial_body
        );

        // Reset mode overwrites cleanly with defaults + CLI flags.
        let reset_policy = SavePolicy::File {
            path: Some(cfg_path.clone()),
            overwrite_fresh: true,
        };
        let cli_nodes = vec!["node-a".to_owned()];
        let (mut reset_state, reset_tx, reset_task, reset_ov, reset_pol, _rx2) =
            spawn_exit_save_harness(
                &Config::default(),
                reset_policy,
                &cli_nodes,
                None,
                Some("nord"),
            );
        drop(reset_tx);
        finish_tui_exit_save(&mut reset_state, reset_task, reset_ov, reset_pol).await;

        let written = std::fs::read_to_string(&cfg_path).expect("read after reset");
        assert!(!written.contains("stale comment"), "{written}");
        assert!(!written.contains("unknown_key"), "{written}");
        assert!(!written.contains("stale-node"), "{written}");
        let reloaded = clustertop::config::load_config(Some(&cfg_path)).expect("reload reset");
        assert_eq!(reloaded.theme.as_deref(), Some("nord"));
        assert_eq!(reloaded.nodes.len(), 1);
        assert_eq!(reloaded.nodes[0].host, "node-a");
        assert!(!reloaded.view.show_processes);
    }
}

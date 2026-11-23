//! CLI entrypoint for `clustertop`.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use clustertop::config::{
    load_config, resolve_writable_config_path, Config, EffectiveNode, NodeConfig, NodeTier,
    MAX_INTERVAL_SECS,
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
#[command(
    name = "clustertop",
    version,
    about = "Read-only multi-node TUI over SSH"
)]
struct Cli {
    /// Path to configuration file (overrides `XDG_CONFIG_HOME` / `~/.config`).
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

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

    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: failed to start async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    rt.block_on(async_main(cli))
}

async fn async_main(cli: Cli) -> ExitCode {
    let cfg = match load_config(cli.config.as_deref()) {
        Ok(cfg) => cfg,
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

    if !cli.once {
        return run_tui_mode(
            cfg,
            cli.config,
            !cli.nodes.is_empty(),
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
    /// File nodes to keep when `-n` replaced the node list at runtime.
    file_nodes: Option<Vec<NodeConfig>>,
    /// `(cli_interval, file_interval)`: a CLI-only interval is saved as the file value.
    interval: Option<(f64, f64)>,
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

async fn run_config_manager(
    mut session_manager: SessionManager,
    mut config_action_rx: mpsc::UnboundedReceiver<ConfigAction>,
    tx: mpsc::Sender<NodeEvent>,
    scan_targets_tx: watch::Sender<Vec<ScanTarget>>,
    config_feedback_tx: watch::Sender<Option<ConfigFeedback>>,
    explicit_config: Option<PathBuf>,
    save_overrides: SaveOverrides,
) {
    while let Some(action) = config_action_rx.recv().await {
        match action {
            ConfigAction::Apply(snapshot) => {
                let specs = snapshot_to_managed_specs(&snapshot);
                session_manager.reconcile(&specs, |spec| NodeTransport::for_host(&spec.host), &tx);
                let targets = snapshot_to_scan_targets(&snapshot);
                let _ = scan_targets_tx.send(targets);
            }
            ConfigAction::Save(snapshot) => {
                let updated_cfg =
                    snapshot_to_config(&snapshot, save_overrides.themes.clone(), &save_overrides);
                let feedback = match resolve_writable_config_path(explicit_config.as_deref())
                    .and_then(|path| updated_cfg.save_to_path(&path).map(|()| path))
                {
                    Ok(path) => ConfigFeedback {
                        message: format!("Saved to {}", path.display()),
                        is_error: false,
                    },
                    Err(err) => ConfigFeedback {
                        message: format!("Save failed: {err}"),
                        is_error: true,
                    },
                };
                let _ = config_feedback_tx.send(Some(feedback));
            }
        }
    }
}

async fn run_tui_mode(
    cfg: Config,
    explicit_config: Option<PathBuf>,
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

    let (proc_visible_tx, proc_visible_rx) = watch::channel(false);
    let proc_tx = tx.clone();
    let proc_targets_rx = scan_targets_rx.clone();
    let proc_manager_task = tokio::spawn(async move {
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
    let cgroup_manager_task = tokio::spawn(async move {
        run_cgroup_scan_manager_dynamic(
            scan_targets_rx,
            |target| NodeTransport::for_host(&target.host),
            cgroup_tx,
            cgroup_visible_rx,
        )
        .await;
    });

    let (config_action_tx, config_action_rx) = mpsc::unbounded_channel::<ConfigAction>();
    let (config_feedback_tx, config_feedback_rx) = watch::channel::<Option<ConfigFeedback>>(None);
    let save_overrides = SaveOverrides {
        themes: cfg.themes.clone(),
        file_nodes: cli_nodes_override.then(|| cfg.nodes.clone()),
        interval: cli_interval.map(|cli| (cli, cfg.interval_secs)),
    };
    let custom_themes = cfg.themes;
    let config_manager_task = tokio::spawn(run_config_manager(
        session_manager,
        config_action_rx,
        tx,
        scan_targets_tx,
        config_feedback_tx,
        explicit_config,
        save_overrides,
    ));

    let mut tui_state = TuiState::new(tui_nodes, theme)
        .with_custom_themes(custom_themes)
        .with_node_colors(node_colors)
        .with_config_ui(config_ui);
    tui_state.set_proc_visible_tx(proc_visible_tx);
    tui_state.set_cgroup_visible_tx(cgroup_visible_tx);
    tui_state.set_config_action_tx(config_action_tx);
    tui_state.set_config_feedback_rx(config_feedback_rx);

    let res = run_tui(&mut tui_state, rx).await;
    config_manager_task.abort();
    cgroup_manager_task.abort();
    proc_manager_task.abort();

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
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
}

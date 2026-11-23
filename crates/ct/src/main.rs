//! CLI entrypoint for `clustertop`.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use clustertop::config::{load_config, EffectiveNode, MAX_INTERVAL_SECS};
use clustertop::headless::{all_succeeded, collect_once_with_intervals, OnceTarget};
use clustertop::session::{
    run_cgroup_scan_manager, run_node_session, run_proc_scan_manager, SessionConfig,
};
use clustertop::transport::{LocalShTransport, SpawnedProbe, SshTransport, Transport};
use ct_proto::{NodeId, NodeState};
use ct_tui::{run_tui, Theme, TuiState};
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

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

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
        return run_tui_mode(effective_nodes, global_interval, theme, cfg.themes).await;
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

async fn run_tui_mode(
    nodes: Vec<EffectiveNode>,
    global_interval_secs: f64,
    theme: Theme,
    custom_themes: Vec<Theme>,
) -> ExitCode {
    let tui_nodes: Vec<NodeId> = nodes.iter().map(|n| n.id.clone()).collect();
    let host_map: HashMap<NodeId, String> = nodes
        .iter()
        .map(|n| (n.id.clone(), n.host.clone()))
        .collect();

    let (tx, rx) = mpsc::channel(64 * tui_nodes.len().max(1));
    let mut session_tasks = Vec::with_capacity(nodes.len());
    for node in &nodes {
        let node_id = node.id.clone();
        let host = node.host.clone();
        let session_config = SessionConfig::new(node.interval_secs);
        let tx_clone = tx.clone();
        session_tasks.push(tokio::spawn(async move {
            run_node_session(
                node_id,
                NodeTransport::for_host(&host),
                session_config,
                tx_clone,
            )
            .await;
        }));
    }
    let (proc_visible_tx, proc_visible_rx) = watch::channel(false);
    let proc_tx = tx.clone();
    let proc_nodes = tui_nodes.clone();
    let proc_config = SessionConfig::new(global_interval_secs);
    let proc_host_map = host_map.clone();
    let proc_manager_task = tokio::spawn(async move {
        run_proc_scan_manager(
            proc_nodes,
            move |id| {
                proc_host_map.get(id).map_or_else(
                    || NodeTransport::for_host(id.as_str()),
                    |host| NodeTransport::for_host(host),
                )
            },
            proc_config,
            proc_tx,
            proc_visible_rx,
        )
        .await;
    });
    let (cgroup_visible_tx, cgroup_visible_rx) = watch::channel(false);
    let cgroup_tx = tx.clone();
    let cgroup_nodes = tui_nodes.clone();
    let cgroup_config = SessionConfig::new(global_interval_secs);
    let cgroup_manager_task = tokio::spawn(async move {
        run_cgroup_scan_manager(
            cgroup_nodes,
            move |id| {
                host_map.get(id).map_or_else(
                    || NodeTransport::for_host(id.as_str()),
                    |host| NodeTransport::for_host(host),
                )
            },
            cgroup_config,
            cgroup_tx,
            cgroup_visible_rx,
        )
        .await;
    });
    drop(tx);

    let mut tui_state = TuiState::new(tui_nodes, theme).with_custom_themes(custom_themes);
    tui_state.set_proc_visible_tx(proc_visible_tx);
    tui_state.set_cgroup_visible_tx(cgroup_visible_tx);
    let res = run_tui(&mut tui_state, rx).await;
    cgroup_manager_task.abort();
    proc_manager_task.abort();
    for task in session_tasks {
        task.abort();
    }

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
}

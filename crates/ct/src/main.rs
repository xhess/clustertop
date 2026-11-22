//! CLI entrypoint for `clustertop`.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use clustertop::headless::{all_succeeded, collect_once};
use clustertop::session::{run_node_session, run_proc_scan_manager, SessionConfig};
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
    /// Target node hostnames or SSH aliases (comma-separated or repeatable).
    #[arg(short = 'n', long = "nodes", value_delimiter = ',')]
    nodes: Vec<String>,

    /// Sampling interval in seconds (> 0).
    #[arg(long, default_value_t = 2.0, value_parser = parse_positive_interval)]
    interval: f64,

    /// Collect one sample per node and exit.
    #[arg(long)]
    once: bool,

    /// Emit machine-readable JSON output (with --once).
    #[arg(long)]
    json: bool,

    /// Color theme name (btop-default, nord, gruvbox, dracula, catppuccin-mocha).
    #[arg(long, default_value = "btop-default")]
    theme: String,
}

#[derive(Debug, Clone, Copy)]
enum NodeTransport {
    Local(LocalShTransport),
    Ssh(SshTransport),
}

impl NodeTransport {
    fn for_node(node: &NodeId) -> Self {
        if is_local_node(node.as_str()) {
            Self::Local(LocalShTransport)
        } else {
            Self::Ssh(SshTransport)
        }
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
            Self::Ssh(t) => t.spawn_script(node, script, interval_secs),
        }
    }
}

const MAX_INTERVAL_SECS: f64 = 86_400.0;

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

    let Some(theme) = Theme::builtin(&cli.theme) else {
        eprintln!(
            "error: unknown theme '{}' (available: {})",
            cli.theme,
            Theme::builtin_names().join(", ")
        );
        return ExitCode::from(2);
    };

    let nodes: Vec<NodeId> = cli
        .nodes
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(NodeId::from)
        .collect();

    if !cli.once {
        return run_tui_mode(nodes, cli.interval, theme).await;
    }

    if nodes.is_empty() {
        eprintln!("error: --once requires at least one node via -n/--nodes");
        return ExitCode::from(2);
    }

    let timeout = Duration::try_from_secs_f64((cli.interval * 5.0).max(15.0))
        .unwrap_or(Duration::from_secs(3600));
    let results = collect_once(&nodes, cli.interval, timeout, NodeTransport::for_node).await;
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

async fn run_tui_mode(nodes: Vec<NodeId>, interval_secs: f64, theme: Theme) -> ExitCode {
    let mut tui_nodes = Vec::new();
    for n in nodes {
        if !tui_nodes.contains(&n) {
            tui_nodes.push(n);
        }
    }
    if tui_nodes.is_empty() {
        tui_nodes.push(NodeId::from("localhost"));
    }
    let (tx, rx) = mpsc::channel(64 * tui_nodes.len().max(1));
    let config = SessionConfig::new(interval_secs);
    let mut session_tasks = Vec::with_capacity(tui_nodes.len());
    for session_node in &tui_nodes {
        let node_clone = session_node.clone();
        let tx_clone = tx.clone();
        session_tasks.push(tokio::spawn(async move {
            run_node_session(
                node_clone.clone(),
                NodeTransport::for_node(&node_clone),
                config,
                tx_clone,
            )
            .await;
        }));
    }
    let (proc_visible_tx, proc_visible_rx) = watch::channel(false);
    let proc_tx = tx.clone();
    let proc_nodes = tui_nodes.clone();
    let proc_manager_task = tokio::spawn(async move {
        run_proc_scan_manager(
            proc_nodes,
            NodeTransport::for_node,
            config,
            proc_tx,
            proc_visible_rx,
        )
        .await;
    });
    drop(tx);

    let mut tui_state = TuiState::new(tui_nodes, theme);
    tui_state.set_proc_visible_tx(proc_visible_tx);
    let res = run_tui(&mut tui_state, rx).await;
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
                    NodeTransport::Ssh(_)
                ),
                "expected SshTransport for {remote}"
            );
        }
    }
}

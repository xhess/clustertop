//! Integration tests for config loading, validation, and CLI precedence.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use clustertop::config::{load_config, Config};

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "clustertop-test-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn load_config_missing_default_returns_defaults() {
    let dir = unique_temp_dir("missing-default");
    // Ensure a missing default config via XDG_CONFIG_HOME returns Config::default()
    // by testing the binary with XDG_CONFIG_HOME pointing to an empty temp dir.
    let output = Command::new(env!("CARGO_BIN_EXE_clustertop"))
        .env("XDG_CONFIG_HOME", &dir)
        .args(["--once", "--json", "--interval", "1"])
        .output()
        .expect("run clustertop");

    let _ = fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "expected success with missing default config, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON output");
    let arr = parsed.as_array().expect("JSON array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["node"], "localhost");
}

#[test]
fn default_xdg_config_path_is_loaded_without_config_flag() {
    let dir = unique_temp_dir("xdg-default");
    let cfg_dir = dir.join("clustertop");
    fs::create_dir_all(&cfg_dir).expect("create xdg clustertop dir");
    fs::write(
        cfg_dir.join("config.toml"),
        r#"
version = 1
interval = "1s"

[[node]]
name = "xdg-local"
host = "localhost"
enabled = true
"#,
    )
    .expect("write default config.toml");

    let output = Command::new(env!("CARGO_BIN_EXE_clustertop"))
        .env("XDG_CONFIG_HOME", &dir)
        .args(["--once", "--json"])
        .output()
        .expect("run clustertop");

    let _ = fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("valid JSON output");
    let arr = parsed.as_array().expect("JSON array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["node"], "xdg-local");
}

#[test]
fn missing_explicit_config_exits_with_error() {
    let missing = std::env::temp_dir().join("clustertop-does-not-exist-987654.toml");
    let output = Command::new(env!("CARGO_BIN_EXE_clustertop"))
        .args(["--config", missing.to_str().unwrap(), "--once", "--json"])
        .output()
        .expect("run clustertop");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to read config file"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn config_enabled_nodes_and_custom_theme_work_in_once_json_and_cli_overrides() {
    let dir = unique_temp_dir("config-once");
    let cfg_path = dir.join("config.toml");
    let toml_body = r##"
version = 1
interval = "1s"
theme = "amber-dark"
palette = "okabe-ito"

[[node]]
name = "local-alias"
host = "localhost"
enabled = true
interval = "1s"
tier = "0"
color = "#E69F00"

[[node]]
name = "disabled-node"
host = "node-disabled"
enabled = false

[themes.amber-dark]
bg = "#111116"
fg = "#eeeeee"
border = "#4c566a"
title = "#ebcb8b"
title_accent = "#e69f00"
muted = "#7f849c"
status_up = "#50fa7b"
status_stale = "#f1fa8c"
status_down = "#ff5555"
cpu_line = "#ebcb8b"
mem_bar = "#98c379"
swap_bar = "#c678dd"
grad_low = "#4ec970"
grad_mid = "#e5c07b"
grad_high = "#e06c75"
"##;
    fs::write(&cfg_path, toml_body).expect("write config.toml");

    let loaded = load_config(Some(&cfg_path)).expect("load_config");
    assert_eq!(loaded, Config::from_toml_str(toml_body).unwrap());

    // 1) Config-driven run: skips disabled-node, runs local-alias via localhost.
    let output = Command::new(env!("CARGO_BIN_EXE_clustertop"))
        .args(["--config", cfg_path.to_str().unwrap(), "--once", "--json"])
        .output()
        .expect("run clustertop with config");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("valid JSON output");
    let arr = parsed.as_array().expect("JSON array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["node"], "local-alias");
    assert!(arr[0]["sample"].is_object());

    // 2) CLI -n and --theme override config file.
    let override_out = Command::new(env!("CARGO_BIN_EXE_clustertop"))
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "-n",
            "127.0.0.1",
            "--interval",
            "1",
            "--theme",
            "nord",
            "--once",
            "--json",
        ])
        .output()
        .expect("run clustertop with CLI overrides");
    assert!(
        override_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&override_out.stderr)
    );
    let override_json: serde_json::Value =
        serde_json::from_slice(&override_out.stdout).expect("valid JSON output");
    let override_arr = override_json.as_array().expect("JSON array");
    assert_eq!(override_arr.len(), 1);
    assert_eq!(override_arr[0]["node"], "127.0.0.1");

    // 3) Unknown CLI --theme fails cleanly.
    let bad_theme = Command::new(env!("CARGO_BIN_EXE_clustertop"))
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "--theme",
            "does-not-exist",
            "--once",
        ])
        .output()
        .expect("run clustertop with bad theme");
    assert!(!bad_theme.status.success());
    assert!(String::from_utf8_lossy(&bad_theme.stderr).contains("unknown theme"));

    let _ = fs::remove_dir_all(&dir);
}

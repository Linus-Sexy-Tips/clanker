// SPDX-License-Identifier: AGPL-3.0-or-later
use std::{fs, process::Command};
#[test]
fn heartbeat_and_missing_state() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat = dir.path().join("heartbeat");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_clanker-matrix"));
    cmd.env("CLANKER_HEARTBEAT_FILE", &heartbeat)
        .arg("--healthcheck");
    assert_eq!(cmd.status().unwrap().code(), Some(1));
    fs::write(&heartbeat, []).unwrap();
    assert!(cmd.status().unwrap().success());
    assert_eq!(
        cmd.env("CLANKER_HEARTBEAT_MAX_AGE", "0")
            .status()
            .unwrap()
            .code(),
        Some(1)
    );
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        include_str!("../../../clanker-matrix.example.toml")
            .replace("/data", dir.path().to_str().unwrap()),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_clanker-matrix"))
        .env_clear()
        .env("CLANKER_CONFIG", path)
        .env("MATRIX_ACCESS_TOKEN", "fake")
        .env("MATRIX_STORE_PASSPHRASE", "fake")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(78));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing Matrix store"));
    assert!(!dir.path().join("matrix").exists());
}

#[test]
fn startup_identifies_missing_config_and_secret_without_printing_values() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_clanker-matrix"));
    cmd.env_clear().env("CLANKER_CONFIG", &config).arg("init");
    let check = |cmd: &mut Command, reason: &str, kind: Option<&str>| {
        let output = cmd.output().unwrap();
        assert!(!output.status.success());
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(!text.contains("sensitive"));
        let report: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(report["reason"], reason);
        assert_eq!(report["io_kind"].as_str(), kind);
    };
    check(&mut cmd, "cannot read configuration file", Some("NotFound"));
    fs::write(
        &config,
        include_str!("../../../clanker-matrix.example.toml")
            .replace("/data", config.to_str().unwrap()),
    )
    .unwrap();
    check(&mut cmd, "missing MATRIX_ACCESS_TOKEN", None);
    cmd.env("MATRIX_ACCESS_TOKEN", "sensitive")
        .env("MATRIX_STORE_PASSPHRASE_FILE", dir.path().join("sensitive"));
    check(
        &mut cmd,
        "cannot read MATRIX_STORE_PASSPHRASE_FILE",
        Some("NotFound"),
    );
    cmd.env_remove("MATRIX_STORE_PASSPHRASE_FILE")
        .env("MATRIX_STORE_PASSPHRASE", "sensitive");
    check(
        &mut cmd,
        "cannot create Matrix data directory",
        Some("NotADirectory"),
    );
}

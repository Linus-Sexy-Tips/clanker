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

//! Black-box protocol contract. No provider, RPool profile, daemon or user file needed.
use serde_json::Value;
use std::process::{Command, Stdio};

/// A separate process is essential: production output macros differ from libtest.
fn request(words: &[&str], expected: i32) -> Value {
    let temp = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rpool"));
    cmd.env_clear()
        .current_dir(temp.path())
        .stdin(Stdio::null());
    #[cfg(windows)]
    for name in ["SystemRoot", "windir", "SystemDrive"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    let response = cmd
        .env("RPOOL_CONFIG_DIR", temp.path())
        .env("RPOOL_PROGRESS_PROTOCOL", "1")
        .args(words)
        .output()
        .unwrap();
    assert_eq!(response.status.code(), Some(expected));
    assert!(response.stderr.is_empty());
    let stdout = String::from_utf8(response.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1);
    assert!(!stdout.contains("redaction-sentinel"));
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(result["schema"], "rpool.assistant.v1");
    assert_eq!(result["exit_code"], expected);
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    result
}

#[test]
fn protocol_is_one_line_even_on_parse_errors_and_windows_style_paths() {
    let caps = request(
        &["--rclone=redaction-sentinel", "assistant", "capabilities"],
        0,
    );
    assert_eq!(caps["data"]["backup"]["routes_qualified"], false);
    let usage = request(
        &[
            "assistant",
            "organize",
            "apply",
            "--approval",
            "redaction-sentinel",
        ],
        2,
    );
    assert_eq!(usage["outcome"], "usage");
    let rejected = request(
        &[
            "assistant",
            "backup",
            "--pool",
            "tmp",
            "--name",
            "test",
            "create",
            r"C:\redaction-sentinel\資料",
        ],
        13,
    );
    assert_eq!(rejected["code"], "job_id_required");
    let fresh = request(&["assistant", "new-id"], 0);
    assert_eq!(fresh["data"]["id"].as_str().unwrap().len(), 32);
    assert_eq!(fresh["data"]["reserved"], false);
}

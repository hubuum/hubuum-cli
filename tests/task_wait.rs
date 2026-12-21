use std::fs::write;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::{json, Value};
use tempfile::tempdir;

// Two bootstrap reads followed by exactly one poll. The fixture listener
// closes immediately afterwards so cancellation or resubmission cannot succeed.
fn wait_for(status: &'static str) -> std::process::Output {
    let directory = tempdir().unwrap();
    let token = directory.path().join("token");
    write(&token, "fixture-token").unwrap();
    let config = directory.path().join("config.toml");
    write(&config, "[completion]\ndisable_api_related = true\n").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (polled, received) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        for index in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut header = Vec::new();
            let mut byte = [0];
            while !header.ends_with(b"\r\n\r\n") {
                assert_eq!(stream.read(&mut byte).unwrap(), 1);
                header.push(byte[0]);
            }
            let body = if index < 2 {
                json!({})
            } else {
                assert!(String::from_utf8(header).unwrap().starts_with("GET /api/v1/tasks/42 "));
                polled.send(()).unwrap();
                if status == "disconnect" {
                    return;
                }
                json!({"id":42,"kind":"export","status":status,
                       "acknowledged":false,
                       "task_identity":"00000000-0000-4000-8000-000000000001",
                       "created_at":"2026-12-01T09:00:00Z",
                       "progress":{"processed_items":0,"total_items":0,"success_items":0,"failed_items":0},
                       "links":{"task":"/api/v1/tasks/42","events":"/api/v1/tasks/42/events"}})
            }.to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let mut command = cargo_bin_cmd!("hubuum-cli");
    command
        .env("XDG_CONFIG_HOME", directory.path())
        .env("XDG_DATA_HOME", directory.path())
        .args([
            "--config",
            config.to_str().unwrap(),
            "--hostname",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--protocol",
            "http",
            "--token-file",
            token.to_str().unwrap(),
            "task",
            "wait",
            "42",
            "--timeout",
            "0",
            "--output",
            "json",
        ])
        .timeout(Duration::from_secs(15));
    let output = command.output().unwrap();
    received
        .recv_timeout(Duration::from_secs(1))
        .expect("missing task poll");
    server.join().unwrap();
    output
}

#[test]
fn wait_returns_the_task_record_without_fetching_the_artifact() {
    let result = wait_for("succeeded");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let task: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(task["id"], 42);
    assert_eq!(task["status"], "succeeded");
}

#[test]
fn local_timeout_retains_the_task_reference() {
    let result = wait_for("running");
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("task wait 42"), "{error}");
}

#[test]
fn waiting_is_nonterminal_even_with_an_older_sdk() {
    let result = wait_for("waiting");
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("task wait 42"), "{error}");
}

#[test]
fn disconnect_retains_the_task_reference() {
    let result = wait_for("disconnect");
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("task show 42"), "{error}");
}

#[test]
fn unsuccessful_wait_exits_with_an_error() {
    let result = wait_for("cancelled");
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("cancelled"), "{error}");
}

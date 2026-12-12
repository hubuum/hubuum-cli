use std::fs::{read_to_string, write};
use std::io::{Read, Write as _};
use std::net::TcpListener;
use std::thread;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use tempfile::tempdir;

#[test]
fn help_and_version_do_not_require_login() {
    cargo_bin_cmd!("hubuum-cli")
        .arg("--help")
        .assert()
        .success()
        .stdout(contains("hubuum-cli <command...>"));

    cargo_bin_cmd!("hubuum-cli")
        .arg("--version")
        .assert()
        .success()
        .stdout(contains(format!("v{}", env!("CARGO_PKG_VERSION"))));

    cargo_bin_cmd!("hubuum-cli")
        .arg("version")
        .assert()
        .success()
        .stdout(contains(format!("v{}", env!("CARGO_PKG_VERSION"))))
        .stdout(contains("Target"));

    cargo_bin_cmd!("hubuum-cli")
        .args(["version", "--output", "json"])
        .assert()
        .success()
        .stdout(contains("\"cli_version\""))
        .stdout(contains("\"target\""));
}

#[test]
fn self_update_help_and_invalid_options_do_not_require_server_login() {
    let directory = tempdir().unwrap();
    cargo_bin_cmd!("hubuum-cli")
        .env("XDG_CONFIG_HOME", directory.path())
        .args([
            "--hostname",
            "127.0.0.1",
            "--port",
            "1",
            "self-update",
            "--help",
        ])
        .assert()
        .success()
        .stdout(contains("SHA-256"))
        .stdout(contains("--check"));
    cargo_bin_cmd!("hubuum-cli")
        .env("XDG_CONFIG_HOME", directory.path())
        .args([
            "--hostname",
            "127.0.0.1",
            "--port",
            "1",
            "self-update",
            "--unknown",
        ])
        .assert()
        .failure()
        .stdout(contains("unknown"))
        .stdout(contains("ServerUnreachable").not());
}

#[test]
fn disabled_self_update_rejects_check_and_install_without_login() {
    let directory = tempdir().unwrap();
    let config = directory.path().join("config.toml");
    write(
        &config,
        "[self_update]\nenabled = false\ncheck_on_startup = true\n",
    )
    .unwrap();
    for options in [vec!["self-update"], vec!["self-update", "--check"]] {
        cargo_bin_cmd!("hubuum-cli")
            .arg("--config")
            .arg(&config)
            .args(["--hostname", "127.0.0.1", "--port", "1"])
            .args(options)
            .assert()
            .failure()
            .stdout(contains("self_update.enabled=false"))
            .stdout(contains("package manager"))
            .stdout(contains("ServerUnreachable").not());
    }
    cargo_bin_cmd!("hubuum-cli")
        .arg("--config")
        .arg(&config)
        .args(["self-update", "--help"])
        .assert()
        .success()
        .stdout(contains("self_update.check_on_startup"));
}

#[test]
fn self_update_configuration_can_be_persisted_and_unset() {
    let directory = tempdir().unwrap();
    let config = directory.path().join("config.toml");
    write(&config, "[settings]\nstore_on_server = true\n").unwrap();
    for (key, value) in [
        ("self_update.enabled", "false"),
        ("self_update.check_on_startup", "true"),
    ] {
        cargo_bin_cmd!("hubuum-cli")
            .arg("--config")
            .arg(&config)
            .args(["--hostname", "127.0.0.1", "--port", "1"])
            .args(["config", "set", "--key", key, "--value", value])
            .assert()
            .success();
        cargo_bin_cmd!("hubuum-cli")
            .arg("--config")
            .arg(&config)
            .args(["--hostname", "127.0.0.1", "--port", "1"])
            .args(["config", "show", "--key", key, "--output", "json"])
            .assert()
            .success()
            .stdout(contains(key))
            .stdout(contains(value));
    }
    let persisted: toml::Value = toml::from_str(&read_to_string(&config).unwrap()).unwrap();
    assert_eq!(persisted["self_update"]["enabled"].as_bool(), Some(false));
    assert_eq!(
        persisted["self_update"]["check_on_startup"].as_bool(),
        Some(true)
    );
    for key in ["self_update.enabled", "self_update.check_on_startup"] {
        cargo_bin_cmd!("hubuum-cli")
            .arg("--config")
            .arg(&config)
            .args(["--hostname", "127.0.0.1", "--port", "1"])
            .args(["config", "unset", "--key", key])
            .assert()
            .success();
    }
    let persisted: toml::Value = toml::from_str(&read_to_string(&config).unwrap()).unwrap();
    assert!(persisted
        .get("self_update")
        .is_none_or(|section| section.as_table().unwrap().is_empty()));
}

#[test]
fn self_update_environment_settings_work_and_one_shot_output_stays_clean() {
    let directory = tempdir().unwrap();
    cargo_bin_cmd!("hubuum-cli")
        .env("XDG_CONFIG_HOME", directory.path())
        .env("HUBUUM_CLI__SELF_UPDATE__ENABLED", "false")
        .args(["self-update", "--check"])
        .assert()
        .failure()
        .stdout(contains("self_update.enabled=false"));
    let output = cargo_bin_cmd!("hubuum-cli")
        .env("XDG_CONFIG_HOME", directory.path())
        .env("HUBUUM_CLI__SELF_UPDATE__ENABLED", "true")
        .env("HUBUUM_CLI__SELF_UPDATE__CHECK_ON_STARTUP", "true")
        .args(["version", "--output", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let _: serde_json::Value =
        serde_json::from_slice(&output).expect("only JSON, without an update notice");
}

#[test]
fn direct_help_and_config_paths_do_not_require_login() {
    cargo_bin_cmd!("hubuum-cli")
        .arg("help")
        .assert()
        .success()
        .stdout(contains("Available commands"));

    cargo_bin_cmd!("hubuum-cli")
        .args(["help", "pipe"])
        .assert()
        .success()
        .stdout(contains("grep os_version"))
        .stdout(contains("V 129.240"));

    cargo_bin_cmd!("hubuum-cli")
        .args(["help", "shell"])
        .assert()
        .success()
        .stdout(contains("Type a scope name"))
        .stdout(contains("next to fetch the next page"));

    cargo_bin_cmd!("hubuum-cli")
        .args(["config", "paths"])
        .assert()
        .success()
        .stdout(contains("System"))
        .stdout(contains("User"))
        .stdout(contains("Write"));

    cargo_bin_cmd!("hubuum-cli")
        .args(["help", "auth", "providers"])
        .assert()
        .success()
        .stdout(contains("without logging in"));

    cargo_bin_cmd!("hubuum-cli")
        .args(["help", "admin", "config"])
        .assert()
        .success()
        .stdout(contains("Secrets are redacted"));
}

#[test]
fn jsonpath_help_is_discoverable_without_login() {
    cargo_bin_cmd!("hubuum-cli")
        .arg("help")
        .assert()
        .success()
        .stdout(contains("help jsonpath"));

    cargo_bin_cmd!("hubuum-cli")
        .args(["help", "object", "show"])
        .assert()
        .success()
        .stdout(contains("help jsonpath"))
        .stdout(contains("JSONPath starts with '$'").not());

    cargo_bin_cmd!("hubuum-cli")
        .args(["help", "jsonpath"])
        .assert()
        .success()
        .stdout(contains("JSONPath starts with '$'"))
        .stdout(contains("--path '$.facts'"))
        .stdout(contains("--path '$.facts.network.interfaces[0].name'"))
        .stdout(contains("--path '$.facts.network.interfaces[*].name'"))
        .stdout(contains(
            "'.facts' and 'facts' become '$.facts', with a warning",
        ))
        .stdout(contains("--path only filters the text data display"));
}

#[test]
fn personal_aliases_expand_before_offline_detection_and_pipelines() {
    let directory = tempdir().expect("temporary directory");
    let config = directory.path().join("config.toml");
    write(
        &config,
        r#"
[aliases.quick-help]
command = "help | F Available"
description = "Show available top-level commands"
"#,
    )
    .expect("alias config should be written");

    cargo_bin_cmd!("hubuum-cli")
        .args([
            "--config",
            config.to_str().expect("UTF-8 config path"),
            "quick-help",
            "|",
            "C",
        ])
        .assert()
        .success()
        .stdout(contains("1"));

    cargo_bin_cmd!("hubuum-cli")
        .args([
            "--config",
            config.to_str().expect("UTF-8 config path"),
            "help",
            "quick-help",
        ])
        .assert()
        .success()
        .stdout(contains("Show available top-level commands"))
        .stdout(contains("help | F Available"));
}

#[test]
fn metrics_uses_the_configured_path_without_authentication() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("metrics listener should bind");
    let port = listener
        .local_addr()
        .expect("metrics listener should have an address")
        .port();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("metrics request should arrive");
        let mut request = Vec::new();
        let mut buffer = [0_u8; 4096];
        loop {
            let count = stream
                .read(&mut buffer)
                .expect("request should be readable");
            if count == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..count]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }

        let request = String::from_utf8(request).expect("request should be UTF-8");
        assert!(request.starts_with("GET /internal/metrics HTTP/1.1\r\n"));
        assert!(!request.to_ascii_lowercase().contains("authorization:"));

        let body = "# TYPE hubuum_up gauge\nhubuum_up 1\n";
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .expect("metrics response should be written");
    });

    cargo_bin_cmd!("hubuum-cli")
        .args([
            "--protocol",
            "http",
            "--hostname",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "metrics",
            "--path",
            "/internal/metrics",
        ])
        .assert()
        .success()
        .stdout(contains("# TYPE hubuum_up gauge"))
        .stdout(contains("hubuum_up 1"));

    server.join().expect("metrics server should finish");
}

#[test]
fn unreachable_server_fails_before_password_prompt() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("temporary listener should bind");
    let port = listener
        .local_addr()
        .expect("temporary listener should have an address")
        .port();
    drop(listener);
    let directory = tempdir().expect("temporary directory");

    cargo_bin_cmd!("hubuum-cli")
        .env("XDG_CONFIG_HOME", directory.path())
        .env("XDG_DATA_HOME", directory.path())
        .args([
            "--protocol",
            "http",
            "--hostname",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--username",
            "admin",
        ])
        .assert()
        .failure()
        .stderr(contains("ServerUnreachable").and(contains("Password for").not()));
}

#[test]
fn theme_preview_includes_a_dense_banded_table() {
    cargo_bin_cmd!("hubuum-cli")
        .args(["--color", "never", "theme", "preview", "rose-pink"])
        .assert()
        .success()
        .stdout(contains("Dense table with alternating row bands"))
        .stdout(contains("Name            | os_version   | status"))
        .stdout(contains("edge-gateway-01"))
        .stdout(contains("lab-console-07"));
}

#[test]
fn forced_table_colors_override_no_color_and_never_remains_unstyled() {
    let directory = tempdir().unwrap();
    let theme_file = directory.path().join("theme.toml");
    write(
        &theme_file,
        r#"
        [[theme]]
        name = "table-colors"
        [theme.roles]
        table_header = { fg = "ansi:magenta" }
        boolean_true = { fg = "ansi:blue" }
    "#,
    )
    .unwrap();
    for style in ["dense", "rounded"] {
        let output = cargo_bin_cmd!("hubuum-cli")
            .env("XDG_CONFIG_HOME", directory.path())
            .env("NO_COLOR", "1")
            .args([
                "--color",
                "always",
                "--table-style",
                style,
                "--theme",
                "table-colors",
                "--theme-file",
            ])
            .arg(&theme_file)
            .args(["config", "show"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let output = String::from_utf8(output).unwrap();
        let (header, boolean) = if style == "dense" {
            ("\x1b[35m", "\x1b[34m")
        } else {
            ("\x1b[38;5;5m", "\x1b[38;5;4m")
        };
        assert!(output.contains(header), "{style}: {output:?}");
        assert!(output.contains(boolean), "{style}: {output:?}");
        let output = cargo_bin_cmd!("hubuum-cli")
            .env("XDG_CONFIG_HOME", directory.path())
            .env("CLICOLOR_FORCE", "1")
            .args(["--color", "never", "--table-style", style, "config", "show"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        assert!(!output.contains(&0x1b));
    }
}

#[test]
fn direct_command_redirects_to_an_unstyled_file() {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("help.txt");

    cargo_bin_cmd!("hubuum-cli")
        .args(["help", ">", path.to_str().expect("UTF-8 path")])
        .assert()
        .success();

    let output = read_to_string(path).expect("redirected help");
    assert!(output.contains("Available commands"));
    assert!(!output.contains('\x1b'));
}

#[test]
fn direct_command_supports_each_redirects() {
    let dir = tempdir().expect("tempdir");
    let template = format!("each:{}/{{n}}.txt", dir.path().display());

    cargo_bin_cmd!("hubuum-cli")
        .args(["config", "show", ">", &template])
        .assert()
        .success();

    let first = read_to_string(dir.path().join("1.txt")).expect("first per-item redirect output");
    assert!(first.contains("key"));
}

#[test]
fn script_applies_successful_redirects_before_a_later_failure() {
    let dir = tempdir().expect("tempdir");
    let redirected = dir.path().join("help.txt");
    let script = dir.path().join("commands.hubuum");
    write(
        &script,
        format!(
            "help > {}\nhelp definitely-not-a-command\n",
            redirected.display()
        ),
    )
    .expect("script should be written");

    cargo_bin_cmd!("hubuum-cli")
        .args(["script", script.to_str().expect("UTF-8 script path")])
        .assert()
        .failure();

    let output =
        read_to_string(redirected).expect("the first command's redirect should already exist");
    assert!(output.contains("Available commands"));
}

#[test]
fn hidden_command_alias_still_works() {
    cargo_bin_cmd!("hubuum-cli")
        .args(["--command", "help"])
        .assert()
        .success()
        .stdout(contains("Available commands"));
}

#[test]
fn hidden_command_alias_supports_pipeline_stages() {
    cargo_bin_cmd!("hubuum-cli")
        .args(["--command", "help | grep Available | count"])
        .assert()
        .success()
        .stdout(contains("1"));
}

#[test]
fn direct_command_errors_exit_nonzero() {
    cargo_bin_cmd!("hubuum-cli")
        .args(["help", "definitely-not-a-command"])
        .assert()
        .failure()
        .stdout(contains("Command not found"));
}

#[test]
fn offline_config_show_supports_semantic_output_formats() {
    cargo_bin_cmd!("hubuum-cli")
        .args(["config", "show", "--output", "csv"])
        .assert()
        .success()
        .stdout(contains("key,value,source,detail"))
        .stdout(contains("output.format"));

    cargo_bin_cmd!("hubuum-cli")
        .args(["config", "show", "--output", "jsonl"])
        .assert()
        .success()
        .stdout(contains("\"key\":\"output.format\""));
}

#[test]
fn offline_config_show_supports_semantic_pipeline_projection() {
    for format in ["text", "json", "jsonl", "csv", "tsv"] {
        cargo_bin_cmd!("hubuum-cli")
            .args([
                "--command",
                &format!("config show --output {format} | F output | P key value | S key | L 1"),
            ])
            .assert()
            .success()
            .stdout(contains("key"))
            .stdout(contains("output."));
    }
}

#[test]
fn custom_text_responses_support_fields_and_all_output_formats_offline() {
    let directory = tempdir().unwrap();
    for (command, field, expected) in [
        (
            "version",
            "cli_version",
            format!("v{}", env!("CARGO_PKG_VERSION")),
        ),
        ("config paths", "user", "hubuum".to_string()),
        (
            "theme preview catppuccin-mocha",
            "name",
            "catppuccin-mocha".to_string(),
        ),
    ] {
        for format in ["text", "json", "jsonl", "csv", "tsv"] {
            cargo_bin_cmd!("hubuum-cli")
                .env("XDG_CONFIG_HOME", directory.path())
                .args([
                    "--hostname",
                    "127.0.0.1",
                    "--port",
                    "1",
                    "--command",
                    &format!("{command} --output {format} | P {field}"),
                ])
                .assert()
                .success()
                .stdout(contains(&expected));
        }
    }
    let target = directory.path().join("{name}.json");
    cargo_bin_cmd!("hubuum-cli")
        .env("XDG_CONFIG_HOME", directory.path())
        .args([
            "--command",
            &format!(
                "theme preview catppuccin-mocha --output json | P name license > each:{}",
                target.display()
            ),
        ])
        .assert()
        .success();
    let contents = read_to_string(directory.path().join("catppuccin-mocha.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&contents).unwrap();
    assert_eq!(value["name"], "catppuccin-mocha");
    assert!(value["license"].is_object());
    assert!(value.get("roles").is_none());
}

#[test]
fn theme_preview_json_returns_the_theme_definition() {
    let output = cargo_bin_cmd!("hubuum-cli")
        .args(["theme", "preview", "catppuccin-mocha", "--output", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let theme: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(theme["name"], "catppuccin-mocha");
    assert!(theme["roles"].is_object());
}

#[test]
fn projection_aliases_work_across_renderers_and_each_redirects() {
    for format in ["text", "json", "jsonl", "csv", "tsv"] {
        cargo_bin_cmd!("hubuum-cli")
            .args([
                "--command",
                &format!(
                    "config show --key output.format --output {format} | P key AS Setting, value AS Current"
                ),
            ])
            .assert()
            .success()
            .stdout(contains("Setting"))
            .stdout(contains("Current"))
            .stdout(contains("output.format"));
    }

    let directory = tempdir().expect("temporary directory");
    let target = directory.path().join("{Setting}.json");
    cargo_bin_cmd!("hubuum-cli")
        .args([
            "--command",
            &format!(
                "config show --key output.format --output json | P key AS Setting, value AS Current > each:{}",
                target.display()
            ),
        ])
        .assert()
        .success();

    let redirected = directory.path().join("output.format.json");
    let contents = std::fs::read_to_string(redirected).expect("aliased each output");
    assert!(contents.contains("\"Setting\""), "{contents}");
    assert!(contents.contains("\"Current\""), "{contents}");
    assert!(!contents.contains("\"key\""), "{contents}");
}

#[test]
fn stable_distinct_works_across_renderers_and_each_redirects() {
    let rows = r#"[{"name":"alpha","state":"up"},{"name":"discarded","state":"up"},{"name":"beta","state":"down"}]"#;
    for format in ["text", "json", "jsonl", "csv", "tsv"] {
        cargo_bin_cmd!("hubuum-cli")
            .args([
                "--command",
                &format!("config show --output {format} | JQ '{rows}' | D state"),
            ])
            .assert()
            .success()
            .stdout(contains("alpha"))
            .stdout(contains("beta"))
            .stdout(contains("discarded").not());
    }

    let directory = tempdir().expect("temporary directory");
    let target = directory.path().join("{name}.json");
    cargo_bin_cmd!("hubuum-cli")
        .args([
            "--command",
            &format!(
                "config show --output json | JQ '{rows}' | D state > each:{}",
                target.display()
            ),
        ])
        .assert()
        .success();

    assert!(directory.path().join("alpha.json").exists());
    assert!(directory.path().join("beta.json").exists());
    assert!(!directory.path().join("discarded.json").exists());
}

#[test]
fn global_aggregation_works_across_renderers_and_each_redirects() {
    let rows = r#"[{"name":"alpha","owner":"ops","version":"26"},{"name":"beta","owner":null,"version":"26"},{"name":"gamma","version":"27"}]"#;
    let stage =
        "A GLOBAL count AS Hosts, count(owner) AS Owned, count_distinct(version) AS Versions";
    for format in ["text", "json", "jsonl", "csv", "tsv"] {
        cargo_bin_cmd!("hubuum-cli")
            .args([
                "--command",
                &format!("config show --output {format} | JQ '{rows}' | {stage}"),
            ])
            .assert()
            .success()
            .stdout(contains("Hosts"))
            .stdout(contains("Owned"))
            .stdout(contains("Versions"))
            .stdout(contains("3"))
            .stdout(contains("2"));
    }

    let directory = tempdir().expect("temporary directory");
    let target = directory.path().join("{Hosts}-{Versions}.json");
    cargo_bin_cmd!("hubuum-cli")
        .args([
            "--command",
            &format!(
                "config show --output json | JQ '{rows}' | {stage} > each:{}",
                target.display()
            ),
        ])
        .assert()
        .success();

    let redirected = directory.path().join("3-2.json");
    let contents = std::fs::read_to_string(redirected).expect("global aggregate each output");
    assert!(contents.contains("\"Hosts\""), "{contents}");
    assert!(contents.contains("\"Versions\""), "{contents}");
}

#[test]
fn ordered_aggregates_work_across_renderers_and_each_redirects() {
    let events = r#"[{"event":"finished","created_at":"2026-08-30T12:00:00Z"},{"event":"started","created_at":"2026-08-30T10:00:00Z"},{"event":null,"created_at":"2026-08-30T11:00:00Z"}]"#;
    let stage =
        "S created_at asc AS datetime | A GLOBAL first(event) AS First, last(event) AS Last";
    for format in ["text", "json", "jsonl", "csv", "tsv"] {
        cargo_bin_cmd!("hubuum-cli")
            .args([
                "--command",
                &format!("config show --output {format} | JQ '{events}' | {stage}"),
            ])
            .assert()
            .success()
            .stdout(contains("First"))
            .stdout(contains("Last"))
            .stdout(contains("started"))
            .stdout(contains("finished"));
    }

    let directory = tempdir().expect("temporary directory");
    let target = directory.path().join("{First}-{Last}.json");
    cargo_bin_cmd!("hubuum-cli")
        .args([
            "--command",
            &format!(
                "config show --output json | JQ '{events}' | {stage} > each:{}",
                target.display()
            ),
        ])
        .assert()
        .success();

    let redirected = directory.path().join("started-finished.json");
    let contents = std::fs::read_to_string(redirected).expect("ordered aggregate each output");
    assert!(contents.contains("\"First\""), "{contents}");
    assert!(contents.contains("\"Last\""), "{contents}");
}

#[test]
fn structured_pipeline_semantics_are_stable_across_renderers() {
    for format in ["text", "json", "jsonl", "csv", "tsv"] {
        cargo_bin_cmd!("hubuum-cli")
            .args([
                "--command",
                &format!(
                    "config show --output {format} | JQ '[{{\"g\":\"x\",\"v\":2}},{{\"g\":\"x\",\"v\":1}}]' | F v>=1 | G g | A sum(v) AS total | S total AS num | Z | P g total | VALUE total"
                ),
            ])
            .assert()
            .success()
            .stdout(contains('3'));
    }
}

#[test]
fn grouped_summary_filters_keep_aggregates_consistent_across_renderers() {
    for format in ["text", "json", "jsonl", "csv", "tsv"] {
        cargo_bin_cmd!("hubuum-cli")
            .args([
                "--command",
                &format!(
                    "config show --output {format} | JQ '[{{\"g\":\"x\",\"v\":1}},{{\"g\":\"x\",\"v\":2}},{{\"g\":\"y\",\"v\":3}}]' | G g | A count AS n | F n>=2 | A sum(v) AS total | Z"
                ),
            ])
            .assert()
            .success()
            .stdout(contains('x'))
            .stdout(contains('2'))
            .stdout(contains('3'))
            .stdout(contains('y').not());
    }
}

#[test]
fn unsupported_shape_transitions_report_stage_current_and_expected_shapes() {
    for (command, stage, shape) in [
        ("config show | VALUE key | P key", "P", "Values"),
        ("config show --key output.format | D", "D", "Detail"),
        ("config show --key output.format | L 1", "L", "Detail"),
        ("config show | G source | G source", "G", "Groups"),
        (
            "config show --key output.format | A GLOBAL count AS n",
            "A GLOBAL",
            "Detail",
        ),
        (
            "config show | G source | A GLOBAL count AS n",
            "A GLOBAL",
            "Groups",
        ),
        ("config show --key output.format | U value", "U", "Detail"),
    ] {
        cargo_bin_cmd!("hubuum-cli")
            .args(["--command", command])
            .assert()
            .failure()
            .stdout(contains(format!("stage '{stage}'")))
            .stdout(contains(shape))
            .stdout(contains("expected one of:"));
    }
}

#[test]
fn detail_and_list_pipelines_are_stable_across_renderers() {
    for format in ["text", "json", "jsonl", "csv", "tsv"] {
        cargo_bin_cmd!("hubuum-cli")
            .args([
                "--command",
                &format!("config show --key output.format --output {format} | P key value"),
            ])
            .assert()
            .success()
            .stdout(contains("output.format"));

        cargo_bin_cmd!("hubuum-cli")
            .args([
                "--command",
                &format!("theme list --output {format} | P name | L 1"),
            ])
            .assert()
            .success()
            .stdout(contains("name"));
    }
}

#[test]
fn duplicate_pipeline_output_names_fail_for_every_renderer_and_each_redirect() {
    for format in ["text", "json", "jsonl", "csv", "tsv"] {
        cargo_bin_cmd!("hubuum-cli")
            .args([
                "--command",
                &format!("config show --output {format} | P key key"),
            ])
            .assert()
            .failure()
            .stdout(contains("stage 'P' has duplicate output column 'key'"));
    }

    let directory = tempdir().expect("temporary directory");
    let target = directory.path().join("{key}.json");
    cargo_bin_cmd!("hubuum-cli")
        .args([
            "--command",
            &format!("config show | P key key > each:{}", target.display()),
        ])
        .assert()
        .failure()
        .stdout(contains("stage 'P' has duplicate output column 'key'"));
    assert_eq!(
        directory
            .path()
            .read_dir()
            .expect("temporary directory")
            .count(),
        0
    );
}

#[test]
fn offline_config_show_supports_documented_jq_transforms() {
    cargo_bin_cmd!("hubuum-cli")
        .args(["--command", "config show | JQ 'map({key, value})' | L 1"])
        .assert()
        .success()
        .stdout(contains("key"))
        .stdout(contains("value"));
}

#[test]
fn dense_table_style_uses_compact_field_separators() {
    cargo_bin_cmd!("hubuum-cli")
        .args([
            "--table-style",
            "dense",
            "--color",
            "never",
            "--command",
            "config show | P key value | L 1",
        ])
        .assert()
        .success()
        .stdout(contains(" | "))
        .stdout(contains("key"))
        .stdout(contains("value"));
}

#[test]
fn json_alias_conflicts_with_non_json_output() {
    cargo_bin_cmd!("hubuum-cli")
        .args(["config", "show", "--json", "--output", "csv"])
        .assert()
        .failure()
        .stdout("")
        .stderr(contains("--json conflicts"));
}

#[test]
fn schema_scope_help_explains_validation_preview_without_login() {
    for args in [
        vec!["help", "class", "schema"],
        vec!["class", "schema", "help"],
        vec!["class", "schema", "--help"],
    ] {
        cargo_bin_cmd!("hubuum-cli")
            .args(args)
            .assert()
            .success()
            .stdout(contains("stage Hosts --validate true"))
            .stdout(contains("impact Hosts --revision"))
            .stdout(contains("do not change the active policy"));
    }
}

#[test]
fn saved_session_commands_reject_conflicting_provider_sources_before_cache_access() {
    let profile = tempdir().unwrap();
    write(
        profile.path().join("config.toml"),
        "[server]\nidentity_scope='directory'\n",
    )
    .unwrap();
    for action in ["status", "logout"] {
        cargo_bin_cmd!("hubuum-cli")
            .env("HUBUUM_CLI_PROFILE_DIR", profile.path())
            .args(["--auth-provider", "local", "auth", action])
            .assert()
            .failure()
            .stderr(contains("cannot be combined"));
        assert!(!profile.path().join("data").exists());
    }
}

#[test]
fn portable_profile_status_does_not_consult_the_normal_user_configuration() {
    let directory = tempdir().unwrap();
    let profile = directory.path().join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    write(
        profile.join("config.toml"),
        "[server]\nhostname = 'isolated.invalid'\nusername = 'fixture'\nsession_storage = 'file'\n",
    )
    .unwrap();
    cargo_bin_cmd!("hubuum-cli")
        .env("HUBUUM_CLI_PROFILE_DIR", &profile)
        .args(["auth", "status", "--output", "json"])
        .assert()
        .success()
        .stdout(contains("no_saved_session"));
    assert!(profile.join("data").is_dir());
}

#[test]
fn relative_portable_profile_is_rejected_before_authentication() {
    cargo_bin_cmd!("hubuum-cli")
        .env("HUBUUM_CLI_PROFILE_DIR", "relative-profile")
        .args(["auth", "status", "--output", "json"])
        .assert()
        .failure()
        .stderr(contains("HUBUUM_CLI_PROFILE_DIR must be absolute"));
}

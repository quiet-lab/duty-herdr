use super::harness::*;
use serde_json::{json, Value};

fn run_integration(
    home: &Path,
    config_home: &Path,
    state_home: &Path,
    runtime_dir: &Path,
    args: &[&str],
) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_herdr"))
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", config_home)
        .env("XDG_STATE_HOME", state_home)
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .env("PI_CODING_AGENT_DIR", "")
        .env("PI_CONFIG_DIR", "")
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .env("OPENCODE_CONFIG_DIR", config_home.join("opencode"))
        .env("HERDR_SOCKET_PATH", runtime_dir.join("missing.sock"))
        .env_remove("HERDR_CLIENT_SOCKET_PATH")
        .env_remove("HERDR_ENV")
        .output()
        .unwrap()
}

fn assert_cli_success(output: &std::process::Output, args: &[&str]) {
    assert!(
        output.status.success(),
        "herdr {} failed: {}\n{}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
}

fn install(home: &Path, config_home: &Path, state_home: &Path, runtime_dir: &Path, target: &str) {
    let args = ["integration", "install", target];
    assert_cli_success(
        &run_integration(home, config_home, state_home, runtime_dir, &args),
        &args,
    );
}

fn status(home: &Path, config_home: &Path, state_home: &Path, runtime_dir: &Path) -> String {
    let args = ["integration", "status"];
    let output = run_integration(home, config_home, state_home, runtime_dir, &args);
    assert_cli_success(&output, &args);
    String::from_utf8(output.stdout).unwrap()
}

fn asset_paths(config_home: &Path) -> [PathBuf; 3] {
    let dir = config_home.join("opencode");
    [
        dir.join("plugins/herdr-agent-state.js"),
        dir.join("herdr-tui-session.js"),
        dir.join("herdr-opencode/tui.js"),
    ]
}

fn write_version(path: &Path, version: u32) {
    let source = fs::read_to_string(path).unwrap();
    let marker = "// HERDR_INTEGRATION_VERSION=";
    let updated = source
        .lines()
        .map(|line| {
            if line.starts_with(marker) {
                format!("{marker}{version}")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(path, format!("{updated}\n")).unwrap();
}

fn integration_list(socket: &Path) -> Vec<Value> {
    send_request(
        socket,
        &json!({"id":"air","method":"integration.list","params":{}}).to_string(),
    )["result"]["integrations"]
        .as_array()
        .unwrap()
        .clone()
}

fn entry<'a>(integrations: &'a [Value], target: &str) -> &'a Value {
    integrations
        .iter()
        .find(|entry| entry["target"] == target)
        .unwrap()
}

fn other_states(integrations: &[Value]) -> Vec<(String, String)> {
    ["pi", "omp", "claude"]
        .into_iter()
        .map(|target| {
            (
                target.to_string(),
                entry(integrations, target)["state"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            )
        })
        .collect()
}

#[test]
fn opencode_v13_upgrade_uses_existing_cli_and_api_contracts() {
    let base = unique_test_dir();
    let home = base.join("home");
    let config_home = base.join("config");
    let state_home = base.join("state");
    let runtime_dir = base.join("runtime");
    for dir in [
        home.join(".pi/agent/extensions"),
        home.join(".omp/agent/extensions"),
        home.join(".claude"),
        config_home.join("opencode"),
        runtime_dir.clone(),
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    register_runtime_dir(&runtime_dir);
    for target in ["pi", "omp", "claude", "opencode"] {
        install(&home, &config_home, &state_home, &runtime_dir, target);
    }
    for path in asset_paths(&config_home) {
        write_version(&path, 13);
    }

    let server = spawn_named_server_with_env(
        &config_home,
        &runtime_dir,
        "integrations",
        &[
            ("HOME", home.as_path()),
            ("XDG_STATE_HOME", state_home.as_path()),
            ("PI_CODING_AGENT_DIR", Path::new("")),
            ("PI_CONFIG_DIR", Path::new("")),
            ("CLAUDE_CONFIG_DIR", &home.join(".claude")),
            ("OPENCODE_CONFIG_DIR", &config_home.join("opencode")),
        ],
    );
    let socket = named_session_socket(&config_home, "integrations");
    wait_for_socket(&socket, Duration::from_secs(5));

    let before = integration_list(&socket);
    assert_eq!(before.len(), 17);
    assert_eq!(entry(&before, "opencode")["state"], "outdated");
    for item in &before {
        let mut keys = item.as_object().unwrap().keys().collect::<Vec<_>>();
        keys.sort();
        assert_eq!(keys, ["available", "command", "label", "state", "target"]);
    }
    let states: std::collections::BTreeSet<_> = before
        .iter()
        .map(|item| item["state"].as_str().unwrap())
        .collect();
    assert_eq!(
        states,
        std::collections::BTreeSet::from(["current", "not_installed", "outdated"])
    );
    let other_before = other_states(&before);
    let outdated = status(&home, &config_home, &state_home, &runtime_dir);
    assert!(outdated.contains("opencode: outdated (v13 < v14)"));

    install(&home, &config_home, &state_home, &runtime_dir, "opencode");
    for path in asset_paths(&config_home) {
        assert!(fs::read_to_string(path)
            .unwrap()
            .contains("// HERDR_INTEGRATION_VERSION=14"));
    }
    let current = status(&home, &config_home, &state_home, &runtime_dir);
    assert!(current.contains("opencode: current (v14)"));
    let after = integration_list(&socket);
    assert_eq!(entry(&after, "opencode")["state"], "current");
    assert_eq!(other_states(&after), other_before);

    let configs = [
        config_home.join("opencode/tui.jsonc"),
        config_home.join("opencode/cli.json"),
    ];
    let before_reinstall = configs.each_ref().map(|path| fs::read(path).unwrap());
    install(&home, &config_home, &state_home, &runtime_dir, "opencode");
    assert_eq!(
        configs.each_ref().map(|path| fs::read(path).unwrap()),
        before_reinstall
    );
    assert_eq!(
        fs::read_to_string(&configs[0])
            .unwrap()
            .matches("./herdr-tui-session.js")
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(&configs[1])
            .unwrap()
            .matches("./herdr-opencode")
            .count(),
        1
    );
    for line in current.lines().filter(|line| {
        ["pi:", "omp:", "claude:"]
            .iter()
            .any(|prefix| line.starts_with(prefix))
    }) {
        assert!(status(&home, &config_home, &state_home, &runtime_dir).contains(line));
    }

    drop(server);
    cleanup_test_base(&base);
}

#[test]
fn opencode_install_and_uninstall_preserve_user_jsonc_and_deferred_registration() {
    let base = unique_test_dir();
    let home = base.join("home");
    let config_home = base.join("config");
    let state_home = base.join("state");
    let runtime_dir = base.join("runtime");
    let dir = config_home.join("opencode");
    fs::create_dir_all(&dir).unwrap();
    fs::create_dir_all(&runtime_dir).unwrap();
    register_runtime_dir(&runtime_dir);
    let tui = dir.join("tui.jsonc");
    let cli = dir.join("cli.json");
    fs::write(
        &tui,
        "{\n  // keep this comment\n  \"theme\":\"system\",\n  \"plugin\":[\"other-tui\"]\n}\n",
    )
    .unwrap();
    fs::write(&cli, "{\"plugins\":[\"other-cli\"],\"theme\":\"dark\"}").unwrap();

    for _ in 0..2 {
        install(&home, &config_home, &state_home, &runtime_dir, "opencode");
        let tui_source = fs::read_to_string(&tui).unwrap();
        assert!(tui_source.contains("// keep this comment"));
        assert!(tui_source.contains("\"theme\":\"system\""));
        assert!(tui_source.contains("other-tui"));
        assert_eq!(tui_source.matches("./herdr-tui-session.js").count(), 1);
        let cli_json: Value = serde_json::from_str(&fs::read_to_string(&cli).unwrap()).unwrap();
        assert_eq!(cli_json["theme"], "dark");
        assert_eq!(
            cli_json["plugins"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|entry| *entry == "./herdr-opencode")
                .count(),
            1
        );
        assert!(cli_json["plugins"]
            .as_array()
            .unwrap()
            .contains(&json!("other-cli")));
    }

    let args = ["integration", "uninstall", "opencode"];
    assert_cli_success(
        &run_integration(&home, &config_home, &state_home, &runtime_dir, &args),
        &args,
    );
    for path in asset_paths(&config_home) {
        assert!(!path.exists());
    }
    let tui_source = fs::read_to_string(&tui).unwrap();
    assert!(tui_source.contains("// keep this comment"));
    assert!(tui_source.contains("other-tui"));
    assert!(!tui_source.contains("herdr-tui-session"));
    let cli_json: Value = serde_json::from_str(&fs::read_to_string(&cli).unwrap()).unwrap();
    assert_eq!(cli_json, json!({"plugins":["other-cli"],"theme":"dark"}));

    fs::remove_file(&tui).unwrap();
    fs::remove_file(&cli).unwrap();
    fs::write(dir.join("tui.json"), "{\"plugin\":[\"other-tui\"]}").unwrap();
    fs::create_dir_all(state_home.join("opencode")).unwrap();
    fs::write(state_home.join("opencode/kv.json"), "{}").unwrap();
    install(&home, &config_home, &state_home, &runtime_dir, "opencode");
    assert!(!cli.exists());
    assert!(dir.join("herdr-opencode/tui.js").is_file());

    cleanup_test_base(&base);
}

#[test]
fn opencode_reinstall_config_errors_do_not_change_previous_files() {
    for case in ["invalid-json", "non-array", "hard-link"] {
        let base = unique_test_dir();
        let home = base.join("home");
        let config_home = base.join("config");
        let state_home = base.join("state");
        let runtime_dir = base.join("runtime");
        let dir = config_home.join("opencode");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&runtime_dir).unwrap();
        register_runtime_dir(&runtime_dir);
        install(&home, &config_home, &state_home, &runtime_dir, "opencode");
        let assets = asset_paths(&config_home);
        let assets_before = assets.each_ref().map(|path| fs::read(path).unwrap());
        let config = match case {
            "invalid-json" => dir.join("tui.jsonc"),
            "non-array" => dir.join("tui.jsonc"),
            _ => dir.join("cli.json"),
        };
        let original = match case {
            "invalid-json" => b"{\"plugin\":".to_vec(),
            "non-array" => b"{\"plugin\":{}}".to_vec(),
            _ => fs::read(&config).unwrap(),
        };
        fs::write(&config, &original).unwrap();
        if case == "hard-link" {
            fs::hard_link(&config, base.join("linked-config")).unwrap();
        }
        let args = ["integration", "install", "opencode"];
        let output = run_integration(&home, &config_home, &state_home, &runtime_dir, &args);
        assert_eq!(output.status.code(), Some(1), "{case}");
        assert_eq!(
            assets.each_ref().map(|path| fs::read(path).unwrap()),
            assets_before,
            "{case}"
        );
        assert_eq!(fs::read(&config).unwrap(), original, "{case}");
        cleanup_test_base(&base);
    }

    let base = unique_test_dir();
    let home = base.join("home");
    let config_home = base.join("config");
    let state_home = base.join("state");
    let runtime_dir = base.join("runtime");
    fs::create_dir_all(&runtime_dir).unwrap();
    register_runtime_dir(&runtime_dir);
    let args = ["integration", "install", "opencode"];
    let output = run_integration(&home, &config_home, &state_home, &runtime_dir, &args);
    assert_eq!(output.status.code(), Some(1));
    assert!(!config_home.join("opencode").exists());
    cleanup_test_base(&base);
}

#[test]
fn pi_v11_upgrade_installs_the_outbox_pump_asset() {
    let base = unique_test_dir();
    let home = base.join("home");
    let config_home = base.join("config");
    let state_home = base.join("state");
    let runtime_dir = base.join("runtime");
    fs::create_dir_all(home.join(".pi/agent/extensions")).unwrap();
    fs::create_dir_all(&runtime_dir).unwrap();
    register_runtime_dir(&runtime_dir);
    let extension = home.join(".pi/agent/extensions/herdr-agent-state.ts");

    install(&home, &config_home, &state_home, &runtime_dir, "pi");
    let asset = fs::read_to_string(&extension).unwrap();
    assert!(asset.contains("// HERDR_INTEGRATION_ID=pi\n// HERDR_INTEGRATION_VERSION=11\n"));
    for method in [
        "agent.prompt_status",
        "agent.prompt_consumer_register",
        "agent.prompt_next",
        "agent.prompt_ack",
        "agent.prompt_nack",
        "agent.prompt_wait",
    ] {
        assert!(asset.contains(method), "v11 asset carries {method}");
    }
    assert!(asset.contains("herdr:ask_user_protection_ready"));
    assert!(asset.contains("const PROMPT_CUSTOM_TYPE = \"herdr.agent.prompt\";"));
    assert!(asset.contains("customType: PROMPT_CUSTOM_TYPE"));
    assert!(asset.contains("HERDR_INTEGRATION_VERSION=11"));
    let current = status(&home, &config_home, &state_home, &runtime_dir);
    assert!(current.contains("pi: current (v11)"));
    assert!(
        !current.contains("omp: current (v11)"),
        "other agents keep their versions"
    );

    // A v10 install is reported as outdated and the upgrade restores v11.
    write_version(&extension, 10);
    let outdated = status(&home, &config_home, &state_home, &runtime_dir);
    assert!(outdated.contains("pi: outdated (v10 < v11)"));
    install(&home, &config_home, &state_home, &runtime_dir, "pi");
    assert!(fs::read_to_string(&extension)
        .unwrap()
        .contains("// HERDR_INTEGRATION_VERSION=11"));
    assert!(status(&home, &config_home, &state_home, &runtime_dir).contains("pi: current (v11)"));

    cleanup_test_base(&base);
}

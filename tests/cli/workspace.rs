use super::harness::*;

#[test]
fn workspace_and_pane_management_commands_work() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");

    let herdr = spawn_herdr(&config_home, &runtime_dir, &socket_path);
    wait_for_socket(&socket_path, Duration::from_secs(5));

    let reloaded = run_cli(&socket_path, &["server", "reload-config"]);
    assert!(
        reloaded.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&reloaded.stderr)
    );
    let reload_json: serde_json::Value = serde_json::from_slice(&reloaded.stdout).unwrap();
    assert_eq!(reload_json["result"]["type"], "config_reload");
    assert_eq!(reload_json["result"]["status"], "applied");

    let listed = run_cli(&socket_path, &["workspace", "list"]);
    assert!(listed.status.success());
    let listed_json: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(listed_json["result"]["type"], "workspace_list");
    assert_eq!(
        listed_json["result"]["workspaces"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let created = run_cli(
        &socket_path,
        &["workspace", "create", "--cwd", base.to_str().unwrap()],
    );
    assert!(created.status.success());
    let created_json: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let workspace_id = created_json["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();

    let panes = run_cli(&socket_path, &["pane", "list", "--workspace", "1"]);
    assert!(panes.status.success());
    let panes_json: serde_json::Value = serde_json::from_slice(&panes.stdout).unwrap();
    assert_eq!(panes_json["result"]["panes"].as_array().unwrap().len(), 1);

    let split = run_cli(
        &socket_path,
        &["pane", "split", "1-1", "--direction", "right"],
    );
    assert!(
        split.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&split.stderr)
    );
    let split_json: serde_json::Value = serde_json::from_slice(&split.stdout).unwrap();
    let split_pane_id = split_json["result"]["pane"]["pane_id"].as_str().unwrap();

    let fetched = run_cli(&socket_path, &["pane", "get", split_pane_id]);
    assert!(fetched.status.success());
    let fetched_json: serde_json::Value = serde_json::from_slice(&fetched.stdout).unwrap();
    assert_eq!(fetched_json["result"]["pane"]["pane_id"], split_pane_id);

    let closed = run_cli(&socket_path, &["pane", "close", split_pane_id]);
    assert!(closed.status.success());
    let closed_json: serde_json::Value = serde_json::from_slice(&closed.stdout).unwrap();
    assert_eq!(closed_json["result"]["type"], "ok");

    let renamed = run_cli(
        &socket_path,
        &["workspace", "rename", &workspace_id, "demo"],
    );
    assert!(renamed.status.success());
    let renamed_json: serde_json::Value = serde_json::from_slice(&renamed.stdout).unwrap();
    assert_eq!(renamed_json["result"]["workspace"]["label"], "demo");

    let focused = run_cli(&socket_path, &["workspace", "focus", &workspace_id]);
    assert!(focused.status.success());

    let closed_workspace = run_cli(&socket_path, &["workspace", "close", &workspace_id]);
    assert!(closed_workspace.status.success());
    let closed_workspace_json: serde_json::Value =
        serde_json::from_slice(&closed_workspace.stdout).unwrap();
    assert_eq!(closed_workspace_json["result"]["type"], "ok");

    cleanup_spawned_herdr(herdr, base);
}

#[test]
fn worktree_management_commands_work() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");
    let repo = base.join("repo");
    let checkout = base.join("checkout");
    create_committed_repo(&repo);

    let herdr = spawn_herdr(&config_home, &runtime_dir, &socket_path);
    wait_for_socket(&socket_path, Duration::from_secs(5));

    let branch = "worktree/cli-wrapper";
    let created = run_cli_json(
        &socket_path,
        &[
            "worktree",
            "create",
            "--cwd",
            repo.to_str().unwrap(),
            "--branch",
            branch,
            "--path",
            checkout.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(created["result"]["type"], "worktree_created");
    assert_eq!(created["result"]["worktree"]["branch"], branch);
    let child_workspace_id = created["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(checkout.join("README.md").exists());

    let workspaces = run_cli_json(&socket_path, &["workspace", "list"]);
    let workspace_list = workspaces["result"]["workspaces"].as_array().unwrap();
    let parent_workspace_id = workspace_list
        .iter()
        .find(|workspace| workspace["worktree"]["is_linked_worktree"].as_bool() == Some(false))
        .and_then(|workspace| workspace["workspace_id"].as_str())
        .unwrap()
        .to_string();
    assert!(workspace_list.iter().any(|workspace| {
        workspace["workspace_id"].as_str() == Some(child_workspace_id.as_str())
            && workspace["worktree"]["is_linked_worktree"].as_bool() == Some(true)
    }));

    let listed = run_cli_json(
        &socket_path,
        &[
            "worktree",
            "list",
            "--workspace",
            &parent_workspace_id,
            "--json",
        ],
    );
    let listed_entry = listed["result"]["worktrees"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["branch"].as_str() == Some(branch))
        .unwrap();
    assert_eq!(
        listed_entry["open_workspace_id"].as_str(),
        Some(child_workspace_id.as_str())
    );

    let opened = run_cli_json(
        &socket_path,
        &[
            "worktree",
            "open",
            "--workspace",
            &parent_workspace_id,
            "--branch",
            branch,
            "--json",
        ],
    );
    assert_eq!(opened["result"]["type"], "worktree_opened");
    assert_eq!(opened["result"]["already_open"], true);
    assert_eq!(
        opened["result"]["workspace"]["workspace_id"].as_str(),
        Some(child_workspace_id.as_str())
    );

    fs::write(checkout.join("README.md"), "dirty\n").unwrap();
    let safe_remove = run_cli(
        &socket_path,
        &[
            "worktree",
            "remove",
            "--workspace",
            &child_workspace_id,
            "--json",
        ],
    );
    assert_eq!(safe_remove.status.code(), Some(1));
    let safe_remove_json: serde_json::Value = serde_json::from_slice(&safe_remove.stderr).unwrap();
    assert_eq!(
        safe_remove_json["error"]["code"],
        "dirty_worktree_requires_force"
    );
    assert!(checkout.exists());

    let force_removed = run_cli_json(
        &socket_path,
        &[
            "worktree",
            "remove",
            "--workspace",
            &child_workspace_id,
            "--force",
            "--json",
        ],
    );
    assert_eq!(force_removed["result"]["type"], "worktree_removed");
    assert_eq!(force_removed["result"]["forced"], true);
    assert!(!checkout.exists());

    cleanup_spawned_herdr(herdr, base);
}

#[test]
fn workspace_close_requires_explicit_worktree_group_intent() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");
    let repo = base.join("repo");
    let checkout = base.join("checkout");
    create_committed_repo(&repo);

    let herdr = spawn_herdr(&config_home, &runtime_dir, &socket_path);
    wait_for_socket(&socket_path, Duration::from_secs(5));

    let created = run_cli_json(
        &socket_path,
        &[
            "worktree",
            "create",
            "--cwd",
            repo.to_str().unwrap(),
            "--branch",
            "worktree/group-close",
            "--path",
            checkout.to_str().unwrap(),
        ],
    );
    assert_eq!(created["result"]["type"], "worktree_created");
    let workspaces = run_cli_json(&socket_path, &["workspace", "list"]);
    let workspace_list = workspaces["result"]["workspaces"].as_array().unwrap();
    let parent_workspace_id = workspace_list
        .iter()
        .find(|workspace| workspace["worktree"]["is_linked_worktree"] == false)
        .and_then(|workspace| workspace["workspace_id"].as_str())
        .unwrap()
        .to_string();
    let workspace_ids = workspace_list
        .iter()
        .map(|workspace| workspace["workspace_id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();

    let rejected = run_cli(&socket_path, &["workspace", "close", &parent_workspace_id]);
    assert_eq!(rejected.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&rejected.stderr).unwrap();
    assert_eq!(error["error"]["code"], "workspace_group_close_required");
    let after_rejection = run_cli_json(&socket_path, &["workspace", "list"]);
    assert_eq!(
        after_rejection["result"]["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|workspace| workspace["workspace_id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>(),
        workspace_ids
    );

    let closed = run_cli(
        &socket_path,
        &["workspace", "close", &parent_workspace_id, "--group"],
    );
    assert!(
        closed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&closed.stderr)
    );
    let after_close = run_cli_json(&socket_path, &["workspace", "list"]);
    assert!(after_close["result"]["workspaces"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(
        checkout.exists(),
        "workspace close must not remove the checkout"
    );

    cleanup_spawned_herdr(herdr, base);
}

#[test]
fn forced_worktree_remove_terminates_processes_inside_checkout() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");
    let repo = base.join("repo");
    let checkout = base.join("checkout-with-process");
    create_committed_repo(&repo);

    let herdr = spawn_herdr(&config_home, &runtime_dir, &socket_path);
    wait_for_socket(&socket_path, Duration::from_secs(5));

    let created = run_cli_json(
        &socket_path,
        &[
            "worktree",
            "create",
            "--cwd",
            repo.to_str().unwrap(),
            "--branch",
            "worktree/force-process",
            "--path",
            checkout.to_str().unwrap(),
            "--json",
        ],
    );
    let child_workspace_id = created["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let pid_file = base.join("worktree-remove-force.pid");
    let command = format!(
        "python3 -c 'import os,time,pathlib; pathlib.Path(r\"{}\").write_text(str(os.getpid())); time.sleep(1000)'",
        pid_file.display()
    );
    let ran = run_cli(&socket_path, &["pane", "run", &pane_id, &command]);
    assert!(
        ran.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let pid = wait_for_pid_file(&pid_file, Duration::from_secs(5)).unwrap_or_else(|err| {
        panic!("failed to read pane child pid: {err}");
    });
    assert!(process_exists(pid), "child process was not running");

    let removed = run_cli_json(
        &socket_path,
        &[
            "worktree",
            "remove",
            "--workspace",
            &child_workspace_id,
            "--force",
            "--json",
        ],
    );
    assert_eq!(removed["result"]["type"], "worktree_removed");
    assert!(wait_for_pid_exit(pid, Duration::from_secs(3)));
    assert!(!checkout.exists());

    cleanup_spawned_herdr(herdr, base);
}

#[test]
fn worktree_open_existing_checkout_by_path_and_branch() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");
    let repo = base.join("repo");
    let checkout = base.join("external-checkout");
    create_committed_repo(&repo);
    let branch = "worktree/cli-open-existing";
    run_git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            branch,
            checkout.to_str().unwrap(),
            "HEAD",
        ],
    );

    let herdr = spawn_herdr(&config_home, &runtime_dir, &socket_path);
    wait_for_socket(&socket_path, Duration::from_secs(5));

    let opened = run_cli_json_in_dir(
        &socket_path,
        &[
            "worktree",
            "open",
            "--cwd",
            "repo",
            "--path",
            "external-checkout",
            "--json",
        ],
        &base,
    );
    assert_eq!(opened["result"]["type"], "worktree_opened");
    assert_eq!(opened["result"]["already_open"], false);
    assert_eq!(opened["result"]["worktree"]["branch"], branch);
    assert_eq!(
        opened["result"]["workspace"]["worktree"]["is_linked_worktree"],
        true
    );
    let child_workspace_id = opened["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();

    let workspaces = run_cli_json(&socket_path, &["workspace", "list"]);
    let workspace_list = workspaces["result"]["workspaces"].as_array().unwrap();
    let parent_workspace_id = workspace_list
        .iter()
        .find(|workspace| workspace["worktree"]["is_linked_worktree"].as_bool() == Some(false))
        .and_then(|workspace| workspace["workspace_id"].as_str())
        .unwrap()
        .to_string();

    let listed = run_cli_json(
        &socket_path,
        &[
            "worktree",
            "list",
            "--workspace",
            &parent_workspace_id,
            "--json",
        ],
    );
    let listed_entry = listed["result"]["worktrees"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["branch"].as_str() == Some(branch))
        .unwrap();
    assert_eq!(
        listed_entry["open_workspace_id"].as_str(),
        Some(child_workspace_id.as_str())
    );

    let reopened = run_cli_json(
        &socket_path,
        &[
            "worktree",
            "open",
            "--workspace",
            &parent_workspace_id,
            "--branch",
            branch,
            "--json",
        ],
    );
    assert_eq!(reopened["result"]["type"], "worktree_opened");
    assert_eq!(reopened["result"]["already_open"], true);
    assert_eq!(
        reopened["result"]["workspace"]["workspace_id"].as_str(),
        Some(child_workspace_id.as_str())
    );

    let removed = run_cli_json(
        &socket_path,
        &[
            "worktree",
            "remove",
            "--workspace",
            &child_workspace_id,
            "--force",
            "--json",
        ],
    );
    assert_eq!(removed["result"]["type"], "worktree_removed");

    cleanup_spawned_herdr(herdr, base);
}

#[test]
fn config_check_reports_invalid_config_without_server() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let config_dir = config_home.join(app_dir_name());
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[keys\nnew_workspace = \"g\"\n",
    )
    .unwrap();

    let checked = run_named_cli(&config_home, &runtime_dir, &["config", "check"]);

    assert_eq!(checked.status.code(), Some(1));
    assert!(
        checked.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&checked.stderr)
    );
    let stdout = String::from_utf8_lossy(&checked.stdout);
    assert!(stdout.contains("config: issues found"), "{stdout}");
    assert!(stdout.contains("TOML parse error"), "{stdout}");
    assert!(stdout.contains("line 1"), "{stdout}");

    fs::write(
        config_dir.join("config.toml"),
        "[ui]\nsidebar_min_width = 50\nsidebar_max_width = 30\n",
    )
    .unwrap();
    let checked = run_named_cli(&config_home, &runtime_dir, &["config", "check"]);
    let stdout = String::from_utf8_lossy(&checked.stdout);
    assert_eq!(checked.status.code(), Some(1));
    assert!(stdout.contains("sidebar_min_width (50)"), "{stdout}");
    assert!(stdout.contains("sidebar_max_width (30)"), "{stdout}");

    cleanup_test_base(&base);
}

#[test]
fn config_check_reports_unknown_keys_without_treating_comments_as_keys() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let config_dir = config_home.join(app_dir_name());
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        r#"made_up_toplevel = 1
"made.up" = 2
# commented_out_toplevel = true

[ui]
mouse_capture = true
mouse_captur = false
# commented_out_ui_key = true

[keys]
new_tabb = "ctrl+t"
"#,
    )
    .unwrap();

    let checked = run_named_cli(&config_home, &runtime_dir, &["config", "check"]);

    assert_eq!(checked.status.code(), Some(1));
    assert!(
        checked.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&checked.stderr)
    );
    let stdout = String::from_utf8_lossy(&checked.stdout);
    assert!(stdout.contains("config: issues found"), "{stdout}");
    assert!(
        stdout.contains("unknown config key made_up_toplevel; ignoring key"),
        "{stdout}"
    );
    assert!(
        stdout.contains("unknown config key \"made.up\"; ignoring key"),
        "{stdout}"
    );
    assert!(
        stdout.contains("unknown config key ui.mouse_captur; ignoring key"),
        "{stdout}"
    );
    assert!(
        stdout.contains("unknown config key keys.new_tabb; ignoring key"),
        "{stdout}"
    );
    assert!(!stdout.contains("commented_out"), "{stdout}");

    cleanup_test_base(&base);
}

#[test]
fn config_check_reports_unknown_theme_names() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let config_dir = config_home.join(app_dir_name());
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[theme]\nname = \"catppucin\"\n",
    )
    .unwrap();

    let checked = run_named_cli(&config_home, &runtime_dir, &["config", "check"]);

    assert_eq!(checked.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&checked.stdout);
    assert!(stdout.contains("config: issues found"), "{stdout}");
    assert!(
        stdout.contains("unknown theme name theme.name = \"catppucin\"; using \"catppuccin\""),
        "{stdout}"
    );
    assert!(stdout.contains("valid themes: catppuccin"), "{stdout}");

    cleanup_test_base(&base);
}

#[test]
fn config_check_reports_unreadable_config_path() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let config_path = config_home.join(app_dir_name()).join("config.toml");
    fs::create_dir_all(&config_path).unwrap();

    let checked = run_named_cli(&config_home, &runtime_dir, &["config", "check"]);

    assert_eq!(checked.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&checked.stdout);
    assert!(stdout.contains("config: issues found"), "{stdout}");
    assert!(stdout.contains("config read error"), "{stdout}");
    assert!(stdout.contains("using defaults"), "{stdout}");

    cleanup_test_base(&base);
}

#[test]
fn config_check_reports_ok_when_config_is_missing() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");

    let checked = run_named_cli(&config_home, &runtime_dir, &["config", "check"]);

    assert!(checked.status.success());
    let stdout = String::from_utf8_lossy(&checked.stdout);
    assert!(stdout.contains("config: ok"), "{stdout}");

    cleanup_test_base(&base);
}

#[test]
fn config_check_rejects_json_output() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");

    let checked = run_named_cli(&config_home, &runtime_dir, &["config", "check", "--json"]);

    assert_eq!(checked.status.code(), Some(2));
    assert!(checked.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&checked.stderr),
        "usage: herdr config check\n"
    );

    cleanup_test_base(&base);
}

#[test]
fn worktree_cli_rejects_local_argument_errors_before_socket_use() {
    let base = unique_test_dir();
    fs::create_dir_all(&base).unwrap();
    let socket_path = base.join("missing.sock");
    let cases: &[&[&str]] = &[
        &["worktree", "list", "--workspace", "1", "--cwd", "/tmp"],
        &["worktree", "create", "--workspace", "1", "--cwd", "/tmp"],
        &["worktree", "open", "--workspace", "1"],
        &[
            "worktree",
            "open",
            "--workspace",
            "1",
            "--path",
            "a",
            "--branch",
            "b",
        ],
        &[
            "worktree",
            "open",
            "--workspace",
            "1",
            "--cwd",
            "/tmp",
            "--branch",
            "b",
        ],
    ];

    for args in cases {
        let output = run_cli(&socket_path, args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "herdr {} should fail as local parse error; stdout={} stderr={}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    cleanup_test_base(&base);
}

#[test]
fn tab_management_commands_work() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");

    let herdr = spawn_herdr(&config_home, &runtime_dir, &socket_path);
    wait_for_socket(&socket_path, Duration::from_secs(5));

    let created = run_cli(
        &socket_path,
        &["workspace", "create", "--cwd", base.to_str().unwrap()],
    );
    assert!(created.status.success());
    let created_json: serde_json::Value = serde_json::from_slice(&created.stdout).unwrap();
    let workspace_id = created_json["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();
    let first_tab_id = created_json["result"]["workspace"]["active_tab_id"]
        .as_str()
        .unwrap()
        .to_string();

    let created_tab = run_cli(
        &socket_path,
        &["tab", "create", "--workspace", &workspace_id],
    );
    assert!(created_tab.status.success());
    let created_tab_json: serde_json::Value = serde_json::from_slice(&created_tab.stdout).unwrap();
    let second_tab_id = created_tab_json["result"]["tab"]["tab_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(second_tab_id, format!("{workspace_id}:t2"));

    let listed_tabs = run_cli(&socket_path, &["tab", "list", "--workspace", &workspace_id]);
    assert!(listed_tabs.status.success());
    let listed_tabs_json: serde_json::Value = serde_json::from_slice(&listed_tabs.stdout).unwrap();
    assert_eq!(
        listed_tabs_json["result"]["tabs"].as_array().unwrap().len(),
        2
    );

    let renamed_tab = run_cli(&socket_path, &["tab", "rename", &second_tab_id, "logs"]);
    assert!(renamed_tab.status.success());
    let renamed_tab_json: serde_json::Value = serde_json::from_slice(&renamed_tab.stdout).unwrap();
    assert_eq!(renamed_tab_json["result"]["tab"]["label"], "logs");

    let focused_tab = run_cli(&socket_path, &["tab", "focus", &first_tab_id]);
    assert!(focused_tab.status.success());
    let focused_tab_json: serde_json::Value = serde_json::from_slice(&focused_tab.stdout).unwrap();
    assert_eq!(focused_tab_json["result"]["tab"]["tab_id"], first_tab_id);

    let tab_get = run_cli(&socket_path, &["tab", "get", &second_tab_id]);
    assert!(tab_get.status.success());
    let tab_get_json: serde_json::Value = serde_json::from_slice(&tab_get.stdout).unwrap();
    assert_eq!(tab_get_json["result"]["tab"]["tab_id"], second_tab_id);

    let closed_tab = run_cli(&socket_path, &["tab", "close", &second_tab_id]);
    assert!(closed_tab.status.success());
    let closed_tab_json: serde_json::Value = serde_json::from_slice(&closed_tab.stdout).unwrap();
    assert_eq!(closed_tab_json["result"]["type"], "ok");

    cleanup_spawned_herdr(herdr, base);
}

#[test]
fn workspace_tree_supports_deep_chains_and_refuses_cycles() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");

    let herdr = spawn_herdr(&config_home, &runtime_dir, &socket_path);
    wait_for_socket(&socket_path, Duration::from_secs(5));

    let mkdir = |name: &str| {
        let dir = base.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir.display().to_string()
    };
    let a_dir = mkdir("a");
    let b_dir = mkdir("b");
    let c_dir = mkdir("c");

    let a = run_cli_json(&socket_path, &["workspace", "create", "--cwd", &a_dir]);
    let a_id = a["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();

    let b = run_cli_json(
        &socket_path,
        &["workspace", "create", "--parent", &a_id, "--cwd", &b_dir],
    );
    let b_id = b["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(b["result"]["workspace"]["parent_workspace_id"], a_id);

    // The third level must be accepted without `workspace_parent_nested`.
    let c = run_cli_json(
        &socket_path,
        &["workspace", "create", "--parent", &b_id, "--cwd", &c_dir],
    );
    assert_eq!(c["result"]["workspace"]["parent_workspace_id"], b_id);
    let c_id = c["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();

    let listed = run_cli_json(&socket_path, &["workspace", "list"]);
    let link = |id: &str| {
        listed["result"]["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|ws| ws["workspace_id"] == id)
            .and_then(|ws| ws.get("parent_workspace_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    assert_eq!(link(&a_id), None);
    assert_eq!(link(&b_id).as_deref(), Some(a_id.as_str()));
    assert_eq!(link(&c_id).as_deref(), Some(b_id.as_str()));

    // Making a the child of its own grandchild closes a cycle.
    let cyclic = run_cli(
        &socket_path,
        &["workspace", "set-parent", &a_id, "--parent", &c_id],
    );
    assert_eq!(cyclic.status.code(), Some(1));
    let err: serde_json::Value = serde_json::from_slice(&cyclic.stderr).unwrap();
    assert_eq!(err["error"]["code"], "workspace_parent_cycle");

    cleanup_spawned_herdr(herdr, base);
}

#[test]
fn workspace_move_reorders_nested_blocks_and_rejects_invalid_targets() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");

    let herdr = spawn_herdr(&config_home, &runtime_dir, &socket_path);
    wait_for_socket(&socket_path, Duration::from_secs(5));

    let mkdir = |name: &str| {
        let dir = base.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir.display().to_string()
    };
    let p_dir = mkdir("p");
    let b_dir = mkdir("b");
    let c_dir = mkdir("c");
    let d_dir = mkdir("d");

    let create = |args: &[&str]| {
        let value = run_cli_json(&socket_path, args);
        value["result"]["workspace"]["workspace_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let p_id = create(&["workspace", "create", "--cwd", &p_dir]);
    let b_id = create(&["workspace", "create", "--parent", &p_id, "--cwd", &b_dir]);
    let c_id = create(&["workspace", "create", "--parent", &b_id, "--cwd", &c_dir]);
    let d_id = create(&["workspace", "create", "--parent", &p_id, "--cwd", &d_dir]);

    let order = || {
        let listed = run_cli_json(&socket_path, &["workspace", "list"]);
        let listed = listed["result"]["workspaces"].as_array().unwrap();
        listed
            .iter()
            .map(|ws| ws["workspace_id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let links = || {
        let listed = run_cli_json(&socket_path, &["workspace", "list"]);
        listed["result"]["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|ws| {
                (
                    ws["workspace_id"].as_str().unwrap().to_string(),
                    ws.get("parent_workspace_id")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned),
                )
            })
            .collect::<Vec<_>>()
    };

    // Moving the nested `b` after its sibling `d` carries `c` along as a block.
    let moved = run_cli_json(
        &socket_path,
        &["workspace", "move", &b_id, "--after", &d_id],
    );
    assert_eq!(moved["result"]["type"], "workspace_list");
    assert_eq!(
        order().iter().map(String::as_str).collect::<Vec<_>>(),
        [p_id.as_str(), d_id.as_str(), b_id.as_str(), c_id.as_str()]
    );
    // Parent links stay: b and c keep their parents.
    let after_links = links();
    assert_eq!(
        after_links
            .iter()
            .find(|(id, _)| id == &b_id)
            .map(|(_, p)| p.as_deref()),
        Some(Some(p_id.as_str()))
    );
    assert_eq!(
        after_links
            .iter()
            .find(|(id, _)| id == &c_id)
            .map(|(_, p)| p.as_deref()),
        Some(Some(b_id.as_str()))
    );

    // Moving `b` to index 0 puts its block first among p's children.
    run_cli_json(&socket_path, &["workspace", "move", &b_id, "--index", "0"]);
    assert_eq!(
        order().iter().map(String::as_str).collect::<Vec<_>>(),
        [p_id.as_str(), b_id.as_str(), c_id.as_str(), d_id.as_str()]
    );

    // A no-op move still prints the current list and changes nothing.
    let noop = run_cli_json(&socket_path, &["workspace", "move", &b_id, "--index", "0"]);
    assert_eq!(noop["result"]["type"], "workspace_list");
    assert_eq!(
        order().iter().map(String::as_str).collect::<Vec<_>>(),
        [p_id.as_str(), b_id.as_str(), c_id.as_str(), d_id.as_str()]
    );

    // A target inside the moved block is refused.
    let inside = run_cli(
        &socket_path,
        &["workspace", "move", &b_id, "--after", &c_id],
    );
    assert_eq!(inside.status.code(), Some(2));

    // A target at another level is refused.
    let other = run_cli(
        &socket_path,
        &["workspace", "move", &b_id, "--after", &b_id],
    );
    assert_eq!(other.status.code(), Some(2));

    // An out-of-bounds index is refused.
    let bounds = run_cli(&socket_path, &["workspace", "move", &b_id, "--index", "9"]);
    assert_eq!(bounds.status.code(), Some(2));
    assert_eq!(
        order().iter().map(String::as_str).collect::<Vec<_>>(),
        [p_id.as_str(), b_id.as_str(), c_id.as_str(), d_id.as_str()]
    );

    cleanup_spawned_herdr(herdr, base);
}

struct EventReader {
    reader: BufReader<UnixStream>,
}

impl EventReader {
    fn open(socket_path: &Path, subscriptions: serde_json::Value) -> Self {
        let mut stream = UnixStream::connect(socket_path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let request = serde_json::json!({
            "id": "sub_status_own",
            "method": "events.subscribe",
            "params": {"subscriptions": subscriptions},
        });
        stream.write_all(request.to_string().as_bytes()).unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        let mut reader = BufReader::new(stream);
        let ack = Self::read_json(&mut reader);
        assert_eq!(ack["id"], "sub_status_own");
        assert_eq!(ack["result"]["type"], "subscription_started");
        Self { reader }
    }

    #[track_caller]
    fn read_json(reader: &mut BufReader<UnixStream>) -> serde_json::Value {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("read event line");
        assert!(read > 0, "subscription closed before the expected event");
        serde_json::from_str(&line).expect("event JSON")
    }

    #[track_caller]
    fn until_event(
        &mut self,
        expected: &str,
        matches: impl Fn(&serde_json::Value) -> bool,
    ) -> Vec<serde_json::Value> {
        let mut events = Vec::new();
        loop {
            let event = Self::read_json(&mut self.reader);
            let matched = event["event"] == expected && matches(&event);
            events.push(event);
            if matched {
                return events;
            }
        }
    }
}

fn report_pane_status(socket_path: &Path, pane_id: &str, state: &str) {
    let response = send_request(
        socket_path,
        &serde_json::json!({
            "id": "req_status",
            "method": "pane.report_agent",
            "params": {
                "pane_id": pane_id,
                "source": "test",
                "agent": "pi",
                "state": state,
            },
        })
        .to_string(),
    );
    assert_eq!(response["result"]["type"], "ok");
}

fn workspace_get_status(socket_path: &Path, workspace_id: &str) -> String {
    let response = run_cli_json(socket_path, &["workspace", "get", workspace_id]);
    response["result"]["workspace"]["agent_status"]
        .as_str()
        .expect("workspace get agent_status")
        .to_owned()
}

fn workspace_list_status(socket_path: &Path, workspace_id: &str) -> String {
    let response = run_cli_json(socket_path, &["workspace", "list"]);
    response["result"]["workspaces"]
        .as_array()
        .expect("workspace list")
        .iter()
        .find(|workspace| workspace["workspace_id"] == workspace_id)
        .unwrap_or_else(|| panic!("workspace {workspace_id} missing from workspace list"))
        ["agent_status"]
        .as_str()
        .expect("workspace list agent_status")
        .to_owned()
}

fn assert_no_workspace_update_for(events: &[serde_json::Value], workspace_id: &str) {
    assert!(
        !events.iter().any(|event| {
            event["event"] == "workspace_updated"
                && event["data"]["workspace"]["workspace_id"] == workspace_id
        }),
        "false workspace.updated for {workspace_id}: {events:?}"
    );
}

#[test]
fn workspace_status_tracks_only_own_agents_across_tree_changes() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");
    let herdr = spawn_herdr(&config_home, &runtime_dir, &socket_path);
    wait_for_socket(&socket_path, Duration::from_secs(5));

    let mkdir = |name: &str| {
        let dir = base.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir.display().to_string()
    };

    let parent = run_cli_json(
        &socket_path,
        &["workspace", "create", "--cwd", &mkdir("parent")],
    );
    let parent_id = parent["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();
    let parent_pane = parent["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    report_pane_status(&socket_path, &parent_pane, "idle");
    assert_eq!(workspace_get_status(&socket_path, &parent_id), "idle");
    assert_eq!(workspace_list_status(&socket_path, &parent_id), "idle");

    let mut events = EventReader::open(
        &socket_path,
        serde_json::json!([
            {"type": "workspace.updated"},
            {"type": "workspace.created"},
            {"type": "workspace.closed"}
        ]),
    );
    let child = run_cli_json(
        &socket_path,
        &[
            "workspace",
            "create",
            "--parent",
            &parent_id,
            "--cwd",
            &mkdir("child"),
        ],
    );
    let child_id = child["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();
    let child_pane = child["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let created = events.until_event("workspace_created", |event| {
        event["data"]["workspace"]["workspace_id"] == child_id
    });
    assert_no_workspace_update_for(&created, &parent_id);
    assert_eq!(workspace_get_status(&socket_path, &parent_id), "idle");
    assert_eq!(workspace_list_status(&socket_path, &parent_id), "idle");

    for (state, status) in [("working", "working"), ("blocked", "blocked")] {
        let mut child_events = EventReader::open(
            &socket_path,
            serde_json::json!([
                {"type": "workspace.updated"},
                {"type": "workspace.closed"},
                {"type": "pane.agent_status_changed", "pane_id": child_pane, "agent_status": status}
            ]),
        );
        report_pane_status(&socket_path, &child_pane, state);
        let seen = child_events.until_event("pane.agent_status_changed", |event| {
            event["data"]["pane_id"] == child_pane && event["data"]["agent_status"] == status
        });
        assert_no_workspace_update_for(&seen, &parent_id);
        assert_eq!(workspace_get_status(&socket_path, &parent_id), "idle");
        assert_eq!(workspace_list_status(&socket_path, &parent_id), "idle");
        assert_eq!(workspace_get_status(&socket_path, &child_id), status);
    }

    let mut sibling_events = EventReader::open(
        &socket_path,
        serde_json::json!([
            {"type": "workspace.updated"},
            {"type": "workspace.created"}
        ]),
    );
    let sibling = run_cli_json(
        &socket_path,
        &["workspace", "create", "--cwd", &mkdir("sibling")],
    );
    let sibling_id = sibling["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();
    let sibling_pane = sibling["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let created_sibling = sibling_events.until_event("workspace_created", |event| {
        event["data"]["workspace"]["workspace_id"] == sibling_id
    });
    assert_no_workspace_update_for(&created_sibling, &parent_id);
    let mut sibling_status_events = EventReader::open(
        &socket_path,
        serde_json::json!([
            {"type": "workspace.updated"},
            {"type": "pane.agent_status_changed", "pane_id": sibling_pane, "agent_status": "blocked"}
        ]),
    );
    report_pane_status(&socket_path, &sibling_pane, "blocked");
    let sibling_changed = sibling_status_events.until_event("pane.agent_status_changed", |event| {
        event["data"]["pane_id"] == sibling_pane && event["data"]["agent_status"] == "blocked"
    });
    assert_no_workspace_update_for(&sibling_changed, &parent_id);
    assert_eq!(workspace_get_status(&socket_path, &parent_id), "idle");
    assert_eq!(workspace_get_status(&socket_path, &sibling_id), "blocked");

    let repo = base.join("repo");
    create_committed_repo(&repo);
    let root = run_cli_json(
        &socket_path,
        &["workspace", "create", "--cwd", repo.to_str().unwrap()],
    );
    let root_id = root["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();
    let root_pane = root["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    report_pane_status(&socket_path, &root_pane, "idle");
    assert_eq!(workspace_get_status(&socket_path, &root_id), "idle");

    let checkout = base.join("checkout");
    let mut linked_events = EventReader::open(
        &socket_path,
        serde_json::json!([
            {"type": "workspace.updated"},
            {"type": "workspace.created"}
        ]),
    );
    let linked = run_cli_json(
        &socket_path,
        &[
            "worktree",
            "create",
            "--cwd",
            repo.to_str().unwrap(),
            "--branch",
            "worktree/status-own",
            "--path",
            checkout.to_str().unwrap(),
            "--json",
        ],
    );
    let linked_id = linked["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_string();
    let opened = linked_events.until_event("workspace_created", |event| {
        event["data"]["workspace"]["workspace_id"] == linked_id
    });
    assert_no_workspace_update_for(&opened, &parent_id);
    assert_no_workspace_update_for(&opened, &sibling_id);
    for event in &opened {
        if event["event"] == "workspace_updated"
            && event["data"]["workspace"]["workspace_id"] == root_id
        {
            assert_eq!(event["data"]["workspace"]["agent_status"], "idle");
        }
    }
    assert_eq!(workspace_get_status(&socket_path, &root_id), "idle");

    let linked_pane = linked["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut linked_status_events = EventReader::open(
        &socket_path,
        serde_json::json!([
            {"type": "workspace.updated"},
            {"type": "pane.agent_status_changed", "pane_id": linked_pane, "agent_status": "blocked"}
        ]),
    );
    report_pane_status(&socket_path, &linked_pane, "blocked");
    let linked_changed = linked_status_events.until_event("pane.agent_status_changed", |event| {
        event["data"]["pane_id"] == linked_pane && event["data"]["agent_status"] == "blocked"
    });
    assert_no_workspace_update_for(&linked_changed, &root_id);
    assert_no_workspace_update_for(&linked_changed, &parent_id);
    assert_eq!(workspace_get_status(&socket_path, &root_id), "idle");
    assert_eq!(workspace_get_status(&socket_path, &linked_id), "blocked");
    assert_eq!(workspace_list_status(&socket_path, &root_id), "idle");

    let mut close_events = EventReader::open(
        &socket_path,
        serde_json::json!([
            {"type": "workspace.updated"},
            {"type": "workspace.closed"}
        ]),
    );
    let closed = run_cli(&socket_path, &["workspace", "close", &child_id]);
    assert!(closed.status.success());
    let closed_seen = close_events.until_event("workspace_closed", |event| {
        event["data"]["workspace_id"] == child_id
    });
    assert_no_workspace_update_for(&closed_seen, &parent_id);
    assert_eq!(workspace_get_status(&socket_path, &parent_id), "idle");
    assert_eq!(workspace_list_status(&socket_path, &parent_id), "idle");

    cleanup_spawned_herdr(herdr, base);
}

//! Внешние поведенческие проверки `agent-session-authority` и `agent-program-status`.
//!
//! Проверки идут через публичный JSON API изолированного сервера Herdr, реальную
//! панель с PTY и управляемые двойники процессов. Ожидание — только по событиям
//! продукта и файлам-отметкам двойников.
#![cfg(unix)]

pub mod support;

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use support::{
    cleanup_test_base, register_runtime_dir, register_spawned_herdr_pid,
    unregister_spawned_herdr_pid, wait_for_file,
};

const REPLY_PREFIX: &str =
    "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth";

const DEFAULT_CONFIG: &str = "onboarding = false\n";

fn unique_base() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    PathBuf::from(format!("/tmp/hasa-{}-{nanos}", std::process::id()))
}

fn write_executable(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

/// Двойник агента: печатает текст экрана, отправляет gated OSC 7501 отчёты и
/// живёт до файла остановки.
fn write_fake_agent(base: &Path, name: &str, screen: &str, osc_payloads: &[&str]) {
    let script = format!(
        "#!/bin/sh\nBASE='{base}'\n: > \"$BASE/{name}-started\"\nprintf '%s\\n' \"{screen}\"\n{osc}{wait}\n",
        base = base.display(),
        name = name,
        screen = screen,
        osc = gated_osc_block(name, osc_payloads),
        wait = stop_loop(name),
    );
    write_executable(&base.join("bin").join(name), &script);
    if !osc_payloads.is_empty() {
        fs::write(
            base.join(format!("{name}-osc")),
            osc_payloads.join("\n") + "\n",
        )
        .unwrap();
    }
}

/// Обёртка: отправляет OSC 7501 до появления процесса агента, затем запускает его.
fn write_osc_before_agent_wrapper(base: &Path, wrapper: &str, agent: &str, osc_payloads: &[&str]) {
    let script = format!(
        "#!/bin/sh\nBASE='{base}'\n{osc}while [ ! -f \"$BASE/start-{agent}\" ]; do sleep 0.05; done\nexec \"$BASE/bin/{agent}\"\n",
        base = base.display(),
        osc = immediate_osc_block(osc_payloads),
        agent = agent,
    );
    write_executable(&base.join("bin").join(wrapper), &script);
}

/// Не-агентный helper: отправляет gated OSC 7501 отчёты и держит панель занятой.
fn write_osc_helper(base: &Path, name: &str, osc_payloads: &[&str]) {
    let script = format!(
        "#!/bin/sh\nBASE='{base}'\n{osc}{wait}\n",
        base = base.display(),
        osc = gated_osc_block(name, osc_payloads),
        wait = stop_loop(name),
    );
    write_executable(&base.join("bin").join(name), &script);
    fs::write(
        base.join(format!("{name}-osc")),
        osc_payloads.join("\n") + "\n",
    )
    .unwrap();
}

fn gated_osc_block(name: &str, payloads: &[&str]) -> String {
    if payloads.is_empty() {
        return String::new();
    }
    format!(
        "n=0\nwhile IFS= read -r line; do\n  n=$((n+1))\n  while [ ! -f \"$BASE/{name}-osc-gate-$n\" ]; do sleep 0.05; done\n  printf '%b' \"$line\"\ndone < \"$BASE/{name}-osc\"\n",
        name = name,
    )
}

fn immediate_osc_block(payloads: &[&str]) -> String {
    payloads
        .iter()
        .map(|payload| format!("printf '%b' '{payload}'\n", payload = payload))
        .collect::<String>()
}

fn stop_loop(name: &str) -> String {
    format!(
        "while [ ! -f \"$BASE/{name}-stop\" ]; do sleep 0.05; done\n",
        name = name
    )
}

struct Server {
    base: PathBuf,
    socket: PathBuf,
    _master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let pid = self.child.process_id();
        support::stop_spawned_herdr(&mut *self.child);
        if let Some(pid) = pid {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                let mut status = 0;
                let result =
                    unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
                if result == pid as libc::pid_t || result == -1 {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            unregister_spawned_herdr_pid(Some(pid));
        }
        cleanup_test_base(&self.base);
    }
}

impl Server {
    fn start(base: &Path, config_toml: &str) -> Self {
        let config_home = base.join("config");
        let state_home = base.join("state");
        let runtime_dir = base.join("runtime");
        let socket_path = runtime_dir.join("herdr.sock");
        let bin_dir = base.join("bin");

        fs::create_dir_all(&config_home).unwrap();
        fs::create_dir_all(&state_home).unwrap();
        fs::create_dir_all(&runtime_dir).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();
        register_runtime_dir(&runtime_dir);
        for app_dir in ["herdr", "herdr-dev"] {
            fs::create_dir_all(config_home.join(app_dir)).unwrap();
            fs::write(config_home.join(app_dir).join("config.toml"), config_toml).unwrap();
        }

        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();

        let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_herdr"));
        support::isolate_herdr_test_process(&mut cmd);
        cmd.arg("server");
        cmd.env("XDG_CONFIG_HOME", &config_home);
        cmd.env("XDG_STATE_HOME", &state_home);
        cmd.env("XDG_RUNTIME_DIR", &runtime_dir);
        cmd.env("HERDR_SOCKET_PATH", &socket_path);
        cmd.env_remove("HERDR_CLIENT_SOCKET_PATH");
        cmd.env("SHELL", "/bin/sh");
        cmd.env_remove("HERDR_ENV");
        cmd.env_remove("HERDR_CONFIG_PATH");
        let inherited = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{}:{}", bin_dir.display(), inherited));

        let child = pair.slave.spawn_command(cmd).unwrap();
        register_spawned_herdr_pid(child.process_id());
        support::wait_for_socket(&socket_path, Duration::from_secs(10));

        Self {
            base: base.to_path_buf(),
            socket: socket_path,
            _master: pair.master,
            child,
        }
    }

    fn request(&self, method: &str, params: serde_json::Value) -> serde_json::Value {
        let mut stream = UnixStream::connect(&self.socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let line = serde_json::json!({"id": "req", "method": method, "params": params}).to_string();
        stream.write_all(line.as_bytes()).unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        let response = read_line(&mut stream);
        serde_json::from_slice(&response).unwrap_or_else(|err| {
            panic!(
                "invalid response for {method}: {err}: {}",
                String::from_utf8_lossy(&response)
            )
        })
    }

    fn ok(&self, method: &str, params: serde_json::Value) -> serde_json::Value {
        let response = self.request(method, params);
        assert!(
            response.get("error").is_none(),
            "{method} failed: {response}"
        );
        response
    }

    fn create_pane(&self) -> String {
        let created = self.ok(
            "workspace.create",
            serde_json::json!({"cwd": self.base.display().to_string(), "focus": true}),
        );
        created["result"]["root_pane"]["pane_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn run(&self, pane: &str, command: &str) {
        self.ok(
            "pane.send_text",
            serde_json::json!({"pane_id": pane, "text": command}),
        );
        self.ok(
            "pane.send_keys",
            serde_json::json!({"pane_id": pane, "keys": ["Enter"]}),
        );
    }

    fn pane_get(&self, pane: &str) -> serde_json::Value {
        self.ok("pane.get", serde_json::json!({"pane_id": pane}))["result"]["pane"].clone()
    }

    fn agent_get(&self, pane: &str) -> Option<serde_json::Value> {
        let response = self.request("agent.get", serde_json::json!({"target": pane}));
        response.get("result").map(|result| result["agent"].clone())
    }

    fn agent_list(&self) -> Vec<serde_json::Value> {
        self.ok("agent.list", serde_json::json!({}))["result"]["agents"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn explain(&self, pane: &str) -> serde_json::Value {
        self.request("agent.explain", serde_json::json!({"target": pane}))
    }

    fn report_session(&self, pane: &str, params: serde_json::Value) -> serde_json::Value {
        let mut params = params;
        params["pane_id"] = serde_json::Value::String(pane.to_string());
        self.request("pane.report_agent_session", params)
    }

    fn report_state(&self, pane: &str, params: serde_json::Value) -> serde_json::Value {
        let mut params = params;
        params["pane_id"] = serde_json::Value::String(pane.to_string());
        self.request("pane.report_agent", params)
    }

    fn subscribe(&self, pane: &str) -> Events {
        let mut stream = UnixStream::connect(&self.socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let line = serde_json::json!({
            "id": "sub",
            "method": "events.subscribe",
            "params": {"subscriptions": [
                {"type": "pane.agent_detected"},
                {"type": "pane.agent_status_changed", "pane_id": pane},
            ]}
        })
        .to_string();
        stream.write_all(line.as_bytes()).unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        let ack = read_line(&mut stream);
        let ack: serde_json::Value = serde_json::from_slice(&ack).unwrap();
        assert_eq!(ack["result"]["type"], "subscription_started", "{ack}");
        Events {
            stream,
            buf: Vec::new(),
            seen: Vec::new(),
        }
    }
}

fn read_line(stream: &mut UnixStream) -> Vec<u8> {
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => panic!("socket closed while reading a line"),
            Ok(_) => {
                if byte[0] == b'\n' {
                    return out;
                }
                out.push(byte[0]);
            }
            Err(err) => panic!("failed to read a line: {err}"),
        }
    }
}

fn event_name(value: &serde_json::Value) -> String {
    value["event"]
        .as_str()
        .unwrap_or_default()
        .replace(['_', '.'], "")
}

struct Events {
    stream: UnixStream,
    buf: Vec<u8>,
    seen: Vec<serde_json::Value>,
}

impl Events {
    fn next_event(&mut self, deadline: Instant) -> Option<serde_json::Value> {
        loop {
            if let Some(position) = self.buf.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=position).collect();
                let value: serde_json::Value = serde_json::from_slice(&line).unwrap();
                self.seen.push(value.clone());
                if value.get("event").is_some() {
                    return Some(value);
                }
                continue;
            }
            if Instant::now() >= deadline {
                return None;
            }
            let mut chunk = [0u8; 4096];
            match self.stream.read(&mut chunk) {
                Ok(0) => panic!(
                    "subscription closed; lines: {}",
                    serde_json::Value::Array(self.seen.clone())
                ),
                Ok(count) => self.buf.extend_from_slice(&chunk[..count]),
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(err) => panic!("subscription read failed: {err}"),
            }
        }
    }

    fn wait_for(
        &mut self,
        event: &str,
        description: &str,
        predicate: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        while let Some(value) = self.next_event(deadline) {
            if event_name(&value) == event.replace(['_', '.'], "") && predicate(&value) {
                return value;
            }
        }
        panic!(
            "timed out waiting for {event} ({description}); seen: {}",
            serde_json::Value::Array(self.seen.clone())
        );
    }

    fn wait_agent_detected(&mut self, agent: &str, released: bool) -> serde_json::Value {
        self.wait_for("pane.agent_detected", agent, |value| {
            value["data"]["agent"] == agent
                && value["data"]["released"].as_bool().unwrap_or(false) == released
        })
    }

    fn wait_status(&mut self, status: &str) -> serde_json::Value {
        self.wait_for("pane.agent_status_changed", status, |value| {
            value["data"]["agent_status"] == status
        })
    }
}

fn session_value(info: &serde_json::Value) -> Option<(String, String, String, String)> {
    let session = info.get("agent_session")?;
    if session.is_null() {
        return None;
    }
    Some((
        session["source"].as_str()?.to_string(),
        session["agent"].as_str()?.to_string(),
        session["kind"].as_str()?.to_string(),
        session["value"].as_str()?.to_string(),
    ))
}

fn assert_session(info: &serde_json::Value, source: &str, agent: &str, kind: &str, value: &str) {
    assert_eq!(
        session_value(info),
        Some((
            source.to_string(),
            agent.to_string(),
            kind.to_string(),
            value.to_string()
        )),
        "unexpected agent_session in {info}"
    );
}

fn assert_no_session(info: &serde_json::Value) {
    assert!(
        session_value(info).is_none(),
        "unexpected agent_session in {info}"
    );
}

fn authority_active(agent: Option<&serde_json::Value>) -> bool {
    agent
        .and_then(|agent| agent.get("screen_detection_skipped"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

fn gate(base: &Path, name: &str, step: usize) {
    fs::write(base.join(format!("{name}-osc-gate-{step}")), "go").unwrap();
}

fn stop(base: &Path, name: &str) {
    fs::write(base.join(format!("{name}-stop")), "stop").unwrap();
}

fn pi_session_params(path: &str, seq: u64, start_source: &str) -> serde_json::Value {
    serde_json::json!({
        "source": "herdr:pi",
        "agent": "pi",
        "agent_session_path": path,
        "session_start_source": start_source,
        "seq": seq,
    })
}

fn pi_state_params(path: &str, state: &str, seq: u64) -> serde_json::Value {
    serde_json::json!({
        "source": "herdr:pi",
        "agent": "pi",
        "state": state,
        "agent_session_path": path,
        "seq": seq,
    })
}

fn opencode_session_params(id: &str, start_source: &str, seq: Option<u64>) -> serde_json::Value {
    let mut params = serde_json::json!({
        "source": "herdr:opencode",
        "agent": "opencode",
        "agent_session_id": id,
        "session_start_source": start_source,
    });
    if let Some(seq) = seq {
        params["seq"] = serde_json::json!(seq);
    }
    params
}

fn opencode_state_params(id: &str, state: &str, seq: u64) -> serde_json::Value {
    serde_json::json!({
        "source": "herdr:opencode",
        "agent": "opencode",
        "state": state,
        "agent_session_id": id,
        "seq": seq,
    })
}

// ---------------------------------------------------------------------------
// agent-program-status: OSC 7501
// ---------------------------------------------------------------------------

#[test]
fn osc_7501_query_replies_with_bel_and_st_terminators() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    let bel_len = REPLY_PREFIX.len() + 1;
    let st_len = REPLY_PREFIX.len() + 2;
    write_executable(
        &base.join("bin").join("osc-query-helper"),
        &format!(
            "#!/bin/sh\nBASE='{base}'\nstty raw -echo\nprintf '\\033]7501;?\\007'\ndd bs=1 count={bel_len} 2>/dev/null > \"$BASE/reply-bel\"\nprintf '\\033]7501;?\\033\\\\'\ndd bs=1 count={st_len} 2>/dev/null > \"$BASE/reply-st\"\nwhile [ ! -f \"$BASE/osc-query-helper-stop\" ]; do sleep 0.05; done\n",
            base = base.display(),
        ),
    );
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    server.run(&pane, "osc-query-helper");

    wait_for_file(&base.join("reply-st"), Duration::from_secs(20));
    let bel = fs::read(base.join("reply-bel")).unwrap();
    let st = fs::read(base.join("reply-st")).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&bel),
        format!("{REPLY_PREFIX}\u{7}"),
        "BEL reply mismatch"
    );
    assert_eq!(
        String::from_utf8_lossy(&st),
        format!("{REPLY_PREFIX}\u{1b}\\"),
        "ST reply mismatch"
    );

    let pane_info = server.pane_get(&pane);
    assert!(pane_info["agent"].is_null(), "{pane_info}");
    assert_eq!(pane_info["agent_status"], "unknown", "{pane_info}");
}

#[test]
fn osc_7501_valid_reports_project_states_labels_and_clear() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_osc_helper(
        &base,
        "osc-helper",
        &[
            "\\033]7501;state=working:app=claude-code\\007",
            "\\033]7501;state=blocked\\007",
            "\\033]7501;state=done:app=pi\\007",
            "\\033]7501;state=error:app=pi\\007",
            "\\033]7501;state=clear\\007",
        ],
    );
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "osc-helper");

    gate(&base, "osc-helper", 1);
    events.wait_status("working");
    let pane_info = server.pane_get(&pane);
    assert_eq!(pane_info["agent"], "claude", "{pane_info}");
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert_eq!(agent["agent"], "claude", "{agent}");
    assert_eq!(agent["agent_status"], "working", "{agent}");
    let listed = server.agent_list();
    assert_eq!(listed[0]["agent"], "claude", "{listed:?}");
    assert_eq!(listed[0]["agent_status"], "working", "{listed:?}");

    gate(&base, "osc-helper", 2);
    events.wait_status("blocked");
    assert_eq!(server.pane_get(&pane)["agent_status"], "blocked");

    gate(&base, "osc-helper", 3);
    events.wait_status("idle");
    let pane_info = server.pane_get(&pane);
    assert_eq!(pane_info["agent"], "pi", "{pane_info}");
    assert_eq!(pane_info["agent_status"], "idle", "{pane_info}");

    // `error` отображается как `idle` с той же меткой: состояние уже совпадает,
    // поэтому чтение детерминировано независимо от момента обработки.
    gate(&base, "osc-helper", 4);
    let pane_info = server.pane_get(&pane);
    assert_eq!(pane_info["agent"], "pi", "{pane_info}");
    assert_eq!(pane_info["agent_status"], "idle", "{pane_info}");

    gate(&base, "osc-helper", 5);
    events.wait_for("pane.agent_detected", "release", |value| {
        value["data"]["released"].as_bool().unwrap_or(false)
    });
    let pane_info = server.pane_get(&pane);
    assert!(pane_info["agent"].is_null(), "{pane_info}");
    assert_eq!(pane_info["agent_status"], "unknown", "{pane_info}");
    assert!(server.agent_get(&pane).is_none(), "stale agent projection");
}

#[test]
fn osc_7501_invalid_reports_are_ignored() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_osc_helper(
        &base,
        "osc-helper",
        &[
            "\\033]7501;state=working:app=pi\\007",
            "\\033]7501;app=pi\\007",
            "\\033]7501;state=bogus\\007",
            "\\033]7501;state=clear:id=child\\007",
            "\\033]7501;state=working:app=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\\007",
            "\\033]7501;state=working:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa=x\\007",
            "\\033]7501;state=idle:app=omp\\007",
        ],
    );
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "osc-helper");

    gate(&base, "osc-helper", 1);
    events.wait_status("working");
    assert_eq!(server.pane_get(&pane)["agent"], "pi");

    for step in 2..=6 {
        gate(&base, "osc-helper", step);
    }
    gate(&base, "osc-helper", 7);
    events.wait_status("idle");

    let pane_info = server.pane_get(&pane);
    assert_eq!(pane_info["agent"], "omp", "{pane_info}");
    assert_eq!(pane_info["agent_status"], "idle", "{pane_info}");
    for event in &events.seen {
        if event["event"] != "pane.agent_status_changed" {
            continue;
        }
        let status = event["data"]["agent_status"].as_str().unwrap();
        assert!(
            status == "working" || status == "idle",
            "invalid report changed state: {event}"
        );
    }
}

#[test]
fn native_status_wins_over_screen_fallback_until_clear() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(
        &base,
        "pi",
        "Working...",
        &[
            "\\033]7501;state=blocked:app=pi\\007",
            "\\033]7501;state=clear\\007",
        ],
    );
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "pi");

    events.wait_agent_detected("pi", false);
    events.wait_status("working");

    gate(&base, "pi", 1);
    events.wait_status("blocked");
    assert_eq!(server.pane_get(&pane)["agent_status"], "blocked");

    // Экран по-прежнему показывает `Working...`: fallback не должен перекрыть
    // активный нативный статус.
    let waited = server.request(
        "agent.wait",
        serde_json::json!({"target": pane, "until": ["working"], "timeout_ms": 3000}),
    );
    assert_eq!(
        waited["error"]["code"], "timeout",
        "screen fallback overrode the active native status: {waited}"
    );
    assert_eq!(server.pane_get(&pane)["agent_status"], "blocked");

    gate(&base, "pi", 2);
    // Нативный статус снят: панель следует существующему fallback. Детектор
    // заново собирает доказательство процесса и возвращается к экранному
    // состоянию, которое распознаёт текст `Working...`.
    events.wait_status("unknown");
    events.wait_status("working");
    let waited = server.request(
        "agent.wait",
        serde_json::json!({"target": pane, "until": ["working"], "timeout_ms": 20000}),
    );
    assert_eq!(
        waited["result"]["agent"]["agent_status"], "working",
        "fallback did not take over after clear: {waited}"
    );
    assert_eq!(server.pane_get(&pane)["agent_status"], "working");
}

#[test]
fn full_lifecycle_reports_apply_under_active_native_status() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(
        &base,
        "pi",
        "ready",
        &[
            "\\033]7501;state=blocked:app=pi\\007",
            "\\033]7501;state=clear\\007",
        ],
    );
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "pi");

    events.wait_agent_detected("pi", false);
    gate(&base, "pi", 1);
    events.wait_status("blocked");

    let session_path = base.join("pi-session.jsonl");
    let path = session_path.display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&path, 1, "startup"))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, pi_state_params(&path, "working", 2))["result"]["type"],
        "ok"
    );

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &path);
    assert_eq!(pane_info["agent_status"], "blocked", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert_session(&agent, "herdr:pi", "pi", "path", &path);
    assert_eq!(agent["agent_status"], "blocked", "{agent}");
    assert!(authority_active(Some(&agent)), "{agent}");
    let listed = server.agent_list();
    assert_session(&listed[0], "herdr:pi", "pi", "path", &path);

    gate(&base, "pi", 2);
    events.wait_status("working");
    let pane_info = server.pane_get(&pane);
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    assert_session(&pane_info, "herdr:pi", "pi", "path", &path);
}

#[test]
fn report_before_process_is_held_until_process_under_native_status() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "pi", "ready", &["\\033]7501;state=clear\\007"]);
    write_osc_before_agent_wrapper(
        &base,
        "osc-first",
        "pi",
        &["\\033]7501;state=blocked:app=pi\\007"],
    );
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "osc-first");

    // Нативный статус активен до появления процесса агента.
    events.wait_agent_detected("pi", false);

    let session_path = base.join("held-session.jsonl");
    let path = session_path.display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&path, 1, "startup"))["result"]["type"],
        "ok"
    );
    let pane_info = server.pane_get(&pane);
    assert_no_session(&pane_info);
    assert_eq!(pane_info["agent_status"], "blocked", "{pane_info}");
    assert!(!authority_active(server.agent_get(&pane).as_ref()));

    fs::write(base.join("start-pi"), "go").unwrap();
    wait_for_file(&base.join("pi-started"), Duration::from_secs(20));

    assert_eq!(
        server.report_state(&pane, pi_state_params(&path, "working", 2))["result"]["type"],
        "ok"
    );

    gate(&base, "pi", 1);
    events.wait_status("working");

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &path);
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    assert_eq!(pane_info["foreground_process"], "pi", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(authority_active(Some(&agent)), "{agent}");
}

#[test]
fn process_exit_clears_active_native_status() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(
        &base,
        "omp",
        "ready",
        &["\\033]7501;state=working:app=omp\\007"],
    );
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "omp");

    events.wait_agent_detected("omp", false);
    gate(&base, "omp", 1);
    events.wait_status("working");

    stop(&base, "omp");
    events.wait_for("pane.agent_detected", "release on exit", |value| {
        value["data"]["released"] == true
    });

    let pane_info = server.pane_get(&pane);
    assert!(pane_info["agent"].is_null(), "{pane_info}");
    assert_ne!(pane_info["agent_status"], "working", "{pane_info}");
    assert!(server.agent_get(&pane).is_none(), "stale agent projection");
    assert!(server.agent_list().is_empty(), "stale agent in agent.list");
}

// ---------------------------------------------------------------------------
// agent-session-authority: применение и удержание отчётов
// ---------------------------------------------------------------------------

#[test]
fn pi_startup_before_process_detection_applies_session_without_authority() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "pi", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);

    let session_path = base.join("pi-startup.jsonl");
    let path = session_path.display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&path, 1, "startup"))["result"]["type"],
        "ok"
    );
    let pane_info = server.pane_get(&pane);
    assert_no_session(&pane_info);
    assert!(!authority_active(server.agent_get(&pane).as_ref()));

    server.run(&pane, "pi");
    events.wait_agent_detected("pi", false);

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &path);
    let agent = server.agent_get(&pane).expect("agent projection");
    assert_session(&agent, "herdr:pi", "pi", "path", &path);
    assert!(!authority_active(Some(&agent)), "{agent}");
}

#[test]
fn opencode_select_without_seq_before_process_detection_applies_session_without_authority() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "opencode", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);

    assert_eq!(
        server.report_session(&pane, opencode_session_params("ses-before", "select", None))
            ["result"]["type"],
        "ok"
    );
    assert_no_session(&server.pane_get(&pane));

    server.run(&pane, "opencode");
    events.wait_agent_detected("opencode", false);

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:opencode", "opencode", "id", "ses-before");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(!authority_active(Some(&agent)), "{agent}");
}

#[test]
fn state_report_before_session_report_applies_session_and_authority() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "pi", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "pi");
    events.wait_agent_detected("pi", false);

    let session_path = base.join("pi-order.jsonl");
    let path = session_path.display().to_string();
    assert_eq!(
        server.report_state(&pane, pi_state_params(&path, "working", 2))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_session(&pane, pi_session_params(&path, 1, "startup"))["result"]["type"],
        "ok"
    );

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &path);
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(authority_active(Some(&agent)), "{agent}");
}

#[test]
fn session_report_before_state_report_applies_session_and_authority() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "pi", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "pi");
    events.wait_agent_detected("pi", false);

    let session_path = base.join("pi-order2.jsonl");
    let path = session_path.display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&path, 1, "startup"))["result"]["type"],
        "ok"
    );
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(!authority_active(Some(&agent)), "{agent}");

    assert_eq!(
        server.report_state(&pane, pi_state_params(&path, "working", 2))["result"]["type"],
        "ok"
    );

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &path);
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(authority_active(Some(&agent)), "{agent}");
}

#[test]
fn opencode_select_without_seq_is_idempotent_without_authority() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(
        &base,
        "opencode",
        "ready",
        &["\\033]7501;state=blocked:app=opencode\\007"],
    );
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "opencode");
    events.wait_agent_detected("opencode", false);
    gate(&base, "opencode", 1);
    events.wait_status("blocked");

    assert_eq!(
        server.report_session(&pane, opencode_session_params("ses-a", "select", None))["result"]
            ["type"],
        "ok"
    );
    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:opencode", "opencode", "id", "ses-a");
    assert_eq!(pane_info["agent_status"], "blocked", "{pane_info}");

    assert_eq!(
        server.report_session(&pane, opencode_session_params("ses-a", "select", None))["result"]
            ["type"],
        "ok"
    );
    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:opencode", "opencode", "id", "ses-a");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(!authority_active(Some(&agent)), "{agent}");
}

#[test]
fn first_state_report_after_opencode_select_creates_authority() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(
        &base,
        "opencode",
        "ready",
        &["\\033]7501;state=blocked:app=opencode\\007"],
    );
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "opencode");
    events.wait_agent_detected("opencode", false);
    gate(&base, "opencode", 1);
    events.wait_status("blocked");

    assert_eq!(
        server.report_session(&pane, opencode_session_params("ses-a", "select", None))["result"]
            ["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, opencode_state_params("ses-a", "working", 5))["result"]["type"],
        "ok"
    );

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:opencode", "opencode", "id", "ses-a");
    assert_eq!(pane_info["agent_status"], "blocked", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(authority_active(Some(&agent)), "{agent}");
}

#[test]
fn opencode_startup_after_detection_replaces_session() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "opencode", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "opencode");
    events.wait_agent_detected("opencode", false);

    assert_eq!(
        server.report_session(&pane, opencode_session_params("ses-a", "select", None))["result"]
            ["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, opencode_state_params("ses-a", "idle", 1))["result"]["type"],
        "ok"
    );
    assert!(authority_active(server.agent_get(&pane).as_ref()));

    assert_eq!(
        server.report_session(&pane, opencode_session_params("ses-b", "startup", Some(2)))
            ["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, opencode_state_params("ses-b", "working", 3))["result"]["type"],
        "ok"
    );

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:opencode", "opencode", "id", "ses-b");
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(authority_active(Some(&agent)), "{agent}");
}

#[test]
fn opencode_startup_repeat_same_session_is_idempotent() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "opencode", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "opencode");
    events.wait_agent_detected("opencode", false);

    assert_eq!(
        server.report_session(&pane, opencode_session_params("ses-a", "startup", Some(1)))
            ["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, opencode_state_params("ses-a", "working", 2))["result"]["type"],
        "ok"
    );
    let before = server.agent_get(&pane).expect("agent projection");

    assert_eq!(
        server.report_session(&pane, opencode_session_params("ses-a", "startup", Some(3)))
            ["result"]["type"],
        "ok"
    );

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:opencode", "opencode", "id", "ses-a");
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(authority_active(Some(&agent)), "{agent}");
    assert_eq!(agent["state_change_seq"], before["state_change_seq"]);
}

#[test]
fn pi_restart_applies_held_reports_after_new_process() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "pi", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "pi");
    events.wait_agent_detected("pi", false);

    let first = base.join("pi-first.jsonl").display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&first, 1, "startup"))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, pi_state_params(&first, "working", 2))["result"]["type"],
        "ok"
    );

    stop(&base, "pi");
    events.wait_for("pane.agent_detected", "release on exit", |value| {
        value["data"]["released"] == true
    });
    fs::remove_file(base.join("pi-stop")).unwrap();

    let second = base.join("pi-second.jsonl").display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&second, 3, "startup"))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, pi_state_params(&second, "working", 4))["result"]["type"],
        "ok"
    );
    assert_no_session(&server.pane_get(&pane));

    server.run(&pane, "pi");
    events.wait_agent_detected("pi", false);

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &second);
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(authority_active(Some(&agent)), "{agent}");
}

#[test]
fn opencode_restart_applies_held_reports_and_replaces_session() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "opencode", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "opencode");
    events.wait_agent_detected("opencode", false);

    assert_eq!(
        server.report_session(&pane, opencode_session_params("ses-a", "select", None))["result"]
            ["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, opencode_state_params("ses-a", "idle", 1))["result"]["type"],
        "ok"
    );

    stop(&base, "opencode");
    events.wait_for("pane.agent_detected", "release on exit", |value| {
        value["data"]["released"] == true
    });
    fs::remove_file(base.join("opencode-stop")).unwrap();

    assert_eq!(
        server.report_session(&pane, opencode_session_params("ses-b", "startup", Some(2)))
            ["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, opencode_state_params("ses-b", "working", 3))["result"]["type"],
        "ok"
    );
    assert_no_session(&server.pane_get(&pane));

    server.run(&pane, "opencode");
    events.wait_agent_detected("opencode", false);

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:opencode", "opencode", "id", "ses-b");
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(authority_active(Some(&agent)), "{agent}");
}

// ---------------------------------------------------------------------------
// agent-session-authority: проекции, события и explain
// ---------------------------------------------------------------------------

#[test]
fn projections_events_and_agent_wait_reflect_authority() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "pi", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "pi");
    events.wait_agent_detected("pi", false);

    let path = base.join("pi-projections.jsonl").display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&path, 1, "startup"))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, pi_state_params(&path, "working", 2))["result"]["type"],
        "ok"
    );
    events.wait_status("working");

    let waiting = {
        let socket = server.socket.clone();
        let pane = pane.clone();
        thread::spawn(move || {
            let mut stream = UnixStream::connect(&socket).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(30)))
                .unwrap();
            let line = serde_json::json!({
                "id": "wait",
                "method": "agent.wait",
                "params": {"target": pane, "until": ["blocked"], "timeout_ms": 20000}
            })
            .to_string();
            stream.write_all(line.as_bytes()).unwrap();
            stream.write_all(b"\n").unwrap();
            stream.flush().unwrap();
            serde_json::from_slice::<serde_json::Value>(&read_line(&mut stream)).unwrap()
        })
    };

    assert_eq!(
        server.report_state(&pane, pi_state_params(&path, "blocked", 3))["result"]["type"],
        "ok"
    );
    let waited = waiting.join().unwrap();
    assert_eq!(
        waited["result"]["agent"]["agent_status"], "blocked",
        "{waited}"
    );
    events.wait_status("blocked");

    let pane_info = server.pane_get(&pane);
    assert_eq!(pane_info["agent_status"], "blocked", "{pane_info}");
    assert_session(&pane_info, "herdr:pi", "pi", "path", &path);
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(agent["screen_detection_skipped"].as_bool().unwrap_or(false));
    assert_session(&agent, "herdr:pi", "pi", "path", &path);
    let listed = server.agent_list();
    assert!(listed[0]["screen_detection_skipped"]
        .as_bool()
        .unwrap_or(false));

    let explain = server.explain(&pane);
    assert_eq!(
        explain["result"]["explain"]["screen_detection_skipped"],
        true
    );
    assert_eq!(
        explain["result"]["explain"]["screen_detection_skip_reason"],
        "full_lifecycle_hook_authority"
    );
    assert!(explain["result"]["explain"]["fallback_reason"].is_null());

    assert_eq!(
        server.report_state(&pane, pi_state_params(&path, "idle", 4))["result"]["type"],
        "ok"
    );
    events.wait_status("idle");
    assert_eq!(server.pane_get(&pane)["agent_status"], "idle");
}

#[test]
fn explain_reports_hook_authority_under_native_status() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(
        &base,
        "pi",
        "ready",
        &["\\033]7501;state=blocked:app=pi\\007"],
    );
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "pi");
    events.wait_agent_detected("pi", false);
    gate(&base, "pi", 1);
    events.wait_status("blocked");

    let path = base.join("pi-explain.jsonl").display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&path, 1, "startup"))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, pi_state_params(&path, "working", 2))["result"]["type"],
        "ok"
    );

    let explain = server.explain(&pane);
    let explain = &explain["result"]["explain"];
    assert_eq!(explain["screen_detection_skipped"], true, "{explain}");
    assert_eq!(
        explain["screen_detection_skip_reason"], "full_lifecycle_hook_authority",
        "{explain}"
    );
    assert!(explain["fallback_reason"].is_null(), "{explain}");
    assert_eq!(explain["state"], "blocked", "{explain}");
    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &path);
}

// ---------------------------------------------------------------------------
// agent-session-authority: устаревшие и чужие отчёты
// ---------------------------------------------------------------------------

#[test]
fn stale_seq_and_replaced_session_do_not_change_state() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "pi", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "pi");
    events.wait_agent_detected("pi", false);

    let session_a = base.join("pi-a.jsonl").display().to_string();
    let session_b = base.join("pi-b.jsonl").display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&session_a, 1, "startup"))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, pi_state_params(&session_a, "working", 2))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_session(&pane, pi_session_params(&session_b, 3, "new"))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, pi_state_params(&session_b, "working", 4))["result"]["type"],
        "ok"
    );
    let before = server.agent_get(&pane).expect("agent projection");

    let stale_seq = server.report_state(&pane, pi_state_params(&session_b, "idle", 4));
    assert_eq!(stale_seq["result"]["type"], "ok");
    let stale_session = server.report_session(&pane, pi_session_params(&session_a, 5, "resume"));
    assert_eq!(stale_session["result"]["type"], "ok");
    let stale_session_state = server.report_state(&pane, pi_state_params(&session_a, "idle", 6));
    assert_eq!(stale_session_state["result"]["type"], "ok");

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &session_b);
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert_eq!(agent["state_change_seq"], before["state_change_seq"]);

    assert_eq!(
        server.report_state(&pane, pi_state_params(&session_b, "blocked", 7))["result"]["type"],
        "ok"
    );
    events.wait_status("blocked");
    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &session_b);
    assert_eq!(pane_info["agent_status"], "blocked", "{pane_info}");
}

#[test]
fn foreign_owner_report_does_not_replace_state() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "pi", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "pi");
    events.wait_agent_detected("pi", false);

    let path = base.join("pi-owner.jsonl").display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&path, 1, "startup"))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, pi_state_params(&path, "working", 2))["result"]["type"],
        "ok"
    );
    let before = server.agent_get(&pane).expect("agent projection");

    let foreign_session = server.report_session(
        &pane,
        serde_json::json!({
            "source": "herdr:omp",
            "agent": "omp",
            "agent_session_path": base.join("omp.jsonl").display().to_string(),
            "session_start_source": "startup",
            "seq": 1,
        }),
    );
    assert_eq!(foreign_session["result"]["type"], "ok");
    let foreign_state = server.report_state(
        &pane,
        serde_json::json!({
            "source": "herdr:omp",
            "agent": "omp",
            "state": "idle",
            "seq": 2,
        }),
    );
    assert_eq!(foreign_state["result"]["type"], "ok");

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &path);
    assert_eq!(pane_info["agent"], "pi", "{pane_info}");
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(authority_active(Some(&agent)), "{agent}");
    assert_eq!(agent["state_change_seq"], before["state_change_seq"]);

    assert_eq!(
        server.report_state(&pane, pi_state_params(&path, "idle", 3))["result"]["type"],
        "ok"
    );
    events.wait_status("idle");
    assert_eq!(server.pane_get(&pane)["agent_status"], "idle");
}

#[test]
fn report_without_process_or_after_exit_creates_nothing() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "pi", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);

    let foreign_session = |path: &str, seq: u64| {
        serde_json::json!({
            "source": "herdr:omp",
            "agent": "omp",
            "agent_session_path": path,
            "session_start_source": "startup",
            "seq": seq,
        })
    };
    let foreign_state = |seq: u64| {
        serde_json::json!({
            "source": "herdr:omp",
            "agent": "omp",
            "state": "working",
            "seq": seq,
        })
    };

    // Пустая панель без соответствующего живого процесса: чужой отчёт получает
    // `ok` и ничего не создаёт.
    let empty_baseline = server.pane_get(&pane);
    let omp_path = base.join("omp-foreign.jsonl").display().to_string();
    assert_eq!(
        server.report_session(&pane, foreign_session(&omp_path, 1))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, foreign_state(2))["result"]["type"],
        "ok"
    );
    let pane_info = server.pane_get(&pane);
    assert_no_session(&pane_info);
    assert_eq!(pane_info["agent"], empty_baseline["agent"], "{pane_info}");
    assert_eq!(
        pane_info["agent_status"], empty_baseline["agent_status"],
        "{pane_info}"
    );
    assert!(server.agent_get(&pane).is_none());

    // Последующий валидный запуск с новым живым процессом и отчётом применяется.
    server.run(&pane, "pi");
    events.wait_agent_detected("pi", false);
    let path = base.join("pi-first.jsonl").display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&path, 1, "startup"))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, pi_state_params(&path, "working", 2))["result"]["type"],
        "ok"
    );
    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &path);
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");

    // Панель после окончательного выхода агента.
    stop(&base, "pi");
    events.wait_for("pane.agent_detected", "release on exit", |value| {
        value["data"]["released"].as_bool().unwrap_or(false)
    });
    fs::remove_file(base.join("pi-stop")).unwrap();

    let baseline = server.pane_get(&pane);
    assert_no_session(&baseline);
    assert!(baseline["agent"].is_null(), "{baseline}");
    assert!(server.agent_get(&pane).is_none());

    let late_path = base.join("omp-late.jsonl").display().to_string();
    assert_eq!(
        server.report_session(&pane, foreign_session(&late_path, 3))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, foreign_state(4))["result"]["type"],
        "ok"
    );
    let pane_info = server.pane_get(&pane);
    assert_no_session(&pane_info);
    assert_eq!(pane_info["agent"], baseline["agent"], "{pane_info}");
    assert_eq!(
        pane_info["agent_status"], baseline["agent_status"],
        "{pane_info}"
    );
    assert!(server.agent_get(&pane).is_none());

    // Новый живой процесс и валидный отчёт применяются.
    server.run(&pane, "pi");
    events.wait_agent_detected("pi", false);
    let valid = base.join("pi-valid.jsonl").display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&valid, 3, "startup"))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, pi_state_params(&valid, "working", 4))["result"]["type"],
        "ok"
    );
    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &valid);
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    assert!(authority_active(server.agent_get(&pane).as_ref()));
}

// ---------------------------------------------------------------------------
// agent-session-authority: session-only источники и Claude
// ---------------------------------------------------------------------------

#[test]
fn session_only_integration_gets_session_without_authority() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "hermes", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "hermes");
    events.wait_agent_detected("hermes", false);

    let before = server.pane_get(&pane);
    assert_eq!(
        server.report_session(
            &pane,
            serde_json::json!({
                "source": "herdr:hermes",
                "agent": "hermes",
                "agent_session_id": "hermes-session",
                "session_start_source": "startup",
                "seq": 1,
            })
        )["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(
            &pane,
            serde_json::json!({
                "source": "herdr:hermes",
                "agent": "hermes",
                "state": "working",
                "seq": 2,
            })
        )["result"]["type"],
        "ok"
    );

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:hermes", "hermes", "id", "hermes-session");
    assert_eq!(pane_info["agent_status"], before["agent_status"]);
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(!authority_active(Some(&agent)), "{agent}");
    let explain = server.explain(&pane);
    assert_ne!(
        explain["result"]["explain"]["screen_detection_skip_reason"],
        "full_lifecycle_hook_authority"
    );
}

#[test]
fn claude_reserved_source_gets_session_without_authority() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "claude", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "claude");
    events.wait_agent_detected("claude", false);

    let before = server.pane_get(&pane);
    assert_eq!(
        server.report_session(
            &pane,
            serde_json::json!({
                "source": "herdr:claude",
                "agent": "claude",
                "agent_session_id": "claude-session",
                "session_start_source": "startup",
                "seq": 1,
            })
        )["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(
            &pane,
            serde_json::json!({
                "source": "herdr:claude",
                "agent": "claude",
                "state": "working",
                "seq": 2,
            })
        )["result"]["type"],
        "ok"
    );

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:claude", "claude", "id", "claude-session");
    assert_eq!(pane_info["agent_status"], before["agent_status"]);
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(!authority_active(Some(&agent)), "{agent}");
    let explain = server.explain(&pane);
    assert_ne!(
        explain["result"]["explain"]["screen_detection_skip_reason"],
        "full_lifecycle_hook_authority"
    );
}

// ---------------------------------------------------------------------------
// agent-session-authority: resume_argv
// ---------------------------------------------------------------------------

#[test]
fn invalid_resume_argv_is_rejected_synchronously() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "pi", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "pi");
    events.wait_agent_detected("pi", false);

    let path = base.join("pi-resume.jsonl").display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&path, 1, "startup"))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, pi_state_params(&path, "working", 2))["result"]["type"],
        "ok"
    );
    let before = server.agent_get(&pane).expect("agent projection");

    let invalid = server.report_state(
        &pane,
        serde_json::json!({
            "source": "herdr:pi",
            "agent": "pi",
            "state": "idle",
            "agent_session_path": path,
            "seq": 3,
            "resume_argv": ["/usr/bin/pi", "--session", path],
        }),
    );
    assert_eq!(invalid["error"]["code"], "invalid_resume_argv", "{invalid}");

    let invalid_session = server.report_session(
        &pane,
        serde_json::json!({
            "source": "herdr:pi",
            "agent": "pi",
            "agent_session_path": base.join("pi-other.jsonl").display().to_string(),
            "session_start_source": "new",
            "seq": 4,
            "resume_argv": [""],
        }),
    );
    assert_eq!(
        invalid_session["error"]["code"], "invalid_resume_argv",
        "{invalid_session}"
    );

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &path);
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert_eq!(agent["state_change_seq"], before["state_change_seq"]);
}

#[test]
fn resume_not_accepted_and_ok_without_recording() {
    let base = unique_base();
    fs::create_dir_all(base.join("bin")).unwrap();
    write_fake_agent(&base, "pi", "ready", &[]);
    let server = Server::start(&base, DEFAULT_CONFIG);
    let pane = server.create_pane();
    let mut events = server.subscribe(&pane);
    server.run(&pane, "pi");
    events.wait_agent_detected("pi", false);

    let path = base.join("pi-owner-resume.jsonl").display().to_string();
    assert_eq!(
        server.report_session(&pane, pi_session_params(&path, 1, "startup"))["result"]["type"],
        "ok"
    );
    assert_eq!(
        server.report_state(&pane, pi_state_params(&path, "working", 2))["result"]["type"],
        "ok"
    );

    let foreign_state = server.report_state(
        &pane,
        serde_json::json!({
            "source": "herdr:omp",
            "agent": "omp",
            "state": "working",
            "seq": 1,
            "resume_argv": ["omp", "--resume=other"],
        }),
    );
    assert_eq!(
        foreign_state["error"]["code"], "resume_not_accepted",
        "{foreign_state}"
    );

    let unofficial_session = server.report_session(
        &pane,
        serde_json::json!({
            "source": "custom:intruder",
            "agent": "intruder",
            "agent_session_id": "intruder-session",
            "session_start_source": "startup",
            "seq": 1,
            "resume_argv": ["intruder", "--resume"],
        }),
    );
    assert_eq!(
        unofficial_session["error"]["code"], "resume_not_accepted",
        "{unofficial_session}"
    );

    let official_new_session = server.report_session(
        &pane,
        serde_json::json!({
            "source": "herdr:omp",
            "agent": "omp",
            "agent_session_id": "omp-new-session",
            "session_start_source": "startup",
            "seq": 1,
            "resume_argv": ["omp", "--resume=omp-new-session"],
        }),
    );
    assert_eq!(official_new_session["result"]["type"], "ok");

    let pane_info = server.pane_get(&pane);
    assert_session(&pane_info, "herdr:pi", "pi", "path", &path);
    assert_eq!(pane_info["agent"], "pi", "{pane_info}");
    assert_eq!(pane_info["agent_status"], "working", "{pane_info}");
    let agent = server.agent_get(&pane).expect("agent projection");
    assert!(authority_active(Some(&agent)), "{agent}");
}

// ---------------------------------------------------------------------------
// agent-session-authority: сохранение и восстановление применённой сессии
// ---------------------------------------------------------------------------

struct RestoredServer {
    child: std::process::Child,
    base: PathBuf,
    socket: PathBuf,
}

impl Drop for RestoredServer {
    fn drop(&mut self) {
        let pid = self.child.id();
        let _ = self.child.kill();
        let _ = self.child.wait();
        unregister_spawned_herdr_pid(Some(pid));
        cleanup_test_base(&self.base);
    }
}

impl RestoredServer {
    fn request(&self, method: &str, params: serde_json::Value) -> serde_json::Value {
        let mut stream = UnixStream::connect(&self.socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let line =
            serde_json::json!({"id": "restore", "method": method, "params": params}).to_string();
        stream.write_all(line.as_bytes()).unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        serde_json::from_slice(&read_line(&mut stream)).unwrap()
    }

    fn panes(&self) -> Vec<serde_json::Value> {
        self.request("pane.list", serde_json::json!({}))["result"]["panes"]
            .as_array()
            .unwrap()
            .clone()
    }

    fn agents(&self) -> Vec<serde_json::Value> {
        self.request("agent.list", serde_json::json!({}))["result"]["agents"]
            .as_array()
            .unwrap()
            .clone()
    }
}

fn write_argv_recording_agent(base: &Path, name: &str) {
    write_executable(
        &base.join("bin").join(name),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{base}/argv-{name}\"\n: > \"{base}/started-{name}\"\nwhile [ ! -f \"{base}/{name}-stop\" ]; do sleep 0.05; done\n",
            base = base.display(),
            name = name,
        ),
    );
}

fn session_snapshot(base: &Path, panes: &[serde_json::Value]) -> serde_json::Value {
    let workspaces: Vec<serde_json::Value> = panes
        .iter()
        .enumerate()
        .map(|(index, pane)| {
            serde_json::json!({
                "id": format!("w{}", index + 1),
                "custom_name": format!("restore-{}", index + 1),
                "identity_cwd": base.display().to_string(),
                "tabs": [{
                    "layout": {"Pane": 1},
                    "panes": {"1": pane},
                    "zoomed": false,
                    "focused": 1,
                    "root_pane": 1,
                }],
            })
        })
        .collect();
    serde_json::json!({
        "version": 3,
        "active": 0,
        "selected": 0,
        "workspaces": workspaces,
    })
}

fn start_restored_server(
    base: &Path,
    panes: &[serde_json::Value],
    resume_agents_on_restore: bool,
) -> RestoredServer {
    let config_home = base.join("config");
    let state_home = base.join("state");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");
    let bin_dir = base.join("bin");

    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&runtime_dir).unwrap();
    fs::create_dir_all(&state_home).unwrap();
    register_runtime_dir(&runtime_dir);

    let config_toml = format!(
        "onboarding = false\n[session]\nresume_agents_on_restore = {resume_agents_on_restore}\nstartup_per_agent_delay_ms = 0\n"
    );
    for app_dir in ["herdr", "herdr-dev"] {
        let data_dir = config_home.join(app_dir);
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join("config.toml"), &config_toml).unwrap();
        fs::write(
            data_dir.join("session.json"),
            session_snapshot(base, panes).to_string(),
        )
        .unwrap();
    }

    let inherited = std::env::var("PATH").unwrap_or_default();
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_herdr"))
        .arg("server")
        .env("XDG_CONFIG_HOME", &config_home)
        .env("XDG_STATE_HOME", &state_home)
        .env("XDG_RUNTIME_DIR", &runtime_dir)
        .env("HERDR_SOCKET_PATH", &socket_path)
        .env("SHELL", "/bin/sh")
        .env("PATH", format!("{}:{}", bin_dir.display(), inherited))
        .env_remove("HERDR_CLIENT_SOCKET_PATH")
        .env_remove("HERDR_STARTUP_CWD")
        .env_remove("HERDR_SESSION")
        .env_remove("HERDR_ENV")
        .env_remove("HERDR_CONFIG_PATH")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    register_spawned_herdr_pid(Some(child.id()));
    support::wait_for_socket(&socket_path, Duration::from_secs(20));

    RestoredServer {
        child,
        base: base.to_path_buf(),
        socket: socket_path,
    }
}

fn restored_pane(base: &Path, pane: serde_json::Value) -> serde_json::Value {
    let mut value = serde_json::json!({"cwd": base.display().to_string()});
    for (key, field) in pane.as_object().unwrap() {
        value[key] = field.clone();
    }
    value
}

fn read_argv(base: &Path, name: &str) -> Vec<String> {
    wait_for_file(&base.join(format!("argv-{name}")), Duration::from_secs(20));
    fs::read_to_string(base.join(format!("argv-{name}")))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn restore_launches_builtin_resume_commands_and_keeps_agent_session() {
    let base = unique_base();
    let pi_path = base.join("pi-session.jsonl").display().to_string();
    let omp_path = base.join("omp-session.jsonl").display().to_string();

    for name in ["pi", "omp", "opencode", "claude"] {
        write_argv_recording_agent(&base, name);
    }

    let panes = vec![
        restored_pane(
            &base,
            serde_json::json!({"agent_session": {
                "source": "herdr:pi", "agent": "pi", "kind": "path", "value": pi_path
            }}),
        ),
        restored_pane(
            &base,
            serde_json::json!({"agent_session": {
                "source": "herdr:omp", "agent": "omp", "kind": "path", "value": omp_path
            }}),
        ),
        restored_pane(
            &base,
            serde_json::json!({"agent_session": {
                "source": "herdr:opencode", "agent": "opencode", "kind": "id", "value": "ses-restore"
            }}),
        ),
        restored_pane(
            &base,
            serde_json::json!({"agent_session": {
                "source": "herdr:claude", "agent": "claude", "kind": "id", "value": "claude-restore"
            }}),
        ),
    ];
    let server = start_restored_server(&base, &panes, true);

    assert_eq!(read_argv(&base, "pi"), vec!["--session", pi_path.as_str()]);
    assert_eq!(
        read_argv(&base, "omp"),
        vec![format!("--resume={omp_path}").as_str()]
    );
    assert_eq!(
        read_argv(&base, "opencode"),
        vec!["--session", "ses-restore"]
    );
    assert_eq!(
        read_argv(&base, "claude"),
        vec!["--resume", "claude-restore"]
    );

    let agents = server.agents();
    let sessions: Vec<(String, String, String, String)> =
        agents.iter().filter_map(session_value).collect();
    assert_eq!(sessions.len(), 4, "{agents:?}");
    assert!(sessions.contains(&(
        "herdr:pi".to_string(),
        "pi".to_string(),
        "path".to_string(),
        pi_path.clone()
    )));
    assert!(sessions.contains(&(
        "herdr:omp".to_string(),
        "omp".to_string(),
        "path".to_string(),
        omp_path.clone()
    )));
    assert!(sessions.contains(&(
        "herdr:opencode".to_string(),
        "opencode".to_string(),
        "id".to_string(),
        "ses-restore".to_string()
    )));
    assert!(sessions.contains(&(
        "herdr:claude".to_string(),
        "claude".to_string(),
        "id".to_string(),
        "claude-restore".to_string()
    )));
}

#[test]
fn restore_prefers_recorded_resume_argv() {
    let base = unique_base();
    write_argv_recording_agent(&base, "pi");

    let panes = vec![restored_pane(
        &base,
        serde_json::json!({
            "agent_session": {
                "source": "herdr:pi", "agent": "pi", "kind": "path",
                "value": base.join("pi-session.jsonl").display().to_string()
            },
            "agent_resume": {
                "source": "herdr:pi", "agent": "pi",
                "argv": ["pi", "--session", "recorded-session", "--flag"]
            }
        }),
    )];
    let server = start_restored_server(&base, &panes, true);

    assert_eq!(
        read_argv(&base, "pi"),
        vec!["--session", "recorded-session", "--flag"]
    );
    let agents = server.agents();
    assert_eq!(agents.len(), 1, "{agents:?}");
    assert_session(
        &agents[0],
        "herdr:pi",
        "pi",
        "path",
        &base.join("pi-session.jsonl").display().to_string(),
    );
}

#[test]
fn restore_does_not_launch_agent_when_disabled_or_without_session() {
    let base = unique_base();
    write_argv_recording_agent(&base, "pi");

    let session_pane = restored_pane(
        &base,
        serde_json::json!({"agent_session": {
            "source": "herdr:pi", "agent": "pi", "kind": "path",
            "value": base.join("pi-session.jsonl").display().to_string()
        }}),
    );
    let empty_pane = restored_pane(&base, serde_json::json!({}));

    let disabled = start_restored_server(&base, &[session_pane], false);
    let panes = disabled.panes();
    assert_eq!(panes.len(), 1, "{panes:?}");
    assert!(panes[0]["agent"].is_null(), "{panes:?}");
    assert!(
        !base.join("argv-pi").exists(),
        "resume launched while disabled"
    );
    assert!(!base.join("started-pi").exists());
    drop(disabled);

    let without_session = start_restored_server(&base, &[empty_pane], true);
    let panes = without_session.panes();
    assert_eq!(panes.len(), 1, "{panes:?}");
    assert!(panes[0]["agent"].is_null(), "{panes:?}");
    assert!(
        !base.join("argv-pi").exists(),
        "resume launched without a session"
    );
}

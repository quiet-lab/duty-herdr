#![cfg(unix)]

// Общий harness и support подключаются целиком, а используют их здесь лишь
// несколько хелперов: неиспользуемые элементы дают `dead_code` только в этих
// двух целях (`--test cli` собирает harness полностью и остаётся чистым).
#[allow(dead_code)]
#[path = "cli/harness.rs"]
mod harness;
#[allow(dead_code)]
mod support;

use harness::*;

const HOLD_GUARD_SCRIPT: &str = r#"
import json, os, socket, sys, time
socket_path, pane_id, marker = sys.argv[1:]
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
    client.connect(socket_path)
    request = {"id": "hold", "method": "pane.input_guard.acquire", "params": {
        "pane_id": pane_id, "scope_key": "scope", "question_id": "held",
        "guard_id": "held-guard", "owner_pid": os.getpid(), "question_token": "held-token"
    }}
    client.sendall((json.dumps(request) + "\n").encode())
    response = b""
    while not response.endswith(b"\n"):
        response += client.recv(65536)
    assert json.loads(response)["result"]["state"] == "active"
with open(marker, "w") as output:
    output.write(str(os.getpid()))
time.sleep(30)
"#;

#[test]
fn cli_queue_delivery_id_and_force_bypass_raw_guard() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");
    let script = base.join("hold_guard.py");
    let marker = base.join("guard-held");
    let herdr = spawn_herdr(&config_home, &runtime_dir, &socket_path);
    wait_for_socket(&socket_path, Duration::from_secs(5));
    let created = run_cli_json(
        &socket_path,
        &["workspace", "create", "--cwd", base.to_str().unwrap()],
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_owned();
    fs::write(&script, HOLD_GUARD_SCRIPT).unwrap();
    assert!(run_cli(
        &socket_path,
        &[
            "pane",
            "run",
            &pane_id,
            "python3",
            script.to_str().unwrap(),
            socket_path.to_str().unwrap(),
            &pane_id,
            marker.to_str().unwrap(),
        ],
    )
    .status
    .success());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !marker.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(marker.exists());
    let queued = run_cli_json(
        &socket_path,
        &[
            "agent",
            "prompt",
            &pane_id,
            "queued from cli",
            "--queue",
            "--delivery-id",
            "cli-delivery",
            "--metadata",
            "source=cli",
        ],
    );
    assert_eq!(queued["result"]["queue_status"], "queued");
    let repeated = run_cli_json(
        &socket_path,
        &[
            "agent",
            "prompt",
            &pane_id,
            "queued from cli",
            "--queue",
            "--delivery-id",
            "cli-delivery",
        ],
    );
    assert_eq!(
        repeated["result"]["queue_seq"],
        queued["result"]["queue_seq"]
    );
    let blocked = run_cli(
        &socket_path,
        &["pane", "send-text", &pane_id, "raw must not pass"],
    );
    assert!(!blocked.status.success());
    let blocked: serde_json::Value = serde_json::from_slice(&blocked.stderr).unwrap();
    assert_eq!(blocked["error"]["code"], "input_guard_active");
    assert!(run_cli(
        &socket_path,
        &["pane", "send-text", "--force", &pane_id, "forced"],
    )
    .status
    .success());
    assert!(run_cli(
        &socket_path,
        &["pane", "send-keys", "--force", &pane_id, "enter"],
    )
    .status
    .success());
    assert!(run_cli(
        &socket_path,
        &["pane", "run", "--force", &pane_id, "forced run"],
    )
    .status
    .success());
    cleanup_spawned_herdr(herdr, base);
}

const OUTBOX_SCRIPT: &str = r#"
import hashlib, json, os, socket, sys, time, threading
socket_path, pane_id, output_path = sys.argv[1:]
next_id = 0
id_lock = threading.Lock()

def call(method, params):
    global next_id
    with id_lock:
        next_id += 1
        request_id = "outbox-test-" + str(next_id)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.connect(socket_path)
        client.sendall((json.dumps({"id": request_id, "method": method, "params": params}) + "\n").encode())
        data = b""
        while not data.endswith(b"\n"):
            chunk = client.recv(65536)
            if not chunk:
                break
            data += chunk
    response = json.loads(data)
    assert response["id"] == request_id
    return response

probe = call("agent.prompt_status", {})
assert probe["result"] == {
    "type": "prompt_status", "supported": True, "state_version": 0,
    "structured_consumer": False, "counts": {"queued": 0, "inflight": 0, "in_memory": 0}
}
acquired = call("pane.input_guard.acquire", {
    "pane_id": pane_id, "scope_key": "scope", "question_id": "q",
    "guard_id": "guard", "owner_pid": os.getpid(), "question_token": "token"
})
assert acquired["result"]["state"] == "active"
queued = call("agent.prompt", {
    "target": pane_id, "text": "first", "queue": True,
    "delivery_id": "one", "metadata": {"source": "integration"}
})
assert queued["result"]["type"] == "agent_prompted"
assert queued["result"]["queue_status"] == "queued"
assert queued["result"]["queue_seq"] == 1
repeat = call("agent.prompt", {
    "target": pane_id, "text": "first", "queue": True, "delivery_id": "one"
})
assert repeat["result"]["queue_seq"] == queued["result"]["queue_seq"]
valid_hash = call("agent.prompt", {
    "target": pane_id, "text": "first", "queue": True, "delivery_id": "one",
    "body_hash": hashlib.sha256(b"first").hexdigest()
})
assert valid_hash["result"]["queue_seq"] == queued["result"]["queue_seq"]
wrong_hash = call("agent.prompt", {
    "target": pane_id, "text": "first", "queue": True, "delivery_id": "one",
    "body_hash": "00"
})
assert wrong_hash["error"]["code"] == "invalid_request"
conflict = call("agent.prompt", {
    "target": pane_id, "text": "changed", "queue": True, "delivery_id": "one"
})
assert conflict["error"]["code"] == "delivery_conflict"
registered = call("agent.prompt_consumer_register", {
    "pane_id": pane_id, "consumer_id": "consumer", "pid": os.getpid(),
    "session_id": "session", "session_file": "session.jsonl"
})
assert registered["result"]["ok"] is True
held = call("agent.prompt_next", {
    "pane_id": pane_id, "consumer_id": "consumer", "session_id": "session"
})
assert held["result"]["item"] is None
assert held["result"]["reason"] == "input_guard_active"
released = call("pane.input_guard.release", {
    "pane_id": pane_id, "question_id": "q", "guard_id": "guard",
    "owner_pid": os.getpid(), "question_token": "token"
})
assert released["result"]["state"] == "released"
first = call("agent.prompt_next", {
    "pane_id": pane_id, "consumer_id": "consumer", "session_id": "session"
})["result"]["item"]
assert first["delivery_id"] == "one"
assert first["text"] == "first"
assert first["known_session_files"] == ["session.jsonl"]
in_memory = call("agent.prompt_ack", {
    "pane_id": pane_id, "delivery_id": "one", "body_hash": first["body_hash"],
    "persisted": False, "session_id": "session", "session_file": "session.jsonl",
    "entry_id": "entry-one", "consumer_id": "consumer",
    "lease_generation": first["lease_generation"]
})
assert in_memory["result"]["status"] == "in_memory"
second_queued = call("agent.prompt", {
    "target": pane_id, "text": "second", "queue": True, "delivery_id": "two"
})
assert second_queued["result"]["queue_status"] == "queued"
second = call("agent.prompt_next", {
    "pane_id": pane_id, "consumer_id": "consumer", "session_id": "session"
})["result"]["item"]
assert second["delivery_id"] == "two"
persisted = call("agent.prompt_ack", {
    "pane_id": pane_id, "delivery_id": "one", "body_hash": first["body_hash"],
    "persisted": True, "session_id": "session", "session_file": "session.jsonl",
    "entry_id": "entry-one", "lease_generation": first["lease_generation"]
})
assert persisted["result"]["status"] == "persisted"
already = call("agent.prompt_ack", {
    "pane_id": pane_id, "delivery_id": "one", "body_hash": first["body_hash"],
    "persisted": False, "session_id": "session", "entry_id": "entry-one"
})
assert already["result"]["status"] == "persisted"
assert already["result"]["already_acknowledged"] is True
terminal_repeat = call("agent.prompt", {
    "target": pane_id, "text": "first", "queue": True, "delivery_id": "one"
})
assert terminal_repeat["result"]["queue_status"] == "persisted"
initial_nack = call("agent.prompt_nack", {
    "pane_id": pane_id, "delivery_id": "two", "consumer_id": "consumer",
    "reason": "busy", "release_reservation": True
})
version = initial_nack["result"]["state_version"]
for _ in range(3):
    current = call("agent.prompt_next", {
        "pane_id": pane_id, "consumer_id": "consumer", "session_id": "session"
    })["result"]
    assert current["item"]["delivery_id"] == "two"
    nacked = call("agent.prompt_nack", {
        "pane_id": pane_id, "delivery_id": "two", "consumer_id": "consumer",
        "reason": "send_unobserved", "release_reservation": True
    })
    version = nacked["result"]["state_version"]
empty = call("agent.prompt_next", {
    "pane_id": pane_id, "consumer_id": "consumer", "session_id": "session"
})["result"]
assert empty["item"] is None and empty["reason"] == "empty"
started = time.monotonic()
waited = call("agent.prompt_wait", {
    "pane_id": pane_id, "after_version": version, "timeout_ms": 80
})["result"]
elapsed = time.monotonic() - started
assert elapsed >= 0.060, elapsed
assert waited["changed"] is False and waited["state_version"] == version
background = {}
def wait_in_background():
    background["response"] = call("agent.prompt_wait", {
        "pane_id": pane_id, "after_version": version, "timeout_ms": 300
    })
waiter = threading.Thread(target=wait_in_background)
waiter.start()
time.sleep(0.02)
status_started = time.monotonic()
concurrent_status = call("pane.input_guard.status", {"pane_id": pane_id})
status_elapsed = time.monotonic() - status_started
assert status_elapsed < 0.2, status_elapsed
waiter.join(2)
assert not waiter.is_alive()
assert background["response"]["result"]["changed"] is False
status = call("agent.prompt_status", {"pane_id": pane_id})["result"]
assert status["structured_consumer"] is True
assert status["counts"] == {"queued": 1, "inflight": 0, "in_memory": 0}
guard_status = call("pane.input_guard.status", {"pane_id": pane_id})["result"]
assert guard_status["outbox_queued_count"] == 1
assert guard_status["structured_consumer"] is True
with open(output_path, "w") as output:
    json.dump({"ok": True, "queue_seq": queued["result"]["queue_seq"], "elapsed": elapsed}, output)
"#;

const REHYDRATE_SCRIPT: &str = r#"
import json, os, socket, sys
socket_path, pane_id, output_path = sys.argv[1:]
next_id = 0

def call(method, params):
    global next_id
    next_id += 1
    request_id = "rehydrate-" + str(next_id)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.connect(socket_path)
        request = {"id": request_id, "method": method, "params": params}
        client.sendall((json.dumps(request) + "\n").encode())
        data = b""
        while not data.endswith(b"\n"):
            data += client.recv(65536)
    response = json.loads(data)
    assert "error" not in response, response
    return response["result"]

call("agent.prompt_consumer_register", {
    "pane_id": pane_id, "consumer_id": "restart-consumer", "pid": os.getpid(),
    "session_id": "restart-session", "session_file": "restart.jsonl"
})
for delivery_id, text in [("memory", "memory body"), ("flight", "flight body")]:
    call("agent.prompt", {
        "target": pane_id, "text": text, "queue": True, "delivery_id": delivery_id
    })
first = call("agent.prompt_next", {
    "pane_id": pane_id, "consumer_id": "restart-consumer", "session_id": "restart-session"
})["item"]
assert first["delivery_id"] == "memory"
call("agent.prompt_ack", {
    "pane_id": pane_id, "delivery_id": "memory", "body_hash": first["body_hash"],
    "persisted": False, "session_id": "restart-session", "session_file": "restart.jsonl",
    "entry_id": "memory-entry", "consumer_id": "restart-consumer",
    "lease_generation": first["lease_generation"]
})
second = call("agent.prompt_next", {
    "pane_id": pane_id, "consumer_id": "restart-consumer", "session_id": "restart-session"
})["item"]
assert second["delivery_id"] == "flight"
with open(output_path, "w") as output:
    json.dump({"memory": first, "flight": second}, output)
"#;

#[test]
fn server_restart_rehydrates_in_memory_and_inflight_items() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");
    let script = base.join("rehydrate_client.py");
    let output = base.join("rehydrate-result.json");
    let mut herdr = spawn_herdr(&config_home, &runtime_dir, &socket_path);
    wait_for_socket(&socket_path, Duration::from_secs(5));
    let created = run_cli_json(
        &socket_path,
        &["workspace", "create", "--cwd", base.to_str().unwrap()],
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_owned();
    fs::write(&script, REHYDRATE_SCRIPT).unwrap();
    let run = run_cli(
        &socket_path,
        &[
            "pane",
            "run",
            &pane_id,
            "python3",
            script.to_str().unwrap(),
            socket_path.to_str().unwrap(),
            &pane_id,
            output.to_str().unwrap(),
        ],
    );
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !output.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(output.exists(), "rehydrate setup did not finish");

    let stopped = run_cli(&socket_path, &["server", "stop"]);
    assert!(stopped.status.success());
    let pid = herdr.child.process_id();
    let exit_status = herdr.child.wait().unwrap();
    unregister_spawned_herdr_pid(pid);
    assert!(exit_status.success());
    drop(herdr);

    let restarted = spawn_herdr(&config_home, &runtime_dir, &socket_path);
    wait_for_socket(&socket_path, Duration::from_secs(5));
    let directory = config_home
        .join(app_dir_name())
        .join("input-guard-state-v1")
        .join("outbox")
        .join(&pane_id);
    let mut items = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            assert_eq!(
                path.extension().and_then(|value| value.to_str()),
                Some("json")
            );
            serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap()
        })
        .collect::<Vec<_>>();
    items.sort_by_key(|item| item["queue_seq"].as_u64().unwrap());
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["delivery_id"], "memory");
    assert_eq!(items[0]["text"], "memory body");
    assert_eq!(items[1]["delivery_id"], "flight");
    for item in items {
        assert_eq!(item["status"], "queued");
        assert_eq!(item["reservation_expires_at"], 0);
        assert_eq!(item["consumer_id"], serde_json::Value::Null);
        assert!(item["previous_session_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path == "restart.jsonl"));
    }
    cleanup_spawned_herdr(restarted, base);
}

#[test]
fn prompt_outbox_rpc_durability_flow_and_versioned_wait() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");
    let script = base.join("outbox_client.py");
    let output = base.join("outbox-result.json");
    let herdr = spawn_herdr(&config_home, &runtime_dir, &socket_path);
    wait_for_socket(&socket_path, Duration::from_secs(5));
    let created = run_cli_json(
        &socket_path,
        &["workspace", "create", "--cwd", base.to_str().unwrap()],
    );
    let pane_id = created["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_owned();
    fs::write(&script, OUTBOX_SCRIPT).unwrap();
    let run = run_cli(
        &socket_path,
        &[
            "pane",
            "run",
            &pane_id,
            "python3",
            script.to_str().unwrap(),
            socket_path.to_str().unwrap(),
            &pane_id,
            output.to_str().unwrap(),
        ],
    );
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !output.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    if !output.exists() {
        let read = run_cli_json(&socket_path, &["pane", "read", &pane_id]);
        panic!("outbox script did not finish: {read}");
    }
    let result: serde_json::Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["queue_seq"], 1);
    cleanup_spawned_herdr(herdr, base);
}

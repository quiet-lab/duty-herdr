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
use serde_json::json;

const PANE_GUARD_SCRIPT: &str = r#"
import json, os, socket, sys
socket_path, pane_id, output_path = sys.argv[1:]
next_id = 0

def call(method, params):
    global next_id
    next_id += 1
    request_id = "guard-test-" + str(next_id)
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

owner = os.getpid()
def acquire(token):
    return call("pane.input_guard.acquire", {
        "pane_id": pane_id, "scope_key": "scope", "question_id": "q",
        "guard_id": "guard", "owner_pid": owner, "question_token": token,
    })

def release(token):
    params = {"pane_id": pane_id, "question_id": "q", "guard_id": "guard", "owner_pid": owner}
    if token is not None:
        params["question_token"] = token
    return call("pane.input_guard.release", params)

first = acquire("t1")
assert first["result"]["state"] == "active"
assert first["result"]["barrier_confirmed"] is True
blocked = call("pane.send_text", {"pane_id": pane_id, "text": "must-not-write"})
assert blocked["error"]["code"] == "input_guard_active"
assert set(blocked["error"]) == {"code", "message"}
second = acquire("t2")
assert second["result"]["epoch"] == first["result"]["epoch"]
stale = release("t1")
assert stale["error"]["code"] == "input_guard_stale"
released = release("t2")
assert released["result"]["state"] == "released"
late = acquire("t3")
assert late["result"]["already_released"] is True
assert late["result"]["barrier_confirmed"] is False
forced = call("pane.input_guard.release", {
    "pane_id": pane_id, "question_id": "q", "owner_pid": owner, "force": True,
})
assert forced["error"]["code"] == "invalid_request"
null_release = call("pane.input_guard.release", {
    "pane_id": pane_id, "question_id": None, "owner_pid": owner,
})
assert null_release["error"]["code"] == "invalid_request"
status = call("pane.input_guard.status", {"pane_id": pane_id})
assert status["result"]["supported"] is True
assert status["result"]["guard"] is None
assert status["result"]["outbox_queued_count"] == 0
assert status["result"]["structured_consumer"] is False
with open(output_path, "w") as output:
    json.dump({"ok": True, "first": first, "second": second, "status": status}, output)
"#;

#[test]
fn pane_process_guard_rpc_fencing_gate_and_wire_validation() {
    let base = unique_test_dir();
    let config_home = base.join("config");
    let runtime_dir = base.join("runtime");
    let socket_path = runtime_dir.join("herdr.sock");
    let script = base.join("guard_client.py");
    let output = base.join("guard-result.json");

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
    fs::write(&script, PANE_GUARD_SCRIPT).unwrap();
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
    let deadline = Instant::now() + Duration::from_secs(10);
    while !output.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    let result: serde_json::Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
    assert_eq!(result["ok"], json!(true));
    assert_eq!(
        result["first"]["result"]["epoch"],
        result["second"]["result"]["epoch"]
    );

    let status = run_cli_json(&socket_path, &["pane", "input-guard", "status", &pane_id]);
    assert_eq!(status["result"]["type"], "input_guard_status");
    cleanup_spawned_herdr(herdr, base);
}

const HOLD_GUARD_SCRIPT: &str = r#"
import json, os, socket, sys, time
socket_path, pane_id, marker = sys.argv[1:]
next_id = 0

def call(method, params):
    global next_id
    next_id += 1
    request_id = "hold-" + str(next_id)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.connect(socket_path)
        request = {"id": request_id, "method": method, "params": params}
        client.sendall((json.dumps(request) + "\n").encode())
        response = b""
        while not response.endswith(b"\n"):
            response += client.recv(65536)
    return json.loads(response)

acquired = call("pane.input_guard.acquire", {
    "pane_id": pane_id, "scope_key": "scope", "question_id": "held",
    "guard_id": "held-guard", "owner_pid": os.getpid(), "question_token": "held-token"
})
assert acquired["result"]["state"] == "active"
inside_clear = call("pane.input_guard.clear", {
    "pane_id": pane_id, "audit_reason": "attempt from guarded pane"
})
assert inside_clear["error"]["code"] == "input_guard_forbidden"
inside_operator_release = call("pane.input_guard.release", {
    "pane_id": pane_id, "question_id": "held", "guard_id": "held-guard",
    "owner_pid": 0, "reconcile_stale": True
})
assert inside_operator_release["error"]["code"] == "input_guard_forbidden"
status = call("pane.input_guard.status", {"pane_id": pane_id})
assert status["result"]["guard"]["state"] == "active"
assert status["result"]["guard"]["active_questions"] == ["held"]
with open(marker, "w") as output:
    output.write(str(os.getpid()))
time.sleep(30)
"#;

#[test]
fn operator_status_release_and_clear_preserve_live_owner_safety() {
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
    let status = run_cli_json(&socket_path, &["pane", "input-guard", "status", &pane_id]);
    assert_eq!(status["result"]["guard"]["active_question_count"], 1);
    let blocked = run_cli(&socket_path, &["pane", "send-text", &pane_id, "blocked"]);
    assert!(!blocked.status.success());
    let blocked: serde_json::Value = serde_json::from_slice(&blocked.stderr).unwrap();
    assert_eq!(blocked["error"]["code"], "input_guard_active");
    let release = run_cli(
        &socket_path,
        &[
            "pane",
            "input-guard",
            "release",
            &pane_id,
            "--question-id",
            "held",
        ],
    );
    let release: serde_json::Value = serde_json::from_slice(&release.stderr).unwrap();
    assert_eq!(release["error"]["code"], "input_guard_owner_alive");
    let cleared = run_cli_json(
        &socket_path,
        &[
            "pane",
            "input-guard",
            "clear",
            &pane_id,
            "--reason",
            "integration test",
        ],
    );
    assert_eq!(cleared["result"]["state"], "released");
    assert!(run_cli(
        &socket_path,
        &["pane", "send-text", &pane_id, "after-clear"]
    )
    .status
    .success());
    cleanup_spawned_herdr(herdr, base);
}

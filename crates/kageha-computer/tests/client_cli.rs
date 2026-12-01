//! Real protocol-2 executable smoke: read-only, no input or permission prompt.
#![cfg(unix)]
use kageha_computer::client::ComputerClient;
use serde_json::json;
use std::{fs, os::unix::fs::DirBuilderExt, path::Path};

static LIVE_NATIVE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn real_helper_handshake_permissions_and_reconnect_receipt_lookup() {
    let _native = LIVE_NATIVE.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!(
        "kg-cli-client-{}",
        kageha_computer::instance_nonce()
    ));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let journal = root.join("journal.sqlite");
    let binary = Path::new(env!("CARGO_BIN_EXE_kageha-computer"));
    let mut first = ComputerClient::launch(binary, &journal, "integration", "agent").unwrap();
    let epoch = first.service_epoch().to_owned();
    assert_eq!(first.info()["protocol"], 2);
    assert_eq!(first.info()["input_authorized"], false);
    let permissions = first
        .call("permissions", json!({}), "check-permissions")
        .unwrap();
    assert_eq!(permissions["status"], "ok");
    assert!(permissions["result"]["accessibility"].is_boolean());
    assert!(permissions["result"]["screen_recording"].is_boolean());
    let missing = first
        .call(
            "receipt",
            json!({"request_id":"never-dispatched"}),
            "lookup-1",
        )
        .unwrap();
    assert_eq!(missing["error"]["code"], "receipt_not_found");
    first.close();
    let mut second = ComputerClient::launch(binary, &journal, "integration", "agent").unwrap();
    assert_ne!(second.service_epoch(), epoch);
    let missing = second
        .call(
            "receipt",
            json!({"request_id":"never-dispatched"}),
            "lookup-2",
        )
        .unwrap();
    assert_eq!(missing["error"]["code"], "receipt_not_found");
    // No input operation was admitted, so inspection cannot create a receipt.
    second.close();
}

#[test]
fn real_mcp_helper_lifecycle_has_protocol_only_stdout() {
    use std::{
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
    };
    let _native = LIVE_NATIVE.lock().unwrap_or_else(|e| e.into_inner());
    let root =
        std::env::temp_dir().join(format!("kg-real-mcp-{}", kageha_computer::instance_nonce()));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    struct Cleanup {
        child: std::process::Child,
        root: std::path::PathBuf,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = fs::remove_dir_all(&self.root);
        }
    }
    let child = Command::new(env!("CARGO_BIN_EXE_kageha-computer"))
        .args(["control", "--journal"])
        .arg(root.join("journal.sqlite"))
        .args([
            "--mcp",
            "--workspace",
            "mcp-workspace",
            "--client",
            "mcp-agent",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut cleanup = Cleanup { child, root };
    let mut input = cleanup.child.stdin.take().unwrap();
    let mut output = BufReader::new(cleanup.child.stdout.take().unwrap());
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"rust-integration","version":"1"}}})).unwrap();
    input.flush().unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let initialized: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(initialized["result"]["protocolVersion"], "2024-11-05");
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"computer_info","arguments":{}}})).unwrap();
    input.flush().unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    let info: serde_json::Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(info["protocol"], 2);
    assert_eq!(info["input_authorized"], false);
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"computer_call","arguments":{"request_id":"permissions","service_epoch":info["service_epoch"],"operation":"permissions","args":{}}}})).unwrap();
    input.flush().unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["id"], 3);
    assert!(reply["result"]["content"][0]["text"].is_string());

    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":4,"method":"tools/list","params":{}})).unwrap();
    input.flush().unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let listed_reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    let tools = listed_reply["result"]["tools"].as_array().unwrap();
    for expected in ["computer_activity", "computer_inspect", "computer_launch_app"] {
        assert!(tools.iter().any(|t| t["name"] == expected), "missing MCP tool {expected}");
    }

    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"computer_activity","arguments":{"service_epoch":info["service_epoch"]}}})).unwrap();
    input.flush().unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let act_reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(act_reply["id"], 5);
    let act_body: serde_json::Value =
        serde_json::from_str(act_reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(act_body["status"], "ok", "{act_body}");

    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"computer_launch_app","arguments":{"request_id":"mcp-deny-1","service_epoch":info["service_epoch"],"bundle_id":"com.apple.Passwords"}}})).unwrap();
    input.flush().unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let deny_reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(deny_reply["id"], 6);
    assert_eq!(deny_reply["result"]["isError"], true);
    let deny_body: serde_json::Value =
        serde_json::from_str(deny_reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(deny_body["error"]["code"], "app_denied");
    assert_eq!(deny_body["execution_phase"], "not_dispatched");
    drop(input);
    assert!(cleanup.child.wait().unwrap().success());
}

#[test]
fn real_sdk_read_only_and_policy_refusals() {
    use kageha_computer::sdk::{AcquireOptions, LaunchAppOptions, SdkError};

    let _native = LIVE_NATIVE.lock().unwrap_or_else(|e| e.into_inner());
    let root =
        std::env::temp_dir().join(format!("kg-sdk-e2e-{}", kageha_computer::instance_nonce()));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let mut client =
        ComputerClient::launch(Path::new(env!("CARGO_BIN_EXE_kageha-computer")), &root.join("journal.sqlite"), "sdk-test", "sdk-client").unwrap();
    let mut sdk = client.sdk();
    assert_eq!(sdk.info()["protocol"], 2);
    sdk.activity().unwrap();
    sdk.permissions().unwrap();

    #[cfg(all(target_os = "macos", feature = "native-macos"))]
    {
        let apps = sdk.list_apps().unwrap();
        assert!(!apps.is_empty(), "expected installed macOS apps");
    }

    let missing = sdk.receipt("never-dispatched").unwrap_err();
    assert_eq!(missing.code(), Some("receipt_not_found"));
    assert!(!missing.is_outcome_unknown());

    let denied = sdk
        .launch_app("sdk-deny-passwords", LaunchAppOptions::by_bundle_id("com.apple.Passwords"))
        .unwrap_err();
    assert_eq!(denied.code(), Some("app_denied"), "unexpected err: {denied}");

    let unauth = sdk
        .launch_app("sdk-unauth-te", LaunchAppOptions::by_bundle_id("com.apple.TextEdit"))
        .unwrap_err();
    assert_eq!(unauth.code(), Some("authorization_required"), "unexpected err: {unauth}");

    match sdk.acquire(AcquireOptions::new(5_000).allow_bundles(vec!["com.apple.TextEdit".into()])) {
        Ok(lease) => sdk.release(&lease.lease_id).unwrap(),
        Err(SdkError::Protocol(err)) => {
            assert!(
                matches!(
                    err.code.as_str(),
                    "human_intervention"
                        | "screen_locked"
                        | "authorization_required"
                        | "invalid_request"
                        | "observation_failed"
                ),
                "unexpected acquire protocol error: {err:?}"
            );
        }
        Err(other) => panic!("unexpected acquire error: {other}"),
    }
    client.close();
}

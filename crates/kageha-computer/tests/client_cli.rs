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

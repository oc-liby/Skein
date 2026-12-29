//! End-to-end contract tests for saved coordination server profiles
//! (`network.server.list/create/update/delete`).

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use skein_ipc::{AppPaths, IpcClient};
use skein_types::{ErrorCode, Request};
use support::{assert_secret_absent_in_tree, start_daemon};
use tempfile::TempDir;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

async fn call(
    client: &IpcClient,
    method: &str,
    params: Value,
    dry_run: bool,
) -> skein_types::Response {
    let mut request = Request::new(method, params);
    request.dry_run = dry_run;
    client
        .call_raw(request, REQUEST_TIMEOUT)
        .await
        .unwrap_or_else(|error| panic!("{method} failed at IPC layer: {error}"))
}

async fn call_ok(client: &IpcClient, method: &str, params: Value) -> Value {
    let response = call(client, method, params, false).await;
    assert!(
        response.ok,
        "{method} failed: {}",
        response
            .error
            .map(|error| error.message)
            .unwrap_or_else(|| "unknown error".to_owned())
    );
    response.result.unwrap_or(Value::Null)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_network_server_crud_is_audited_without_credential_paths_or_contents() {
    let data = TempDir::new().unwrap();
    let keys = TempDir::new().unwrap();
    let _daemon = start_daemon(&data, None).await;
    let paths = AppPaths::resolve(Some(data.path()), None).unwrap();
    let client = IpcClient::connect(&paths, "network-servers-test")
        .await
        .unwrap();

    let secret_marker = b"TOP-SECRET-ADMIN-KEY-CONTENT";
    let ca_file = keys.path().join("ca.crt");
    let admin_cert = keys.path().join("admin.crt");
    let admin_key = keys.path().join("admin.key");
    let admin_ca = keys.path().join("admin-ca.crt");
    std::fs::write(&ca_file, b"CA-CONTENT").unwrap();
    std::fs::write(&admin_cert, b"ADMIN-CERT-CONTENT").unwrap();
    std::fs::write(&admin_key, secret_marker).unwrap();
    std::fs::write(&admin_ca, b"ADMIN-CA-CONTENT").unwrap();

    let create_params = json!({
        "name": "office",
        "coordination_url": "quic://127.0.0.1:7443",
        "relay_url": "quic://127.0.0.1:7444",
        "failover_coordination_urls": ["quic://127.0.0.1:7446"],
        "failover_relay_urls": ["quic://127.0.0.1:7447"],
        "ca_file": ca_file.display().to_string(),
        "network_id": "net_00000000000000000000000000000001",
        "network_name": "Office",
        "admin_url": "https://127.0.0.1:7445",
        "admin_cert_file": admin_cert.display().to_string(),
        "admin_key_file": admin_key.display().to_string(),
        "admin_ca_file": admin_ca.display().to_string(),
    });
    let created = call_ok(&client, "network.server.create", create_params.clone()).await;
    let server_id = created["id"].as_str().unwrap().to_owned();
    assert!(server_id.starts_with("nsrv_"));
    assert_eq!(created["name"], "office");
    assert_eq!(
        created["network_id"],
        "net_00000000000000000000000000000001"
    );
    assert_eq!(created["admin_key_file"], admin_key.display().to_string());

    let listed = call_ok(&client, "network.server.list", json!({})).await;
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed["items"][0]["id"], server_id);

    let mut update_params = create_params.clone();
    update_params["id"] = json!(server_id);
    update_params["name"] = json!("office-renamed");
    update_params["network_id"] = Value::Null;
    update_params["network_name"] = Value::Null;
    let preview = call(
        &client,
        "network.server.update",
        update_params.clone(),
        true,
    )
    .await;
    assert!(preview.ok);
    assert_eq!(preview.result.as_ref().unwrap()["dry_run"], true);
    let still_unchanged = call_ok(&client, "network.server.list", json!({})).await;
    assert_eq!(still_unchanged["items"][0]["name"], "office");

    let updated = call_ok(&client, "network.server.update", update_params).await;
    assert_eq!(updated["name"], "office-renamed");
    assert!(updated.get("network_id").is_none());
    assert_eq!(updated["admin_cert_file"], admin_cert.display().to_string());

    let unknown_secret_field = call(
        &client,
        "network.server.create",
        json!({
            "name": "bad",
            "coordination_url": "quic://127.0.0.1:7443",
            "admin_key_pem": "must-not-be-accepted",
        }),
        false,
    )
    .await;
    assert!(!unknown_secret_field.ok);

    let rejected_batch = call(
        &client,
        "batch.execute",
        json!({
            "operations": [{
                "method": "network.server.list",
                "params": {}
            }],
            "stop_on_error": false
        }),
        false,
    )
    .await;
    assert!(!rejected_batch.ok);
    assert_eq!(
        rejected_batch.error.unwrap().code,
        ErrorCode::ValidationFailed
    );

    let audit = call_ok(&client, "audit.list", json!({ "limit": 100 })).await;
    let audit_text = serde_json::to_string(&audit).unwrap();
    let keys_path = keys.path().display().to_string();
    assert!(!audit_text.contains(&keys_path));
    assert!(!audit_text.contains(&admin_key.display().to_string()));
    assert!(!audit_text.contains("TOP-SECRET-ADMIN-KEY-CONTENT"));
    assert!(audit_text.contains("network.server.create"));
    assert!(audit_text.contains("network.server.update"));

    assert_secret_absent_in_tree(data.path(), secret_marker);

    let delete_params = json!({ "id": server_id });
    let delete_preview = call(
        &client,
        "network.server.delete",
        delete_params.clone(),
        true,
    )
    .await;
    assert!(delete_preview.ok);
    assert_eq!(delete_preview.result.as_ref().unwrap()["dry_run"], true);
    let deleted = call_ok(&client, "network.server.delete", delete_params).await;
    assert_eq!(deleted["deleted"], true);
    let empty = call_ok(&client, "network.server.list", json!({})).await;
    assert!(empty["items"].as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_deploy_dry_run_validates_linux_elf_without_writing_the_server_list() {
    let data = TempDir::new().unwrap();
    let keys = TempDir::new().unwrap();
    let _daemon = start_daemon(&data, None).await;
    let paths = AppPaths::resolve(Some(data.path()), None).unwrap();
    let client = IpcClient::connect(&paths, "server-deploy-test")
        .await
        .unwrap();

    let host = call_ok(
        &client,
        "host.create",
        json!({
            "name": "vps",
            "hostname": "203.0.113.10",
            "username": "ops"
        }),
    )
    .await;
    let host_id = host["id"].as_str().unwrap().to_owned();

    let linux_binary = keys.path().join("skein-server-x86_64");
    let mut elf = vec![0_u8; 64];
    elf[..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2;
    elf[5] = 1;
    elf[6] = 1;
    elf[18..20].copy_from_slice(&0x3eu16.to_le_bytes());
    std::fs::write(&linux_binary, elf).unwrap();
    let windows_binary = keys.path().join("skein-server.exe");
    std::fs::write(&windows_binary, b"MZfake-windows-binary").unwrap();

    let params = json!({
        "host_id": host_id,
        "name": "edge",
        "public_host": "vpn.example.com",
        "network_name": "office",
        "server_binary_path": linux_binary.display().to_string(),
        "remote_data_dir": "/var/lib/skein-server",
        "port": 7443,
        "relay_port": 7444,
    });
    let preview = call(&client, "network.server.deploy", params.clone(), true).await;
    assert!(
        preview.ok,
        "dry-run failed: {}",
        preview.error.map(|error| error.message).unwrap_or_default()
    );
    let result = preview.result.unwrap();
    assert_eq!(result["dry_run"], true);
    assert_eq!(result["action"], "network.server.deploy");
    assert_eq!(result["public_host"], "vpn.example.com");
    assert_eq!(result["binary_arch"], "x86_64");
    assert_eq!(result["binary_bytes"], 64);
    assert_eq!(result["binary_sha256"].as_str().unwrap().len(), 64);

    let mut bad_platform = params.clone();
    bad_platform["server_binary_path"] = json!(windows_binary.display().to_string());
    let rejected = call(&client, "network.server.deploy", bad_platform, false).await;
    assert!(!rejected.ok);
    assert_eq!(rejected.error.unwrap().code, ErrorCode::ValidationFailed);

    let rejected_batch = call(
        &client,
        "batch.execute",
        json!({
            "operations": [{
                "method": "network.server.deploy",
                "params": params
            }],
            "stop_on_error": false
        }),
        false,
    )
    .await;
    assert!(!rejected_batch.ok);
    assert_eq!(
        rejected_batch.error.unwrap().code,
        ErrorCode::ValidationFailed
    );

    let listed = call_ok(&client, "network.server.list", json!({})).await;
    assert!(listed["items"].as_array().unwrap().is_empty());
    let audit = call_ok(&client, "audit.list", json!({ "limit": 100 })).await;
    let audit_text = serde_json::to_string(&audit).unwrap();
    assert!(!audit_text.contains(&linux_binary.display().to_string()));
    assert!(!audit_text.contains("fake-windows-binary"));
}

mod support;

use support::{assert_secret_absent_in_tree, run_cli, start_daemon};
use tempfile::TempDir;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn credential_crud_is_metadata_only_and_reference_checked() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(&dir, None).await;

    let status = run_cli(&dir, &["--json", "credential", "status"], None).await;
    let status_value = status.result();
    assert_eq!(status_value["backend"], "encrypted_file");
    assert_eq!(status_value["available"], true);

    let secret = "credential-plaintext-marker-9481";
    let imported = run_cli(
        &dir,
        &[
            "--json",
            "credential",
            "import",
            "--kind",
            "ssh-password",
            "--label",
            "Prod root",
        ],
        Some(secret),
    )
    .await;
    let metadata = imported.result().clone();
    let credential_id = metadata["id"].as_str().unwrap().to_owned();
    assert!(credential_id.starts_with("cred_"));
    assert_eq!(metadata["kind"], "ssh_password");
    assert_eq!(metadata["label"], "Prod root");
    assert!(
        metadata["fingerprint"]
            .as_str()
            .unwrap()
            .starts_with("hmac-sha256:")
    );
    assert!(!imported.stdout.contains(secret));
    assert!(!imported.stderr.contains(secret));

    let listed = run_cli(&dir, &["--json", "credential", "list"], None).await;
    let listed_value = listed.result();
    assert_eq!(listed_value["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed_value["items"][0]["id"], credential_id);
    assert!(!listed.stdout.contains(secret));

    let fetched = run_cli(&dir, &["--json", "credential", "get", &credential_id], None).await;
    assert_eq!(fetched.result()["id"], credential_id);
    assert!(!fetched.stdout.contains(secret));

    let renamed = run_cli(
        &dir,
        &[
            "--json",
            "credential",
            "update",
            &credential_id,
            "--label",
            "Production root",
        ],
        None,
    )
    .await;
    assert_eq!(renamed.result()["label"], "Production root");

    let dry_secret = "dry-run-secret-not-stored";
    let dry_import = run_cli(
        &dir,
        &[
            "--json",
            "--dry-run",
            "credential",
            "import",
            "--kind",
            "ssh-password",
            "--label",
            "Dry run",
        ],
        Some(dry_secret),
    )
    .await;
    let dry_value = dry_import.expect_ok();
    assert_eq!(dry_value["meta"]["dry_run"], true);
    assert!(
        dry_value["result"]["id"]
            .as_str()
            .unwrap()
            .starts_with("cred_")
    );
    let after_dry = run_cli(&dir, &["--json", "credential", "list"], None).await;
    assert_eq!(after_dry.result()["items"].as_array().unwrap().len(), 1);
    assert_secret_absent_in_tree(dir.path(), dry_secret.as_bytes());

    let missing_ref = "cred_0193c5e0d4b27f3a8b1c5e9f6a2d4b70";
    let missing_host = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            "Missing credential",
            "--hostname",
            "127.0.0.1",
            "--username",
            "root",
            "--credential-ref",
            missing_ref,
        ],
        None,
    )
    .await;
    assert_eq!(missing_host.code, Some(3));
    assert_eq!(
        missing_host.json.as_ref().unwrap()["error"]["code"],
        "credential_not_found"
    );

    let proxy_secret = "proxy-password-marker-1122";
    let proxy_import = run_cli(
        &dir,
        &[
            "--json",
            "credential",
            "import",
            "--kind",
            "proxy-password",
            "--label",
            "Proxy",
        ],
        Some(proxy_secret),
    )
    .await;
    let proxy_id = proxy_import.result()["id"].as_str().unwrap().to_owned();
    let incompatible_host = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            "Wrong kind",
            "--hostname",
            "127.0.0.1",
            "--username",
            "root",
            "--credential-ref",
            &proxy_id,
        ],
        None,
    )
    .await;
    assert_eq!(incompatible_host.code, Some(2));
    assert_eq!(
        incompatible_host.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    let host = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            "Credential bound host",
            "--hostname",
            "127.0.0.1",
            "--username",
            "deploy",
            "--credential-ref",
            &credential_id,
            "--ssh-kex",
            "curve25519-sha256",
            "--ssh-cipher",
            "aes256-gcm@openssh.com",
            "--ssh-mac",
            "hmac-sha2-256-etm@openssh.com",
            "--ssh-host-key",
            "ssh-ed25519",
            "--no-reconnect",
        ],
        None,
    )
    .await;
    let host_value = host.result();
    let host_id = host_value["id"].as_str().unwrap().to_owned();
    assert_eq!(host_value["host_key_policy"], "accept_new");
    assert_eq!(host_value["reconnect_enabled"], false);
    assert_eq!(
        host_value["ssh_algorithms"]["host_key_algorithms"],
        serde_json::json!(["ssh-ed25519"])
    );

    let blocked_delete = run_cli(
        &dir,
        &["--json", "credential", "delete", &credential_id],
        None,
    )
    .await;
    assert_eq!(blocked_delete.code, Some(5));
    let blocked_json = blocked_delete.json.as_ref().unwrap();
    assert_eq!(blocked_json["error"]["code"], "conflict");
    assert_eq!(blocked_json["error"]["details"]["references"][0], host_id);

    let invalid_patch = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "update",
            &host_id,
            "--credential-ref",
            missing_ref,
        ],
        None,
    )
    .await;
    assert_eq!(invalid_patch.code, Some(3));

    let cleared = run_cli(
        &dir,
        &["--json", "host", "update", &host_id, "--clear-credential"],
        None,
    )
    .await;
    assert!(cleared.result().get("credential_ref").is_none());

    let deleted = run_cli(
        &dir,
        &["--json", "credential", "delete", &credential_id],
        None,
    )
    .await;
    assert_eq!(deleted.result()["deleted"], true);
    let remaining = run_cli(&dir, &["--json", "credential", "list"], None).await;
    assert_eq!(remaining.result()["items"].as_array().unwrap().len(), 1);

    assert_secret_absent_in_tree(dir.path(), secret.as_bytes());
    assert_secret_absent_in_tree(dir.path(), proxy_secret.as_bytes());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let vault_dir = dir.path().join("vault");
        let mode = std::fs::metadata(&vault_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        for name in ["master.key", "credentials.json"] {
            let path = vault_dir.join(name);
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "unexpected mode for {}", path.display());
        }
    }

    daemon.shutdown().await.unwrap();
}

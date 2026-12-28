mod support;

use support::{run_cli, start_daemon};
use tempfile::TempDir;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sftp_list_dry_run_validation_methods_and_audit() {
    let dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&dir, None).await;

    let version = run_cli(&dir, &["--json", "version"], None)
        .await
        .result()
        .clone();
    assert!(
        version["methods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|method| method == "sftp.list")
    );
    let health = run_cli(&dir, &["--json", "health"], None)
        .await
        .result()
        .clone();
    assert!(
        health["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|capability| capability == "sftp.list")
    );

    let host = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "create",
            "--name",
            "List dry-run host",
            "--hostname",
            "127.0.0.1",
            "--username",
            "tester",
        ],
        None,
    )
    .await
    .result()
    .clone();
    let host_id = host["id"].as_str().unwrap().to_owned();

    let dry_run = run_cli(
        &dir,
        &[
            "--json",
            "--dry-run",
            "sftp",
            "ls",
            "--host",
            &host_id,
            "/does/not/need/to/exist",
            "--max-entries",
            "25",
            "--list-timeout-ms",
            "5000",
        ],
        None,
    )
    .await;
    let preview = dry_run.expect_ok()["result"].clone();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["host_id"], host_id);
    assert_eq!(preview["path"], "/does/not/need/to/exist");
    assert_eq!(preview["max_entries"], 25);
    assert_eq!(preview["timeout_ms"], 5000);

    let defaults = run_cli(
        &dir,
        &["--json", "--dry-run", "sftp", "ls", "--host", &host_id],
        None,
    )
    .await
    .result()
    .clone();
    assert_eq!(defaults["path"], ".");
    assert_eq!(defaults["max_entries"], 500);
    assert_eq!(defaults["timeout_ms"], 15_000);

    let invalid_entries = run_cli(
        &dir,
        &[
            "--json",
            "sftp",
            "ls",
            "--host",
            &host_id,
            "--dry-run",
            "--max-entries",
            "0",
        ],
        None,
    )
    .await;
    assert_eq!(invalid_entries.code, Some(2));
    assert_eq!(
        invalid_entries.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    let too_many_entries = run_cli(
        &dir,
        &[
            "--json",
            "sftp",
            "ls",
            "--host",
            &host_id,
            "--dry-run",
            "--max-entries",
            "5001",
        ],
        None,
    )
    .await;
    assert_eq!(too_many_entries.code, Some(2));
    assert_eq!(
        too_many_entries.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    let invalid_timeout = run_cli(
        &dir,
        &[
            "--json",
            "sftp",
            "ls",
            "--host",
            &host_id,
            "--dry-run",
            "--list-timeout-ms",
            "99",
        ],
        None,
    )
    .await;
    assert_eq!(invalid_timeout.code, Some(2));
    assert_eq!(
        invalid_timeout.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    let missing_host = run_cli(
        &dir,
        &[
            "--json",
            "sftp",
            "ls",
            "--host",
            "host_00000000000000000000000000000001",
            "--dry-run",
        ],
        None,
    )
    .await;
    assert_eq!(missing_host.code, Some(3));
    assert_eq!(
        missing_host.json.as_ref().unwrap()["error"]["code"],
        "not_found"
    );

    let audit = run_cli(
        &dir,
        &["--json", "audit", "list", "--method", "sftp.list"],
        None,
    )
    .await
    .result()
    .clone();
    let items = audit["items"].as_array().unwrap();
    let outcomes: Vec<&str> = items
        .iter()
        .filter_map(|item| item["outcome"].as_str())
        .collect();
    assert!(outcomes.contains(&"dry_run"));
    assert!(outcomes.contains(&"failure"));
    assert!(items.iter().any(|item| {
        item["outcome"] == "dry_run"
            && item["resource_type"] == "sftp"
            && item["resource_id"] == host_id
            && item["details"]["path"] == "/does/not/need/to/exist"
    }));
}

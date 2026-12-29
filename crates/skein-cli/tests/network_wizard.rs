//! Cross-platform contract tests for the GUI onboarding backend:
//! `network.test` server discovery and single-binary `node.agent.export`.

mod support;

use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use skein_server::bootstrap::ServerPaths;
use skein_server::{ServerInitOptions, ServerRuntime, init_server, load_config};
use skein_types::ServerRole;
use support::{assert_secret_absent_in_tree, run_cli, start_daemon};
use tempfile::TempDir;

static ALLOCATED_PORTS: LazyLock<Mutex<HashSet<u16>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn claim_port(port: u16) -> bool {
    ALLOCATED_PORTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(port)
}

fn free_dual_port() -> u16 {
    for _ in 0..200 {
        let udp = UdpSocket::bind("127.0.0.1:0").expect("bind udp");
        let port = udp.local_addr().unwrap().port();
        if TcpListener::bind(("127.0.0.1", port)).is_ok() && claim_port(port) {
            return port;
        }
    }
    panic!("no free dual TCP/UDP port");
}

fn free_tcp_port() -> u16 {
    for _ in 0..200 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind tcp");
        let port = listener.local_addr().unwrap().port();
        if claim_port(port) {
            return port;
        }
    }
    panic!("no free TCP port");
}

fn export_args<'a>(
    network_id: &'a str,
    coord_url: &'a str,
    ca_file: &'a str,
    agent_binary: &'a str,
    export_dir: &'a str,
    token: &'a str,
) -> Vec<&'a str> {
    vec![
        "node",
        "agent-export",
        "--network-id",
        network_id,
        "--node-name",
        "office-pc",
        "--coordination-url",
        coord_url,
        "--ca-file",
        ca_file,
        "--agent-binary",
        agent_binary,
        "--output-dir",
        export_dir,
        "--token",
        token,
    ]
}

fn fake_agent_binary() -> Vec<u8> {
    let mut bytes = if cfg!(windows) {
        b"MZ".to_vec()
    } else if cfg!(target_os = "macos") {
        vec![0xCF, 0xFA, 0xED, 0xFE]
    } else {
        let mut elf = vec![0_u8; 20];
        elf[..4].copy_from_slice(b"\x7FELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[6] = 1;
        elf[18..20].copy_from_slice(&0x3eu16.to_le_bytes());
        elf
    };
    bytes.extend_from_slice(b"SKEIN-WINTUN-EMBEDDED-V1\nMZfake-single-binary-payload");
    bytes
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn network_test_and_single_binary_agent_export_contract() {
    let root = TempDir::new().unwrap();
    let server_dir = root.path().join("server");
    let coord_port = free_dual_port();
    let relay_port = free_dual_port();
    let admin_port = free_tcp_port();
    let metrics_port = free_tcp_port();
    let health_port = free_tcp_port();
    let init = init_server(ServerInitOptions {
        data_dir: server_dir.clone(),
        config_path: Some(server_dir.join("server.json")),
        region: "test".to_owned(),
        role: ServerRole::SignalingAndRelay,
        coordination_listen: format!("127.0.0.1:{coord_port}")
            .parse::<SocketAddr>()
            .unwrap(),
        relay_listen: Some(
            format!("127.0.0.1:{relay_port}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        relay_advertise_url: Some(format!("quic://127.0.0.1:{relay_port}")),
        admin_listen: Some(
            format!("127.0.0.1:{admin_port}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        metrics_listen: Some(
            format!("127.0.0.1:{metrics_port}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        health_listen: Some(
            format!("127.0.0.1:{health_port}")
                .parse::<SocketAddr>()
                .unwrap(),
        ),
        server_names: vec!["localhost".to_owned()],
        network_id: None,
        network_name: "wizard-net".to_owned(),
        cidr: "10.90.0.0/24".to_owned(),
        mtu: 1380,
        interface_metric: 5300,
        cert_ttl_s: 3600,
        relay_ticket_ttl_s: 30,
        node_offline_timeout_s: 10,
        force: false,
    })
    .unwrap();
    let config = load_config(Path::new(&init.config_path), true).unwrap();
    let server = ServerRuntime::start(config.clone(), Some(Path::new(&init.config_path)), None)
        .await
        .unwrap();
    let paths = ServerPaths::new(&server_dir);
    let ca_file = paths.ca_cert.display().to_string();
    let coord_url = format!("quic://127.0.0.1:{coord_port}");
    let relay_url = format!("quic://127.0.0.1:{relay_port}");
    let network_id = config.network.network_id.to_string();

    let daemon_dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&daemon_dir, None).await;

    let tested = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "test",
            "--coordination-url",
            &coord_url,
            "--relay-url",
            &relay_url,
            "--ca-file",
            &ca_file,
            "--network-id",
            &network_id,
        ],
        None,
    )
    .await;
    let test_result = tested.expect_ok()["result"].clone();
    assert_eq!(test_result["ok"], true);
    assert_eq!(test_result["network_id"], network_id);
    assert_eq!(test_result["network_name"], "wizard-net");
    assert_eq!(test_result["server_role"], "signaling_and_relay");
    assert_eq!(test_result["coordination_url"], coord_url);
    assert!(test_result["protocol_min"].as_u64().unwrap() <= 1);
    assert!(test_result["protocol_max"].as_u64().unwrap() >= 1);

    let wrong_network = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "test",
            "--coordination-url",
            &coord_url,
            "--ca-file",
            &ca_file,
            "--network-id",
            "net_00000000000000000000000000000002",
        ],
        None,
    )
    .await;
    assert_eq!(wrong_network.code, Some(2));
    assert_eq!(
        wrong_network.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    let missing_ca = run_cli(
        &daemon_dir,
        &[
            "--json",
            "network",
            "test",
            "--coordination-url",
            &coord_url,
        ],
        None,
    )
    .await;
    assert_eq!(missing_ca.code, Some(2));
    assert_eq!(
        missing_ca.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    let fake_binary: PathBuf = root.path().join("fixture-agent");
    std::fs::write(&fake_binary, fake_agent_binary()).unwrap();
    let export_dir = root.path().join("exports");
    let export_dir_text = export_dir.display().to_string();
    let fake_binary_text = fake_binary.display().to_string();
    let token = "skein_enroll_export_once_secret_123";

    let mut dry_args = vec!["--json", "--dry-run"];
    dry_args.extend(export_args(
        &network_id,
        &coord_url,
        &ca_file,
        &fake_binary_text,
        &export_dir_text,
        token,
    ));
    let dry = run_cli(&daemon_dir, &dry_args, None).await;
    let dry_result = dry.expect_ok()["result"].clone();
    assert_eq!(dry_result["dry_run"], true);
    assert!(!export_dir.exists(), "dry-run must not create output dir");
    assert!(
        !dry_result.to_string().contains(token),
        "dry-run preview must not contain the token"
    );

    let mut export_run_args = vec!["--json"];
    export_run_args.extend(export_args(
        &network_id,
        &coord_url,
        &ca_file,
        &fake_binary_text,
        &export_dir_text,
        token,
    ));
    let exported = run_cli(&daemon_dir, &export_run_args, None).await;
    let result = exported.expect_ok()["result"].clone();
    assert_eq!(result["platform"], std::env::consts::OS);
    assert_eq!(result["node_name"], "office-pc");
    assert_eq!(result["network_id"], network_id);
    let binary_path = PathBuf::from(result["binary_path"].as_str().unwrap());
    assert!(binary_path.is_file());
    assert_eq!(std::fs::read(&binary_path).unwrap(), fake_agent_binary());
    assert_eq!(result["binary_sha256"].as_str().unwrap().len(), 64);
    assert!(
        result["default_data_dir"]
            .as_str()
            .unwrap()
            .contains("skein")
            || result["default_data_dir"]
                .as_str()
                .unwrap()
                .contains("Skein")
    );
    assert!(
        result["log_file_hint"]
            .as_str()
            .unwrap()
            .replace('\\', "/")
            .ends_with("logs/agent.log")
    );
    let command = result["start_command"].as_str().unwrap();
    assert!(command.contains(" run "));
    assert!(command.contains("--server"));
    assert!(command.contains(&coord_url));
    assert!(command.contains("--network-id"));
    assert!(command.contains(&network_id));
    assert!(command.contains("--node-name"));
    assert!(command.contains("--token"));
    assert!(command.contains(token));
    assert!(command.contains("--ca-pem-base64"));
    assert!(command.ends_with("--background"));
    assert!(command.contains(&binary_path.display().to_string()));
    assert!(
        result["notes"]
            .to_string()
            .contains("no ZIP, config file, or install script")
    );
    assert!(
        !result["notes"].to_string().contains(token),
        "notes must never echo the token"
    );

    #[cfg(windows)]
    {
        let bad_binary = root.path().join("fixture-agent-without-wintun.exe");
        std::fs::write(&bad_binary, b"MZfake-agent-without-embedded-wintun").unwrap();
        let bad_export_dir = root.path().join("exports-without-wintun");
        let mut bad_args = vec!["--json"];
        bad_args.extend(export_args(
            &network_id,
            &coord_url,
            &ca_file,
            bad_binary.to_str().unwrap(),
            bad_export_dir.to_str().unwrap(),
            token,
        ));
        let rejected = run_cli(&daemon_dir, &bad_args, None).await;
        assert_eq!(rejected.code, Some(2));
        let error = &rejected.json.as_ref().unwrap()["error"];
        assert_eq!(error["code"], "validation_failed");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("does not embed wintun.dll"),
            "unexpected error: {error}"
        );
        assert!(
            !bad_export_dir.exists(),
            "rejected Windows export must not write files"
        );
    }

    let mut retry_args = vec!["--json", "--idempotency-key", "retry-export"];
    retry_args.extend(export_args(
        &network_id,
        &coord_url,
        &ca_file,
        &fake_binary_text,
        &export_dir_text,
        token,
    ));
    let retry = run_cli(&daemon_dir, &retry_args, None).await;
    assert_eq!(retry.code, Some(2));
    assert_eq!(
        retry.json.as_ref().unwrap()["error"]["code"],
        "invalid_request"
    );

    let audit = run_cli(
        &daemon_dir,
        &["--json", "audit", "list", "--method", "node.agent.export"],
        None,
    )
    .await;
    let audit_value = audit.expect_ok()["result"].clone();
    let items = audit_value["items"].as_array().expect("audit items");
    assert!(items.iter().any(|item| {
        item["method"] == "node.agent.export"
            && item["outcome"] == "success"
            && !item.to_string().contains(token)
    }));
    assert!(
        !audit_value.to_string().contains(token),
        "audit output must not contain token"
    );
    assert_secret_absent_in_tree(daemon_dir.path(), token.as_bytes());

    server.shutdown().await;
}

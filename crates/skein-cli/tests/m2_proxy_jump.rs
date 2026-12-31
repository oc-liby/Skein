#![cfg(target_os = "linux")]

mod support;

use std::net::{IpAddr, SocketAddr};

use base64::Engine as _;
use serde_json::Value;
use support::{CliResult, TestSshServer, run_cli, start_daemon, unique_name};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

struct MockProxy {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl Drop for MockProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_socks5_proxy(auth: Option<(&'static str, &'static str)>) -> MockProxy {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let expected = auth.map(|(user, pass)| (user.to_owned(), pass.to_owned()));
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let expected = expected.clone();
            tokio::spawn(async move {
                let _ = handle_socks5(stream, expected).await;
            });
        }
    });
    MockProxy { addr, task }
}

async fn handle_socks5(
    mut stream: TcpStream,
    expected: Option<(String, String)>,
) -> std::io::Result<()> {
    let mut greeting = [0_u8; 2];
    stream.read_exact(&mut greeting).await?;
    let mut methods = vec![0_u8; greeting[1] as usize];
    stream.read_exact(&mut methods).await?;
    if let Some((expected_user, expected_pass)) = expected {
        if !methods.contains(&0x02) {
            stream.write_all(&[0x05, 0xFF]).await?;
            return Ok(());
        }
        stream.write_all(&[0x05, 0x02]).await?;
        let mut ver_ulen = [0_u8; 2];
        stream.read_exact(&mut ver_ulen).await?;
        let mut user = vec![0_u8; ver_ulen[1] as usize];
        stream.read_exact(&mut user).await?;
        let mut plen = [0_u8; 1];
        stream.read_exact(&mut plen).await?;
        let mut pass = vec![0_u8; plen[0] as usize];
        stream.read_exact(&mut pass).await?;
        if ver_ulen[0] != 0x01
            || user != expected_user.as_bytes()
            || pass != expected_pass.as_bytes()
        {
            stream.write_all(&[0x01, 0x01]).await?;
            return Ok(());
        }
        stream.write_all(&[0x01, 0x00]).await?;
    } else {
        if !methods.contains(&0x00) {
            stream.write_all(&[0x05, 0xFF]).await?;
            return Ok(());
        }
        stream.write_all(&[0x05, 0x00]).await?;
    }

    let mut header = [0_u8; 4];
    stream.read_exact(&mut header).await?;
    if header[0] != 0x05 || header[1] != 0x01 {
        stream
            .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await?;
        return Ok(());
    }
    let target_host = match header[3] {
        0x01 => {
            let mut octets = [0_u8; 4];
            stream.read_exact(&mut octets).await?;
            IpAddr::from(octets).to_string()
        }
        0x04 => {
            let mut octets = [0_u8; 16];
            stream.read_exact(&mut octets).await?;
            IpAddr::from(octets).to_string()
        }
        0x03 => {
            let mut len = [0_u8; 1];
            stream.read_exact(&mut len).await?;
            let mut domain = vec![0_u8; len[0] as usize];
            stream.read_exact(&mut domain).await?;
            String::from_utf8_lossy(&domain).into_owned()
        }
        _ => {
            stream
                .write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await?;
            return Ok(());
        }
    };
    let mut port = [0_u8; 2];
    stream.read_exact(&mut port).await?;
    let target_port = u16::from_be_bytes(port);
    let mut upstream = match TcpStream::connect((target_host.as_str(), target_port)).await {
        Ok(upstream) => upstream,
        Err(_) => {
            stream
                .write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await?;
            return Ok(());
        }
    };
    stream
        .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
        .await?;
    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
    Ok(())
}

async fn start_http_proxy(auth: Option<(&'static str, &'static str)>) -> MockProxy {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let expected = auth.map(|(user, pass)| (user.to_owned(), pass.to_owned()));
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let expected = expected.clone();
            tokio::spawn(async move {
                let _ = handle_http(stream, expected).await;
            });
        }
    });
    MockProxy { addr, task }
}

async fn handle_http(
    mut stream: TcpStream,
    expected: Option<(String, String)>,
) -> std::io::Result<()> {
    let mut request = Vec::new();
    let mut byte = [0_u8; 1];
    while request.len() < 16 * 1024 {
        stream.read_exact(&mut byte).await?;
        request.push(byte[0]);
        if request.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&request);
    let first_line = text.lines().next().unwrap_or_default();
    let mut parts = first_line.split_whitespace();
    if parts.next() != Some("CONNECT") {
        stream
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")
            .await?;
        return Ok(());
    }
    let authority = parts.next().unwrap_or_default().to_owned();
    if let Some((user, pass)) = expected {
        let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        let wanted = format!("Proxy-Authorization: Basic {encoded}");
        if !text.lines().any(|line| line.eq_ignore_ascii_case(&wanted)) {
            stream
                .write_all(
                    b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n",
                )
                .await?;
            return Ok(());
        }
    }
    let Some((host, port)) = authority.rsplit_once(':') else {
        stream
            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
            .await?;
        return Ok(());
    };
    let port: u16 = port.parse().unwrap_or(0);
    let mut upstream = match TcpStream::connect((host.trim_matches(['[', ']']), port)).await {
        Ok(upstream) => upstream,
        Err(_) => {
            stream
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .await?;
            return Ok(());
        }
    };
    stream
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await?;
    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
    Ok(())
}

async fn run_cli_strings(dir: &TempDir, args: &[String], stdin: Option<&str>) -> CliResult {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_cli(dir, &refs, stdin).await
}

async fn import_credential(dir: &TempDir, kind: &str, label: &str, secret: &str) -> String {
    let result = run_cli(
        dir,
        &[
            "--json",
            "credential",
            "import",
            "--kind",
            kind,
            "--label",
            label,
        ],
        Some(secret),
    )
    .await;
    result.result()["id"].as_str().unwrap().to_owned()
}

async fn create_host(
    dir: &TempDir,
    server: &TestSshServer,
    name: &str,
    credential: &str,
    extra: &[String],
) -> String {
    let mut args = vec![
        "--json".to_owned(),
        "host".to_owned(),
        "create".to_owned(),
        "--name".to_owned(),
        name.to_owned(),
        "--hostname".to_owned(),
        "127.0.0.1".to_owned(),
        "--port".to_owned(),
        server.port.to_string(),
        "--username".to_owned(),
        server.username.clone(),
        "--known-hosts".to_owned(),
        server.known_hosts_path.display().to_string(),
        "--host-key-policy".to_owned(),
        "accept_new".to_owned(),
        "--credential-ref".to_owned(),
        credential.to_owned(),
        "--connect-timeout-ms".to_owned(),
        "5000".to_owned(),
    ];
    args.extend(extra.iter().cloned());
    run_cli_strings(dir, &args, None).await.result()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn exec_on_host(dir: &TempDir, host_id: &str, command: &str) -> Value {
    let response = run_cli(
        dir,
        &["--json", "exec", "--host", host_id, "--command", command],
        None,
    )
    .await;
    let value = response.json.as_ref().expect("expected JSON output");
    assert_eq!(
        value["ok"], true,
        "exec JSON envelope failed: stdout={}\nstderr={}",
        response.stdout, response.stderr
    );
    value["result"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authenticated_socks5_http_proxy_default_credential_and_errors() {
    let server = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&dir, None).await;
    let ssh_credential =
        import_credential(&dir, "ssh-password", "SSH login", &server.password).await;
    let socks_password = import_credential(&dir, "proxy-password", "SOCKS", "s3cret").await;
    let http_password = import_credential(&dir, "proxy-password", "HTTP", "h2").await;
    let wrong_password = import_credential(&dir, "proxy-password", "Wrong", "wrong").await;

    let socks = start_socks5_proxy(Some(("alice", "s3cret"))).await;
    let socks_url = format!("socks5://alice@{}", socks.addr);
    let socks_host = create_host(
        &dir,
        &server,
        "SOCKS host",
        &ssh_credential,
        &[
            "--proxy-url".to_owned(),
            socks_url.clone(),
            "--proxy-credential-ref".to_owned(),
            socks_password.clone(),
        ],
    )
    .await;
    let op = exec_on_host(&dir, &socks_host, "printf socks-ok").await;
    assert_eq!(op["status"], "succeeded", "SOCKS exec failed: {op}");
    assert_eq!(op["result"]["stdout"], "socks-ok");
    assert_eq!(op["result"]["route"], serde_json::json!(["proxy:socks5"]));
    let protected = run_cli(
        &dir,
        &["--json", "credential", "delete", &socks_password],
        None,
    )
    .await;
    assert_eq!(protected.code, Some(5));
    assert!(
        protected.json.as_ref().unwrap()["error"]["details"]["references"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == &socks_host)
    );
    let tested = run_cli(
        &dir,
        &["--json", "host", "test", &socks_host, "--wait"],
        None,
    )
    .await;
    let tested_value = tested.expect_ok()["result"].clone();
    assert_eq!(tested_value["status"], "succeeded");
    assert_eq!(tested_value["result"]["reachable"], true);
    assert_eq!(tested_value["result"]["authenticated"], true);
    assert_eq!(
        tested_value["result"]["route"],
        serde_json::json!(["proxy:socks5"])
    );

    let http = start_http_proxy(Some(("bob", "h2"))).await;
    let http_url = format!("http://bob@{}", http.addr);
    let http_host = create_host(
        &dir,
        &server,
        "HTTP host",
        &ssh_credential,
        &[
            "--proxy-url".to_owned(),
            http_url,
            "--proxy-credential-ref".to_owned(),
            http_password,
        ],
    )
    .await;
    let op = exec_on_host(&dir, &http_host, "printf http-ok").await;
    assert_eq!(op["status"], "succeeded", "HTTP CONNECT exec failed: {op}");
    assert_eq!(op["result"]["stdout"], "http-ok");
    assert_eq!(
        op["result"]["route"],
        serde_json::json!(["proxy:http_connect"])
    );

    let default_host = create_host(
        &dir,
        &server,
        "Default proxy credential host",
        &ssh_credential,
        &["--proxy-url".to_owned(), socks_url.clone()],
    )
    .await;
    let setting = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "settings".to_owned(),
            "set".to_owned(),
            "proxy.default_credential_ref".to_owned(),
            format!("\"{socks_password}\""),
        ],
        None,
    )
    .await;
    assert_eq!(setting.expect_ok()["result"]["value"], socks_password);
    let op = exec_on_host(&dir, &default_host, "printf default-cred-ok").await;
    assert_eq!(
        op["status"], "succeeded",
        "default proxy credential failed: {op}"
    );
    assert_eq!(op["result"]["stdout"], "default-cred-ok");

    let bad_auth_host = create_host(
        &dir,
        &server,
        "Bad proxy auth",
        &ssh_credential,
        &[
            "--proxy-url".to_owned(),
            socks_url,
            "--proxy-credential-ref".to_owned(),
            wrong_password,
        ],
    )
    .await;
    let failed = exec_on_host(&dir, &bad_auth_host, "true").await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"]["code"], "auth_failed");
    let bad_test = run_cli(
        &dir,
        &["--json", "host", "test", &bad_auth_host, "--wait"],
        None,
    )
    .await;
    let bad_test_value = bad_test.expect_ok()["result"].clone();
    assert_eq!(bad_test_value["status"], "succeeded");
    assert_eq!(bad_test_value["result"]["reachable"], false);
    assert_eq!(bad_test_value["result"]["error_code"], "auth_failed");

    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);
    let unreachable_host = create_host(
        &dir,
        &server,
        "Unreachable proxy",
        &ssh_credential,
        &[
            "--proxy-url".to_owned(),
            format!("socks5://127.0.0.1:{closed_port}"),
        ],
    )
    .await;
    let failed = exec_on_host(&dir, &unreachable_host, "true").await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"]["code"], "unavailable");

    for invalid in [
        "ftp://127.0.0.1:21",
        "socks5://alice:plaintext-secret@127.0.0.1:1080",
    ] {
        let rejected = run_cli_strings(
            &dir,
            &[
                "--json".to_owned(),
                "host".to_owned(),
                "create".to_owned(),
                "--name".to_owned(),
                unique_name("invalid-proxy"),
                "--hostname".to_owned(),
                "127.0.0.1".to_owned(),
                "--username".to_owned(),
                "u".to_owned(),
                "--proxy-url".to_owned(),
                invalid.to_owned(),
            ],
            None,
        )
        .await;
        assert_eq!(
            rejected.code,
            Some(2),
            "expected validation failure for {invalid}"
        );
        assert_eq!(
            rejected.json.as_ref().unwrap()["error"]["code"],
            "validation_failed"
        );
        assert!(!rejected.stdout.contains("plaintext-secret"));
    }

    server.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_jump_two_hops_sftp_cycle_and_reference_validation() {
    let jump1 = TestSshServer::start().await;
    let jump2 = TestSshServer::start().await;
    let target = TestSshServer::start().await;
    let dir = TempDir::new().unwrap();
    let _daemon = start_daemon(&dir, None).await;
    let cred1 = import_credential(&dir, "ssh-password", "jump1", &jump1.password).await;
    let cred2 = import_credential(&dir, "ssh-password", "jump2", &jump2.password).await;
    let cred3 = import_credential(&dir, "ssh-password", "target", &target.password).await;

    let jump1_id = create_host(&dir, &jump1, "jump1", &cred1, &[]).await;
    let jump2_id = create_host(
        &dir,
        &jump2,
        "jump2",
        &cred2,
        &["--jump-host".to_owned(), jump1_id.clone()],
    )
    .await;
    let target_id = create_host(
        &dir,
        &target,
        "target",
        &cred3,
        &["--jump-host".to_owned(), jump2_id.clone()],
    )
    .await;

    let op = exec_on_host(&dir, &target_id, "printf jump-ok").await;
    assert_eq!(op["status"], "succeeded", "ProxyJump exec failed: {op}");
    assert_eq!(op["result"]["stdout"], "jump-ok");
    assert_eq!(
        op["result"]["route"],
        serde_json::json!([
            "direct",
            format!("jump:{jump1_id}"),
            format!("jump:{jump2_id}"),
        ])
    );

    let local = dir.path().join("jump-sftp.bin");
    std::fs::write(&local, b"through-two-jumps").unwrap();
    let remote = target.root.join("home").join("jump-sftp.bin");
    let transfer = run_cli_strings(
        &dir,
        &[
            "--json".to_owned(),
            "sftp".to_owned(),
            "put".to_owned(),
            "--host".to_owned(),
            target_id.clone(),
            local.display().to_string(),
            remote.display().to_string(),
        ],
        None,
    )
    .await;
    let transfer_value = transfer.expect_ok()["result"].clone();
    assert_eq!(transfer_value["status"], "succeeded");
    assert_eq!(std::fs::read(&remote).unwrap(), b"through-two-jumps");

    let delete_jump = run_cli(&dir, &["--json", "host", "delete", &jump2_id], None).await;
    assert_eq!(delete_jump.code, Some(5));
    let error = &delete_jump.json.as_ref().unwrap()["error"];
    assert_eq!(error["code"], "conflict");
    assert!(
        error["details"]["references"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == &target_id)
    );

    let cycle = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "update",
            &jump1_id,
            "--jump-host",
            &target_id,
        ],
        None,
    )
    .await;
    assert_eq!(cycle.code, Some(2));
    assert_eq!(
        cycle.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    let self_jump = run_cli(
        &dir,
        &[
            "--json",
            "host",
            "update",
            &target_id,
            "--jump-host",
            &target_id,
        ],
        None,
    )
    .await;
    assert_eq!(self_jump.code, Some(2));
    assert_eq!(
        self_jump.json.as_ref().unwrap()["error"]["code"],
        "validation_failed"
    );

    target.cleanup().await;
    jump2.cleanup().await;
    jump1.cleanup().await;
}

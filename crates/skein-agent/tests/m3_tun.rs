#![cfg(target_os = "linux")]

//! Real Linux TUN integration: interface/route setup, kernel ICMP round trip
//! through the encrypted peer data plane, single-sided candidate renegotiation,
//! and cleanup.

use std::collections::HashSet;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::path::Path;
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use chrono::Utc;
use skein_agent::{NodeEvent, NodeRuntimeConfig, start_node};
use skein_network::crypto::generate_enrollment_token;
use skein_network::protocol::ClientRuntimeConfig;
use skein_server::bootstrap::ServerPaths;
use skein_server::store::{EnrollmentTokenRecord, ServerStore};
use skein_server::{ServerInitOptions, ServerRuntime, init_server, load_config};
use skein_types::{
    AgentConfig, CandidateAddr, CandidateKind, DirectMode, NodeId, PathChangeKind, PathKind,
    ServerEndpoints, ServerRole,
};
use tokio::sync::mpsc;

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
    panic!("no free dual port");
}

fn free_tcp_port() -> u16 {
    for _ in 0..200 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind tcp");
        let port = listener.local_addr().unwrap().port();
        if claim_port(port) {
            return port;
        }
    }
    panic!("no free tcp port");
}

fn ip_command(args: &[&str]) -> std::process::Output {
    Command::new("ip").args(args).output().expect("run ip")
}

fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    let (chunks, remainder) = data.as_chunks::<2>();
    for chunk in chunks {
        sum += u32::from(u16::from_be_bytes(*chunk));
    }
    if let Some(remainder) = remainder.first() {
        sum += u32::from(*remainder) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn icmp_echo_request(src: Ipv4Addr, dst: Ipv4Addr, id: u16, seq: u16) -> Vec<u8> {
    let payload = b"skein-tun-real-ping";
    let mut icmp = vec![
        8,
        0,
        0,
        0,
        (id >> 8) as u8,
        id as u8,
        (seq >> 8) as u8,
        seq as u8,
    ];
    icmp.extend_from_slice(payload);
    let checksum = internet_checksum(&icmp);
    icmp[2..4].copy_from_slice(&checksum.to_be_bytes());
    let total = 20 + icmp.len();
    let mut packet = vec![0u8; 20];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    packet[8] = 64;
    packet[9] = 1;
    packet[12..16].copy_from_slice(&src.octets());
    packet[16..20].copy_from_slice(&dst.octets());
    let header_checksum = internet_checksum(&packet);
    packet[10..12].copy_from_slice(&header_checksum.to_be_bytes());
    packet.extend_from_slice(&icmp);
    packet
}

fn record_path_events(
    rx: &mut mpsc::UnboundedReceiver<NodeEvent>,
    peer_id: &NodeId,
    renegotiated: &mut bool,
    fell_back_to_relay: &mut bool,
) {
    while let Ok(event) = rx.try_recv() {
        let NodeEvent::PathChanged(event) = event else {
            continue;
        };
        if event.node_id != *peer_id {
            continue;
        }
        if event.current == PathKind::Relayed {
            *fell_back_to_relay = true;
        }
        if event.change == PathChangeKind::AddressUpdated
            && event
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("renegotiated"))
        {
            *renegotiated = true;
        }
    }
}

fn agent_config(
    server: &ServerEndpoints,
    network_id: skein_types::NetworkId,
    name: &str,
    data_dir: &Path,
    interface_name: Option<&str>,
) -> AgentConfig {
    AgentConfig {
        server: server.clone(),
        network_id,
        node_name: name.to_owned(),
        data_dir: Some(data_dir.display().to_string()),
        capabilities: vec![
            "ipv4".to_owned(),
            "quic".to_owned(),
            "udp".to_owned(),
            "tcp-fallback".to_owned(),
            "hole-punch".to_owned(),
            "tun".to_owned(),
        ],
        ca_file: None,
        interface_name: interface_name.map(str::to_owned),
        listen_port: None,
        direct_mode: DirectMode::Auto,
        service_proxies: Vec::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn linux_tun_route_kernel_icmp_single_sided_candidate_renegotiation_and_cleanup() {
    let uid = String::from_utf8(Command::new("id").arg("-u").output().unwrap().stdout).unwrap();
    assert_eq!(uid.trim(), "0", "real TUN test requires root");
    assert!(
        Path::new("/dev/net/tun").exists(),
        "real TUN test requires /dev/net/tun"
    );
    let _ = tracing_subscriber::fmt()
        .with_env_filter("skein_agent=debug,skein_server=debug")
        .with_test_writer()
        .try_init();

    let temp = tempfile::tempdir().unwrap();
    let server_dir = temp.path().join("server");
    let coord_port = free_dual_port();
    let relay_port = free_dual_port();
    let admin_port = free_tcp_port();
    let metrics_port = free_tcp_port();
    let health_port = free_tcp_port();
    let pid = std::process::id();
    let cidr = format!("10.254.{}.0/30", (pid % 200) + 20);
    let interface_name = format!("skein{}", (pid % 9000) + 1000);
    assert!(interface_name.len() <= 15);
    let default_route_before = ip_command(&["route", "show", "default"]).stdout;

    let init = init_server(ServerInitOptions {
        data_dir: server_dir.clone(),
        config_path: Some(server_dir.join("server.json")),
        region: "tun".to_owned(),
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
        network_name: "tun-net".to_owned(),
        cidr: cidr.clone(),
        mtu: 1380,
        interface_metric: 5300,
        cert_ttl_s: 3600,
        relay_ticket_ttl_s: 30,
        node_offline_timeout_s: 10,
        force: false,
    })
    .unwrap();
    let mut server_config = load_config(Path::new(&init.config_path), true).unwrap();
    server_config.rollout.drain_timeout_s = 1;
    let server = ServerRuntime::start(
        server_config.clone(),
        Some(Path::new(&init.config_path)),
        None,
    )
    .await
    .unwrap();
    let paths = ServerPaths::new(&server_dir);
    let store = ServerStore::open(&paths.database).unwrap();
    let network_id = server_config.network.network_id;
    store
        .create_network_group(&network_id, "legacy-full-mesh", &[], true)
        .unwrap();
    let ca_pem = std::fs::read_to_string(&paths.ca_cert).unwrap();
    let mut tokens = Vec::new();
    for name in ["tun-a", "tun-b"] {
        let (token_id, token, hash) = generate_enrollment_token();
        store
            .create_enrollment_token(&EnrollmentTokenRecord {
                token_id,
                token_hash: hash,
                network_id: network_id.clone(),
                tenant_id: "tenant-tun".to_owned(),
                node_name: Some(name.to_owned()),
                max_uses: 1,
                uses: 0,
                expires_at: Utc::now() + chrono::Duration::minutes(5),
                revoked: false,
                created_at: Utc::now(),
            })
            .unwrap();
        tokens.push(token);
    }
    let endpoints = ServerEndpoints {
        coordination_url: format!("quic://127.0.0.1:{coord_port}"),
        relay_url: None,
        failover_coordination_urls: Vec::new(),
        failover_relay_urls: Vec::new(),
    };
    let (events_a_tx, mut events_a_rx) = mpsc::unbounded_channel::<NodeEvent>();
    let (events_b_tx, mut events_b_rx) = mpsc::unbounded_channel::<NodeEvent>();
    let (packets_b_tx, mut packets_b_rx) = mpsc::unbounded_channel();
    let dir_a = temp.path().join("node-a");
    let dir_b = temp.path().join("node-b");
    let node_a = start_node(NodeRuntimeConfig {
        agent: agent_config(
            &endpoints,
            network_id.clone(),
            "tun-a",
            &dir_a,
            Some(&interface_name),
        ),
        data_dir: dir_a,
        ca_cert_pem: Some(ca_pem.clone()),
        enrollment_token: Some(tokens.remove(0)),
        enable_tun: true,
        runtime: ClientRuntimeConfig::fast_for_tests(),
        events: Some(events_a_tx),
        received_packets: None,
    })
    .await
    .unwrap();
    let node_b = start_node(NodeRuntimeConfig {
        agent: agent_config(&endpoints, network_id, "tun-b", &dir_b, None),
        data_dir: dir_b,
        ca_cert_pem: Some(ca_pem),
        enrollment_token: Some(tokens.remove(0)),
        enable_tun: false,
        runtime: ClientRuntimeConfig::fast_for_tests(),
        events: Some(events_b_tx),
        received_packets: Some(packets_b_tx),
    })
    .await
    .unwrap();
    let status_a = node_a.wait_connected(Duration::from_secs(5)).await.unwrap();
    let status_b = node_b.wait_connected(Duration::from_secs(5)).await.unwrap();
    let node_a_id = status_a.local_node.as_ref().unwrap().node_id.clone();
    let node_b_id = status_b.local_node.as_ref().unwrap().node_id.clone();
    let vip_a: Ipv4Addr = status_a
        .local_node
        .as_ref()
        .unwrap()
        .virtual_ip
        .as_ref()
        .unwrap()
        .parse()
        .unwrap();
    let vip_b: Ipv4Addr = status_b
        .local_node
        .as_ref()
        .unwrap()
        .virtual_ip
        .as_ref()
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(vip_a, vip_b);
    node_a
        .wait_peer_path(&node_b_id, PathKind::Direct, Duration::from_secs(10))
        .await
        .unwrap();
    node_b
        .wait_peer_path(&node_a_id, PathKind::Direct, Duration::from_secs(10))
        .await
        .unwrap();

    // Interface, address, MTU, metric, and virtual-subnet-only route.
    let iface = status_a.virtual_interface.clone();
    assert!(iface.present && iface.up && iface.routes_installed);
    assert_eq!(
        iface.interface_name.as_deref(),
        Some(interface_name.as_str())
    );
    let vip_a_text = vip_a.to_string();
    assert_eq!(iface.local_virtual_ip.as_deref(), Some(vip_a_text.as_str()));
    assert_eq!(iface.virtual_cidr.as_deref(), Some(cidr.as_str()));
    assert_eq!(iface.mtu, Some(1380));
    assert_eq!(iface.metric, Some(5300));
    let link = ip_command(&["link", "show", "dev", &interface_name]);
    assert!(link.status.success(), "TUN interface should exist");
    let link_text = String::from_utf8_lossy(&link.stdout);
    assert!(link_text.contains("mtu 1380"));
    assert!(link_text.contains("UP"));
    let route = ip_command(&["route", "show", "exact", &cidr]);
    assert!(route.status.success());
    let route_text = String::from_utf8_lossy(&route.stdout);
    assert!(
        route_text.contains(&format!("dev {interface_name}")) && route_text.contains("metric 5300"),
        "unexpected virtual route: {route_text}"
    );
    assert_eq!(route_text.lines().count(), 1);
    assert_eq!(
        ip_command(&["route", "show", "default"]).stdout,
        default_route_before,
        "virtual LAN must never modify the default route"
    );

    // Kernel ICMP echo through the real TUN and the encrypted peer link.
    let request = icmp_echo_request(vip_b, vip_a, 0x4242, 7);
    node_b.inject_packet(vip_a, request).unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(5), packets_b_rx.recv())
        .await
        .expect("timed out waiting for kernel ICMP reply")
        .expect("packet channel closed");
    let (from, packet) = reply;
    assert_eq!(from, node_a_id);
    assert_eq!(packet[0] >> 4, 4);
    assert_eq!(packet[9], 1, "expected ICMP protocol");
    assert_eq!(&packet[12..16], &vip_a.octets());
    assert_eq!(&packet[16..20], &vip_b.octets());
    assert_eq!(packet[20], 0, "expected ICMP echo reply");
    assert_eq!(&packet[24..26], &0x4242_u16.to_be_bytes());
    assert_eq!(&packet[26..28], &7_u16.to_be_bytes());
    assert!(packet.ends_with(b"skein-tun-real-ping"));

    // Single-sided candidate change. `peer.rs` only initiates a direct
    // renegotiation from the lower node_id side, so make that side the only
    // one whose candidate provider changes; the other side keeps its
    // OS-enumerated baseline and must accept the replacement path learned
    // solely through signaling.
    let (changed, unchanged, changed_id, unchanged_id) = if node_a_id < node_b_id {
        (&node_a, &node_b, &node_a_id, &node_b_id)
    } else {
        (&node_b, &node_a, &node_b_id, &node_a_id)
    };
    let changed_local_before = changed.test_host_candidates();
    let unchanged_local_before = unchanged.test_host_candidates();
    let unchanged_advertised_before = unchanged
        .status()
        .local_node
        .as_ref()
        .expect("unchanged node local state")
        .candidates
        .clone();
    let port = changed.net_listen_addr().port();
    let injected = format!("127.0.0.2:{port}");
    assert!(
        changed_local_before
            .iter()
            .chain(unchanged_local_before.iter())
            .all(|candidate| candidate.addr != injected),
        "host candidate baseline already contains {injected}"
    );
    let mut injected_list = changed_local_before.clone();
    injected_list.push(CandidateAddr {
        kind: CandidateKind::Host,
        addr: injected.clone(),
    });
    while events_a_rx.try_recv().is_ok() {}
    while events_b_rx.try_recv().is_ok() {}
    changed.set_test_host_candidates(Some(injected_list));

    // The changed node's periodic `refresh_host_candidates` tick notices the
    // new provider list, notifies its peer task, and advertises the candidate
    // through `peer.address_update`.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let mut local_refreshed = false;
    let mut advertised = false;
    while tokio::time::Instant::now() < deadline {
        local_refreshed |= changed
            .test_host_candidates()
            .iter()
            .any(|candidate| candidate.addr == injected);
        advertised = changed
            .status()
            .local_node
            .as_ref()
            .is_some_and(|local| local.candidates.iter().any(|c| c.addr == injected));
        if local_refreshed && advertised {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        local_refreshed,
        "changed node's candidate provider did not observe {injected}"
    );
    assert!(
        advertised,
        "changed node did not advertise {injected} through peer.address_update"
    );

    // The unchanged peer must learn the new candidate through signaling only;
    // its own provider and advertised local candidates stay at the OS baseline.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let mut saw_candidate = false;
    while tokio::time::Instant::now() < deadline {
        let status = unchanged.status();
        if let Some(node) = status.nodes.iter().find(|node| &node.node_id == changed_id)
            && node
                .candidates
                .iter()
                .any(|candidate| candidate.addr == injected)
        {
            saw_candidate = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_candidate,
        "unchanged peer {unchanged_id} did not receive {injected} for {changed_id} via signaling"
    );
    assert_eq!(
        unchanged.test_host_candidates(),
        unchanged_local_before,
        "unchanged peer's local candidate provider must keep its OS interface baseline"
    );
    let unchanged_advertised_after = unchanged
        .status()
        .local_node
        .as_ref()
        .expect("unchanged node local state")
        .candidates
        .clone();
    assert_eq!(
        unchanged_advertised_after, unchanged_advertised_before,
        "unchanged peer must not advertise a changed local candidate list"
    );
    assert!(
        unchanged_advertised_after
            .iter()
            .all(|candidate| candidate.addr != injected),
        "unchanged peer must not contain {injected} as a local candidate"
    );

    // Only the changed (initiator) side's candidates changed; the accepting
    // peer never saw a local candidate change. Both peers must still complete
    // a make-before-break renegotiation and stay on the direct path without
    // falling back to the relay.
    let renegotiate_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut renegotiated_a = false;
    let mut renegotiated_b = false;
    let mut fell_back_to_relay = false;
    while tokio::time::Instant::now() < renegotiate_deadline && !(renegotiated_a && renegotiated_b)
    {
        record_path_events(
            &mut events_a_rx,
            &node_b_id,
            &mut renegotiated_a,
            &mut fell_back_to_relay,
        );
        record_path_events(
            &mut events_b_rx,
            &node_a_id,
            &mut renegotiated_b,
            &mut fell_back_to_relay,
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    record_path_events(
        &mut events_a_rx,
        &node_b_id,
        &mut renegotiated_a,
        &mut fell_back_to_relay,
    );
    record_path_events(
        &mut events_b_rx,
        &node_a_id,
        &mut renegotiated_b,
        &mut fell_back_to_relay,
    );
    assert!(
        renegotiated_a && renegotiated_b,
        "single-sided candidate change did not renegotiate on both peers \
         (a={renegotiated_a}, b={renegotiated_b})"
    );
    assert!(
        !fell_back_to_relay,
        "one-sided renegotiation unexpectedly fell back to the relay"
    );
    assert_eq!(
        node_a
            .status()
            .peers
            .into_iter()
            .find(|peer| peer.node_id == node_b_id)
            .map(|peer| peer.path),
        Some(PathKind::Direct)
    );
    assert_eq!(
        node_b
            .status()
            .peers
            .into_iter()
            .find(|peer| peer.node_id == node_a_id)
            .map(|peer| peer.path),
        Some(PathKind::Direct)
    );

    // Data continues over the renegotiated direct link.
    let request = icmp_echo_request(vip_b, vip_a, 0x4242, 8);
    node_b.inject_packet(vip_a, request).unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(5), packets_b_rx.recv())
        .await
        .expect("timed out waiting for ICMP reply after renegotiation")
        .expect("packet channel closed");
    let (from, packet) = reply;
    assert_eq!(from, node_a_id);
    assert_eq!(
        packet[20], 0,
        "expected ICMP echo reply after renegotiation"
    );
    assert_eq!(&packet[26..28], &8_u16.to_be_bytes());
    assert!(packet.ends_with(b"skein-tun-real-ping"));
    changed.set_test_host_candidates(None);

    node_b.shutdown().await;
    node_a.shutdown().await;

    // Interface and route cleanup.
    let link_after = ip_command(&["link", "show", "dev", &interface_name]);
    assert!(
        !link_after.status.success(),
        "TUN interface remained after shutdown"
    );
    let route_after = ip_command(&["route", "show", "exact", &cidr]);
    assert!(
        String::from_utf8_lossy(&route_after.stdout)
            .trim()
            .is_empty(),
        "virtual subnet route remained after shutdown"
    );
    assert_eq!(
        ip_command(&["route", "show", "default"]).stdout,
        default_route_before,
        "default route changed after shutdown"
    );
    server.shutdown().await;
}

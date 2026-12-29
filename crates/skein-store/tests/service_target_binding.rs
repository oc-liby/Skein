use chrono::Utc;
use skein_core::HealthRepository;
use skein_store::{CURRENT_SCHEMA_VERSION, SqliteStore};
use skein_types::{
    ForwardId, ForwardProtocol, ForwardSpec, ForwardStatus, NetworkId, NodeId, ServiceId,
    ServiceSpec, ServiceTargetBinding, TargetPolicy,
};

#[test]
fn persists_service_and_forward_target_binding_snapshots() {
    let store = SqliteStore::open_in_memory().unwrap();
    assert_eq!(store.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
    assert_eq!(CURRENT_SCHEMA_VERSION, 11);

    let now = Utc::now();
    let network_id = NetworkId::parse("net_00000000000000000000000000000001").unwrap();
    let node_id = NodeId::parse("node_00000000000000000000000000000001").unwrap();
    let loopback = ServiceTargetBinding::LoopbackProxy {
        loopback_port: 8080,
    };
    let service = ServiceSpec {
        id: ServiceId::new(),
        network_id: network_id.clone(),
        name: "loopback-web".to_owned(),
        node_id: node_id.clone(),
        protocol: ForwardProtocol::Tcp,
        remote_virtual_ip: "10.88.0.2".to_owned(),
        remote_port: 8080,
        policy: TargetPolicy::default(),
        target_binding: loopback.clone(),
        revision: 1,
        created_at: now,
        updated_at: now,
    };
    let (created, event) = store.insert_service(&service, None).unwrap();
    assert_eq!(created.target_binding, loopback);
    assert_eq!(event.topic, "service.created");
    assert_eq!(
        store.get_service(&created.id).unwrap().target_binding,
        loopback
    );

    let forward = ForwardSpec {
        id: ForwardId::new(),
        name: "loopback-forward".to_owned(),
        network_id,
        service_id: created.id.clone(),
        node_id,
        protocol: ForwardProtocol::Tcp,
        bind_address: "127.0.0.1".to_owned(),
        local_port: 18080,
        remote_virtual_ip: "10.88.0.2".to_owned(),
        remote_port: 8080,
        target_binding: loopback.clone(),
        enabled: false,
        status: ForwardStatus::Stopped,
        max_connections: 128,
        idle_timeout_ms: 300_000,
        allow_non_loopback: false,
        last_error: None,
        revision: 1,
        created_at: now,
        updated_at: now,
    };
    let (forward_created, forward_event) = store.insert_forward(&forward, None).unwrap();
    assert_eq!(forward_created.target_binding, loopback);
    assert_eq!(forward_event.topic, "forward.created");
    assert_eq!(
        store
            .get_forward(&forward_created.id)
            .unwrap()
            .target_binding,
        loopback
    );

    let mut updated_service = created;
    updated_service.target_binding = ServiceTargetBinding::VirtualIp;
    updated_service.updated_at = Utc::now();
    let (service_updated, _) = store.update_service(&updated_service, 1, None).unwrap();
    assert_eq!(service_updated.revision, 2);
    assert_eq!(
        service_updated.target_binding,
        ServiceTargetBinding::VirtualIp
    );

    let mut updated_forward = forward_created;
    updated_forward.target_binding = ServiceTargetBinding::VirtualIp;
    updated_forward.updated_at = Utc::now();
    let (forward_updated, _) = store.update_forward(&updated_forward, 1, None).unwrap();
    assert_eq!(forward_updated.revision, 2);
    assert_eq!(
        forward_updated.target_binding,
        ServiceTargetBinding::VirtualIp
    );
}

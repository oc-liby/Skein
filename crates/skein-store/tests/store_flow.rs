//! Store + core integration tests against real SQLite files.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use skein_core::credentials::CredentialVault;
use skein_core::{AuditEntry, AuditOutcome, AuditRepository, EventPublisher};
use skein_core::{
    GroupService, HealthRepository, HostService, MutationContext, MutationMeta, NoopEventPublisher,
    OperationRepository,
};
use skein_store::{CURRENT_SCHEMA_VERSION, SqliteStore, StoredSession};
use skein_types::{
    AuditQuery, CredentialKind, CredentialMetadata, CredentialRef, CredentialStatus, DeleteResult,
    ErrorCode, EventEnvelope, ForwardProtocol, GroupCreate, GroupUpdate, HostCreate, HostId,
    HostKeyPolicy, HostListQuery, HostPatch, HostUpdate, LoopbackServiceProxy, Operation,
    OperationId, OperationListQuery, OperationStatus, RequestId, SessionId, SettingsSetParams,
    SkeinError, SkeinResult, SshAlgorithmPreferences, VaultBackend,
};
use tempfile::tempdir;

#[derive(Default)]
struct RecordingPublisher {
    events: Mutex<Vec<EventEnvelope>>,
}

impl EventPublisher for RecordingPublisher {
    fn publish(&self, event: EventEnvelope) {
        self.events.lock().unwrap().push(event);
    }
}

impl RecordingPublisher {
    fn topics(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|event| event.topic.clone())
            .collect()
    }

    fn len(&self) -> usize {
        self.events.lock().unwrap().len()
    }
}

struct AllowTestCredentialVault;

impl CredentialVault for AllowTestCredentialVault {
    fn status(&self) -> CredentialStatus {
        CredentialStatus {
            backend: VaultBackend::EncryptedFile,
            available: true,
            description: "test".to_owned(),
            kek_rotated_at: None,
        }
    }

    fn list_metadata(&self) -> SkeinResult<Vec<CredentialMetadata>> {
        Ok(Vec::new())
    }

    fn metadata(&self, id: &CredentialRef) -> SkeinResult<CredentialMetadata> {
        let now = chrono::Utc::now();
        Ok(CredentialMetadata {
            id: id.clone(),
            kind: CredentialKind::SshPassword,
            label: "test credential".to_owned(),
            fingerprint: None,
            created_at: now,
            updated_at: now,
        })
    }

    fn inspect_secret(&self, _kind: CredentialKind, _secret: &[u8]) -> SkeinResult<Option<String>> {
        Ok(None)
    }

    fn preview_metadata(
        &self,
        kind: CredentialKind,
        label: &str,
        _secret: &[u8],
    ) -> SkeinResult<CredentialMetadata> {
        let now = chrono::Utc::now();
        Ok(CredentialMetadata {
            id: CredentialRef::new(),
            kind,
            label: label.to_owned(),
            fingerprint: None,
            created_at: now,
            updated_at: now,
        })
    }

    fn store_secret(
        &self,
        _kind: CredentialKind,
        _label: &str,
        _secret: &[u8],
    ) -> SkeinResult<CredentialMetadata> {
        Err(SkeinError::unavailable("test vault is read-only"))
    }

    fn update_label(&self, id: &CredentialRef, _label: &str) -> SkeinResult<CredentialMetadata> {
        self.metadata(id)
    }

    fn with_secret(
        &self,
        _id: &CredentialRef,
        _use_secret: &mut dyn FnMut(&[u8]) -> SkeinResult<()>,
    ) -> SkeinResult<()> {
        Err(SkeinError::unavailable("test vault holds no secrets"))
    }

    fn delete(&self, _id: &CredentialRef) -> SkeinResult<()> {
        Ok(())
    }
}

fn context(
    method: &str,
    params: &Value,
    dry_run: bool,
    idempotency_key: Option<&str>,
) -> MutationContext {
    MutationContext::new(
        RequestId::new(),
        "test-suite",
        dry_run,
        idempotency_key.map(str::to_owned),
        skein_core::request_hash(method, params),
    )
}

fn host_create(name: &str, hostname: &str) -> HostCreate {
    HostCreate {
        name: name.to_owned(),
        hostname: hostname.to_owned(),
        port: 22,
        username: "deploy".to_owned(),
        description: None,
        group_id: None,
        tags: Vec::new(),
        credential_ref: None,
        network_node_id: None,
        proxy_url: None,
        proxy_credential_ref: None,
        jump_host_ids: Vec::new(),
        connect_timeout_ms: 10_000,
        keepalive_interval_s: 30,
        keepalive_max_misses: 3,
        encoding: "utf-8".to_owned(),
        host_key_policy: HostKeyPolicy::AcceptNew,
        known_hosts_path: None,
        host_key_pin: None,
        ssh_algorithms: SshAlgorithmPreferences::default(),
        reconnect_enabled: true,
        reconnect_max_attempts: 5,
        reconnect_initial_delay_ms: 500,
        reconnect_max_delay_ms: 30_000,
    }
}

#[test]
fn full_host_and_group_flow_persists_and_syncs_events() {
    let dir = tempdir().unwrap();
    let database_path = dir.path().join("skein.db");
    let store = Arc::new(SqliteStore::open(&database_path).unwrap());
    let events = Arc::new(RecordingPublisher::default());
    let host_service = HostService::new(
        store.clone(),
        store.clone(),
        events.clone(),
        Arc::new(AllowTestCredentialVault),
    );
    let group_service = GroupService::new(store.clone(), events.clone());

    assert_eq!(store.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
    let group_params = json!({"name": "Edge", "description": "edge hosts", "sort_order": 10});
    let group = group_service
        .create(
            GroupCreate {
                name: "Edge".to_owned(),
                description: Some("edge hosts".to_owned()),
                sort_order: Some(10),
            },
            &context("group.create", &group_params, false, Some("grp-create-1")),
        )
        .unwrap()
        .value;
    assert_eq!(group.host_count, 0);
    assert_eq!(events.topics(), vec!["group.created"]);

    let mut first = host_create("Prod Web", "10.0.0.10");
    first.group_id = Some(group.id.clone());
    first.tags = vec!["prod".to_owned(), "web".to_owned()];
    first.description = Some("public frontend".to_owned());
    first.credential_ref =
        Some(CredentialRef::parse("cred_0193c5e0d4b27f3a8b1c5e9f6a2d4b70").unwrap());
    let first_params = serde_json::to_value(&first).unwrap();
    let created = host_service
        .create(
            first.clone(),
            &context("host.create", &first_params, false, Some("host-create-1")),
        )
        .unwrap()
        .value;
    assert_eq!(created.name, "Prod Web");
    assert_eq!(
        created.group.as_ref().map(|g| g.name.as_str()),
        Some("Edge")
    );
    assert_eq!(created.tags, vec!["prod", "web"]);
    assert_eq!(created.revision, 1);
    assert!(created.credential_ref.is_some());
    assert_eq!(
        events.topics(),
        vec!["group.created", "host.created"],
        "create must publish exactly one realtime event"
    );

    let mut second = host_create("Staging DB", "db.staging.internal");
    second.tags = vec!["staging".to_owned()];
    second.description = Some("100% backup target_ready".to_owned());
    let second_params = serde_json::to_value(&second).unwrap();
    let created_second = host_service
        .create(second, &context("host.create", &second_params, false, None))
        .unwrap()
        .value;

    let all = host_service.list(HostListQuery::default()).unwrap();
    assert_eq!(all.total, 2);
    assert_eq!(
        all.items
            .iter()
            .map(|host| host.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Prod Web", "Staging DB"]
    );

    let by_tag = host_service
        .list(HostListQuery {
            search: Some("web".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_tag.total, 1);
    assert_eq!(by_tag.items[0].id, created.id);

    let by_group_name = host_service
        .list(HostListQuery {
            search: Some("edge".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_group_name.total, 1);

    let by_wildcard = host_service
        .list(HostListQuery {
            search: Some("100%".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_wildcard.total, 1);
    assert_eq!(by_wildcard.items[0].id, created_second.id);

    let by_underscore = host_service
        .list(HostListQuery {
            search: Some("target_ready".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_underscore.total, 1);

    let filtered = host_service
        .list(HostListQuery {
            group_id: Some(group.id.clone()),
            tags: vec!["PROD".to_owned()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(filtered.total, 1);
    assert_eq!(filtered.items[0].id, created.id);

    // Idempotent create replay returns the same host and does not emit another event.
    let event_count = events.len();
    let replay = host_service
        .create(
            first.clone(),
            &context("host.create", &first_params, false, Some("host-create-1")),
        )
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.value.id, created.id);
    assert_eq!(events.len(), event_count);

    // Same key with different parameters is rejected as a conflict.
    let mut changed = first.clone();
    changed.name = "Different".to_owned();
    let changed_params = serde_json::to_value(&changed).unwrap();
    let conflict = host_service
        .create(
            changed,
            &context("host.create", &changed_params, false, Some("host-create-1")),
        )
        .unwrap_err();
    assert_eq!(conflict.code, ErrorCode::IdempotencyConflict);

    // Dry-run does not persist and does not consume an idempotency key.
    let dry_count = host_service.list(HostListQuery::default()).unwrap().total;
    let dry_ctx = context(
        "host.create",
        &serde_json::to_value(host_create("Dry Run", "dry.example")).unwrap(),
        true,
        Some("dry-key"),
    );
    let preview = host_service
        .create(host_create("Dry Run", "dry.example"), &dry_ctx)
        .unwrap();
    assert!(!preview.replayed);
    assert_eq!(
        host_service.list(HostListQuery::default()).unwrap().total,
        dry_count
    );

    // Update with optimistic concurrency and null-clearing patch semantics.
    let patch_params = json!({
        "id": created.id,
        "expected_revision": 1,
        "patch": {
            "name": "Prod Web v2",
            "port": 2222,
            "description": null,
            "group_id": null,
            "tags": ["prod", "v2"]
        }
    });
    let update = HostUpdate {
        id: created.id.clone(),
        expected_revision: 1,
        patch: HostPatch {
            name: Some("Prod Web v2".to_owned()),
            port: Some(2222),
            description: Some(None),
            group_id: Some(None),
            tags: Some(vec!["prod".to_owned(), "v2".to_owned()]),
            ..Default::default()
        },
    };
    let update_ctx = context("host.update", &patch_params, false, Some("host-update-1"));
    let updated = host_service.update(update.clone(), &update_ctx).unwrap();
    assert_eq!(updated.value.revision, 2);
    assert_eq!(updated.value.name, "Prod Web v2");
    assert_eq!(updated.value.port, 2222);
    assert!(updated.value.description.is_none());
    assert!(updated.value.group.is_none());
    assert_eq!(updated.value.tags, vec!["prod", "v2"]);

    let update_events = events.len();
    let replay_update = host_service
        .update(
            update.clone(),
            &context("host.update", &patch_params, false, Some("host-update-1")),
        )
        .unwrap();
    assert!(replay_update.replayed);
    assert_eq!(replay_update.value.revision, 2);
    assert_eq!(events.len(), update_events);

    // Stale revision with a new key must fail with conflict.
    let mut stale_patch = update.patch.clone();
    stale_patch.name = Some("Stale".to_owned());
    let stale_params = json!({
        "id": created.id,
        "expected_revision": 1,
        "patch": {"name": "Stale"}
    });
    let stale_error = host_service
        .update(
            HostUpdate {
                id: created.id.clone(),
                expected_revision: 1,
                patch: stale_patch,
            },
            &context("host.update", &stale_params, false, None),
        )
        .unwrap_err();
    assert_eq!(stale_error.code, ErrorCode::Conflict);

    // Dry-run update previews revision+1 without changing stored state.
    let dry_update_params = json!({
        "id": created.id,
        "expected_revision": 2,
        "patch": {"encoding": "gbk"}
    });
    let dry_update = host_service
        .update(
            HostUpdate {
                id: created.id.clone(),
                expected_revision: 2,
                patch: HostPatch {
                    encoding: Some("gbk".to_owned()),
                    ..Default::default()
                },
            },
            &context("host.update", &dry_update_params, true, None),
        )
        .unwrap();
    assert_eq!(dry_update.value.revision, 3);
    assert_eq!(dry_update.value.encoding, "gbk");
    assert_eq!(host_service.get(&created.id).unwrap().encoding, "utf-8");

    // Group update uses the same group name uniqueness and revision checks.
    let group_patch_params = json!({
        "id": group.id,
        "expected_revision": 1,
        "patch": {"name": "Edge v2", "description": null}
    });
    let updated_group = group_service
        .update(
            GroupUpdate {
                id: group.id.clone(),
                expected_revision: 1,
                patch: skein_types::GroupPatch {
                    name: Some("Edge v2".to_owned()),
                    description: Some(None),
                    sort_order: None,
                },
            },
            &context("group.update", &group_patch_params, false, None),
        )
        .unwrap()
        .value;
    assert_eq!(updated_group.name, "Edge v2");
    assert!(updated_group.description.is_none());

    // Delete the group: assigned hosts become ungrouped.
    let ungroup_host = host_service
        .update(
            HostUpdate {
                id: created_second.id.clone(),
                expected_revision: 1,
                patch: HostPatch {
                    group_id: Some(Some(group.id.clone())),
                    ..Default::default()
                },
            },
            &context(
                "host.update",
                &json!({"id": created_second.id, "expected_revision": 1, "patch": {"group_id": group.id}}),
                false,
                None,
            ),
        )
        .unwrap()
        .value;
    assert_eq!(
        ungroup_host.group.as_ref().map(|g| g.name.as_str()),
        Some("Edge v2")
    );
    let group_delete_params = json!({"id": group.id});
    let deleted_group = group_service
        .delete(
            group.id.clone(),
            Some(2),
            &context("group.delete", &group_delete_params, false, None),
        )
        .unwrap();
    assert!(deleted_group.value.deleted);
    assert!(
        host_service
            .get(&created_second.id)
            .unwrap()
            .group
            .is_none()
    );
    let last_group_event = events.events.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last_group_event.topic, "group.deleted");
    assert_eq!(last_group_event.payload["ungrouped_hosts"], 1);

    // Delete host idempotency replay works even after the host is gone.
    let delete_params = json!({"id": created.id});
    let delete_ctx = context("host.delete", &delete_params, false, Some("host-delete-1"));
    let deleted = host_service
        .delete(created.id.clone(), Some(2), &delete_ctx)
        .unwrap();
    let expected_delete: DeleteResult = deleted.value.clone();
    assert!(expected_delete.deleted);
    let replay_delete = host_service
        .delete(
            created.id.clone(),
            Some(2),
            &context("host.delete", &delete_params, false, Some("host-delete-1")),
        )
        .unwrap();
    assert!(replay_delete.replayed);
    assert_eq!(replay_delete.value, expected_delete);

    let not_found = host_service
        .delete(
            created.id.clone(),
            None,
            &context("host.delete", &delete_params, false, None),
        )
        .unwrap_err();
    assert_eq!(not_found.code, ErrorCode::NotFound);

    // Reopen the on-disk database: the surviving host and audit rows persist.
    drop(host_service);
    drop(group_service);
    let remaining_id = created_second.id.clone();
    drop(store);
    let reopened = Arc::new(SqliteStore::open(&database_path).unwrap());
    let reopened_events = Arc::new(NoopEventPublisher);
    let reopened_hosts = HostService::new(
        reopened.clone(),
        reopened.clone(),
        reopened_events,
        Arc::new(AllowTestCredentialVault),
    );
    let survivor = reopened_hosts.get(&remaining_id).unwrap();
    assert_eq!(survivor.name, "Staging DB");
    assert!(reopened_hosts.get(&HostId::new()).is_err());

    let audit = skein_core::AuditEntry::new("test-suite", "system.noop");
    reopened.record_audit(audit).unwrap();
    let count = reopened.count_audit_entries().unwrap();
    assert!(
        count >= 3,
        "mutation audit rows should persist with the database"
    );
    let _ = AuditOutcome::Replayed; // documents the audit vocabulary used by daemon replays
}

#[test]
fn operations_and_event_log_are_durable() {
    let store = Arc::new(SqliteStore::open_in_memory().unwrap());

    let queued = Operation {
        id: OperationId::new(),
        kind: "host.test_connection".to_owned(),
        status: OperationStatus::Queued,
        resource_id: Some(HostId::new().to_string()),
        progress: Some(0.0),
        message: None,
        result: None,
        error: None,
        request_id: Some(RequestId::new()),
        created_at: chrono::Utc::now(),
        started_at: None,
        finished_at: None,
    };
    store.create_operation(queued.clone()).unwrap();
    assert_eq!(
        store.get_operation(&queued.id).unwrap().status,
        OperationStatus::Queued
    );

    let mut running = queued.clone();
    running.status = OperationStatus::Running;
    running.started_at = Some(chrono::Utc::now());
    store.update_operation(&running).unwrap();

    let mut completed = running;
    completed.status = OperationStatus::Succeeded;
    completed.finished_at = Some(chrono::Utc::now());
    completed.result = Some(json!({"reachable": true, "latency_ms": 12}));
    store.update_operation(&completed).unwrap();

    let listed = store
        .list_operations(&OperationListQuery {
            status: Some(OperationStatus::Succeeded),
            limit: 10,
            offset: 0,
        })
        .unwrap();
    assert_eq!(listed.total, 1);
    assert_eq!(listed.items[0].id, completed.id);

    let second = Operation {
        id: OperationId::new(),
        kind: "host.test_connection".to_owned(),
        status: OperationStatus::Running,
        resource_id: None,
        progress: None,
        message: None,
        result: None,
        error: None,
        request_id: None,
        created_at: chrono::Utc::now(),
        started_at: Some(chrono::Utc::now()),
        finished_at: None,
    };
    store.create_operation(second.clone()).unwrap();
    assert_eq!(store.count_running_operations().unwrap(), 1);
    assert_eq!(store.mark_interrupted_operations().unwrap(), 1);
    assert_eq!(
        store.get_operation(&second.id).unwrap().status,
        OperationStatus::Interrupted
    );

    let first_event = store
        .append_event(
            "operation.completed",
            Some(completed.id.as_ref()),
            completed.request_id.as_ref(),
            json!({"status": "succeeded"}),
        )
        .unwrap();
    let second_event = store
        .append_event(
            "operation.cancelled",
            None,
            None,
            json!({"status": "cancelled"}),
        )
        .unwrap();
    assert_eq!(first_event.seq + 1, second_event.seq);
    assert_eq!(store.event_seq().unwrap(), second_event.seq);
}

#[test]
fn audit_queries_are_filtered_and_details_are_redacted() {
    let store = SqliteStore::open_in_memory().unwrap();
    let mut entry = AuditEntry::new("test-client", "host.create");
    entry.request_id = Some(RequestId::new());
    entry.resource_type = Some("host".to_owned());
    entry.resource_id = Some(HostId::new().to_string());
    entry.details = Some(json!({
        "password": "hunter2",
        "nested": { "api_token": "tok" },
        "credential_ref": "cred_abc",
    }));
    store.record_audit(entry).unwrap();

    let mut failure = AuditEntry::new("other-client", "settings.set");
    failure.outcome = AuditOutcome::Failure;
    failure.error_code = Some(ErrorCode::ValidationFailed);
    store.record_audit(failure).unwrap();

    let query = AuditQuery {
        method: Some("host.create".to_owned()),
        ..AuditQuery::default()
    };
    let list = store.list_audit(&query).unwrap();
    assert_eq!(list.total, 1);
    let details = list.items[0].details.as_ref().unwrap();
    assert_eq!(details["password"], "[REDACTED]");
    assert_eq!(details["nested"]["api_token"], "[REDACTED]");
    assert_eq!(details["credential_ref"], "cred_abc");
    assert!(!serde_json::to_string(&list).unwrap().contains("hunter2"));

    let failures = AuditQuery {
        outcome: Some(AuditOutcome::Failure),
        ..AuditQuery::default()
    };
    let failed = store.list_audit(&failures).unwrap();
    assert_eq!(failed.total, 1);
    assert_eq!(failed.items[0].actor, "other-client");
}

#[test]
fn settings_persist_and_event_retention_reports_replay_gaps() {
    let store = SqliteStore::open_in_memory().unwrap();
    let meta = MutationMeta {
        method: "settings.set".to_owned(),
        request_id: RequestId::new(),
        actor: "test-client".to_owned(),
        idempotency_key: None,
        request_hash: "hash".to_owned(),
        at: chrono::Utc::now(),
    };
    let outcome = store
        .set_setting(
            "settings.set",
            &SettingsSetParams {
                key: "events.retention_max_rows".to_owned(),
                value: json!(100),
            },
            &meta,
        )
        .unwrap();
    assert_eq!(outcome.value.value, json!(100));
    let item = store.get_setting_item("events.retention_max_rows").unwrap();
    assert!(!item.is_default);
    assert_eq!(item.value, json!(100));

    for index in 0..120 {
        store
            .append_event("test.event", None, None, json!({ "index": index }))
            .unwrap();
    }
    let deleted = store.prune_events().unwrap();
    assert!(deleted >= 20);
    let (latest, oldest, retained) = store.event_bounds().unwrap();
    assert!(retained <= 100);
    assert_eq!(latest, 121);
    let oldest = oldest.unwrap();
    assert!(oldest > 1);

    let gap = store.replay_events(0, &[], Some(10)).unwrap();
    assert!(gap.resync_required);
    assert_eq!(gap.oldest_available_seq, Some(oldest));

    let page = store.replay_events(oldest - 1, &[], Some(10)).unwrap();
    assert!(!page.resync_required);
    assert_eq!(page.events.len(), 10);
    assert!(page.has_more);
    assert_eq!(page.events[0].seq, oldest);
    assert_eq!(page.next_after_seq, page.events[9].seq);
}

#[test]
fn network_failover_endpoints_persist_across_reopen() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("skein.db");
    let store = SqliteStore::open(&path).unwrap();
    let config = skein_store::StoredNetworkConfig {
        network_id: skein_types::NetworkId::new(),
        node_name: "node-failover".to_owned(),
        coordination_url: "quic://coord-a.example.com:7443".to_owned(),
        relay_url: Some("quic://relay-a.example.com:7444".to_owned()),
        failover_coordination_urls: vec!["quic://coord-b.example.com:7443".to_owned()],
        failover_relay_urls: vec!["quic://relay-b.example.com:7444".to_owned()],
        service_proxies: vec![LoopbackServiceProxy {
            protocol: ForwardProtocol::Tcp,
            virtual_port: 8080,
            loopback_port: 3000,
            enabled: true,
        }],
        ca_file: None,
        ca_cert_pem: None,
        interface_name: None,
        listen_port: None,
        direct_mode: skein_types::DirectMode::Auto,
        enable_tun: true,
        auto_connect: false,
        updated_at: chrono::Utc::now(),
    };
    store.save_network_config(&config).unwrap();
    drop(store);

    let reopened = SqliteStore::open(&path).unwrap();
    let loaded = reopened.load_network_config().unwrap().unwrap();
    assert_eq!(loaded.coordination_url, config.coordination_url);
    assert_eq!(
        loaded.failover_coordination_urls,
        config.failover_coordination_urls
    );
    assert_eq!(loaded.failover_relay_urls, config.failover_relay_urls);
    assert_eq!(loaded.service_proxies, config.service_proxies);
    assert_eq!(reopened.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
}

#[test]
fn session_checkpoints_persist_resize_and_cascade_with_host_delete() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("skein.db");
    let store = Arc::new(SqliteStore::open(&path).unwrap());
    let events = Arc::new(RecordingPublisher::default());
    let host_service = HostService::new(
        store.clone(),
        store.clone(),
        events,
        Arc::new(AllowTestCredentialVault),
    );
    let host = host_service
        .create(
            host_create("Checkpoint host", "10.0.0.20"),
            &context(
                "host.create",
                &json!({"name": "Checkpoint host"}),
                false,
                None,
            ),
        )
        .unwrap()
        .value;
    let now = chrono::Utc::now();
    let checkpoint = StoredSession {
        id: SessionId::new(),
        host_id: host.id.clone(),
        term: "xterm-256color".to_owned(),
        cols: 100,
        rows: 30,
        pixel_width: 0,
        pixel_height: 0,
        encoding: "utf-8".to_owned(),
        output_buffer_bytes: 262_144,
        created_at: now,
        updated_at: now,
    };
    store.upsert_session_checkpoint(&checkpoint).unwrap();
    drop(store);

    let reopened = Arc::new(SqliteStore::open(&path).unwrap());
    let checkpoints = reopened.list_session_checkpoints().unwrap();
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0].id, checkpoint.id);
    assert_eq!(checkpoints[0].cols, 100);
    assert_eq!(checkpoints[0].rows, 30);

    reopened
        .update_session_checkpoint_size(&checkpoint.id, 132, 43, 0, 0)
        .unwrap();
    let resized = reopened.list_session_checkpoints().unwrap();
    assert_eq!(resized[0].cols, 132);
    assert_eq!(resized[0].rows, 43);

    let host_service = HostService::new(
        reopened.clone(),
        reopened.clone(),
        Arc::new(RecordingPublisher::default()),
        Arc::new(AllowTestCredentialVault),
    );
    host_service
        .delete(
            host.id.clone(),
            None,
            &context("host.delete", &json!({"id": host.id}), false, None),
        )
        .unwrap();
    assert!(reopened.list_session_checkpoints().unwrap().is_empty());
}

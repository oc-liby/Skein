//! Human-readable and JSON output rendering.

use serde::de::DeserializeOwned;
use serde_json::Value;
use skein_types::{
    AuditList, BatchResult, CredentialList, CredentialMetadata, CredentialStatus, DeleteResult,
    Diagnosis, ExecResult, ForwardList, ForwardStatusSnapshot, ForwardTrafficHistory, ForwardView,
    Group, GroupList, Health, Host, NetworkStatus, Operation, OperationList, Page, Response,
    ServiceList, ServiceSpec, ServiceTargetBinding, Session, SessionKind, SessionList,
    SessionReadResult, SessionSendResult, SettingItem, SettingsList, SftpEntryType, SftpListResult,
    SftpTransferResult, VersionInfo,
};

#[derive(Debug, Clone, Copy)]
pub enum OutputShape {
    Health,
    Version,
    Host,
    HostPage,
    Group,
    GroupList,
    Operation,
    OperationList,
    NetworkStatus,
    Delete,
    Batch,
    Credential,
    CredentialList,
    CredentialStatus,
    Service,
    ServiceList,
    Forward,
    ForwardList,
    ForwardStatus,
    ForwardHistory,
    Session,
    SessionList,
    SessionRead,
    SessionSend,
    ExecPreview,
    SftpList,
    Setting,
    SettingsList,
    AuditList,
    Diagnosis,
    Pretty,
}

pub fn print_json<T: serde::Serialize>(value: &T) {
    match serde_json::to_string_pretty(value) {
        Ok(text) => println!("{text}"),
        Err(error) => eprintln!("failed to serialize output as JSON: {error}"),
    }
}

pub fn render_response(response: &Response, shape: OutputShape, json: bool) -> i32 {
    if json {
        print_json(response);
    } else if response.ok {
        render_human(response.result.as_ref(), shape);
    } else if let Some(error) = &response.error {
        eprintln!("error[{}]: {}", error.code, error.message);
    } else {
        eprintln!("error[internal]: daemon returned an empty failure response");
    }
    if response.ok {
        0
    } else {
        response
            .error
            .as_ref()
            .map(|error| error.code.exit_code())
            .unwrap_or(1)
    }
}

fn parse<T: DeserializeOwned>(value: Option<&Value>) -> Option<T> {
    value
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
}

fn render_human(result: Option<&Value>, shape: OutputShape) {
    let Some(value) = result else {
        println!("OK");
        return;
    };
    match shape {
        OutputShape::Health => match parse::<Health>(Some(value)) {
            Some(health) => {
                if let Some(endpoint) = value.get("endpoint").and_then(Value::as_str) {
                    println!("Endpoint: {endpoint}");
                }
                println!(
                    "Skein daemon: {} (version {}, API {}, protocol v{})",
                    health.status, health.version, health.api_version, health.protocol_version
                );
                println!(
                    "PID: {}  uptime: {}s  connections: {}  running operations: {}",
                    health.pid,
                    health.uptime_s,
                    health.active_connections,
                    health.running_operations
                );
                println!(
                    "Storage: {} (schema v{})  latest event seq: {}",
                    if health.storage.ok { "ok" } else { "degraded" },
                    health.storage.schema_version,
                    health.event_seq
                );
                println!("Capabilities: {}", health.capabilities.join(", "));
                if let Some(metrics) = &health.metrics_listen {
                    println!("Local metrics: http://{metrics}/metrics");
                }
            }
            None => print_pretty_value(value),
        },
        OutputShape::Version => match parse::<VersionInfo>(Some(value)) {
            Some(info) => {
                println!("Product: {} {}", info.product, info.version);
                println!("API: {}", info.api_version);
                println!(
                    "IPC protocol: [{}..={}]  agent protocol: [{}..={}]",
                    info.ipc_protocol_min,
                    info.ipc_protocol_max,
                    info.agent_protocol_min,
                    info.agent_protocol_max
                );
                println!("Methods: {}", info.methods.join(", "));
                println!("Features: {}", info.features.join(", "));
            }
            None => print_pretty_value(value),
        },
        OutputShape::Host => match parse::<Host>(Some(value)) {
            Some(host) => print_host(&host),
            None => print_pretty_value(value),
        },
        OutputShape::HostPage => match parse::<Page<Host>>(Some(value)) {
            Some(page) => {
                if page.items.is_empty() {
                    println!("No hosts.");
                    return;
                }
                println!(
                    "{:<38} {:<22} {:<28} {:<8} {:<8} GROUP / TAGS",
                    "ID", "NAME", "TARGET", "REVISION", "PORT"
                );
                for host in &page.items {
                    let group = host
                        .group
                        .as_ref()
                        .map(|group| group.name.as_str())
                        .unwrap_or("-");
                    println!(
                        "{:<38} {:<22} {:<28} {:<8} {:<8} {} [{}]",
                        host.id,
                        truncate(&host.name, 22),
                        truncate(&format!("{}@{}", host.username, host.hostname), 28),
                        host.revision,
                        host.port,
                        truncate(group, 18),
                        host.tags.join(",")
                    );
                }
                println!(
                    "Showing {} of {} (offset {})",
                    page.items.len(),
                    page.total,
                    page.offset
                );
            }
            None => print_pretty_value(value),
        },
        OutputShape::Group => match parse::<Group>(Some(value)) {
            Some(group) => print_group(&group),
            None => print_pretty_value(value),
        },
        OutputShape::GroupList => match parse::<GroupList>(Some(value)) {
            Some(list) => {
                if list.items.is_empty() {
                    println!("No groups.");
                    return;
                }
                println!(
                    "{:<38} {:<24} {:<8} {:<8} DESCRIPTION",
                    "ID", "NAME", "HOSTS", "ORDER"
                );
                for group in &list.items {
                    println!(
                        "{:<38} {:<24} {:<8} {:<8} {}",
                        group.id,
                        truncate(&group.name, 24),
                        group.host_count,
                        group.sort_order,
                        truncate(group.description.as_deref().unwrap_or("-"), 48)
                    );
                }
            }
            None => print_pretty_value(value),
        },
        OutputShape::Operation => match parse::<Operation>(Some(value)) {
            Some(operation) => print_operation(&operation),
            None => print_pretty_value(value),
        },
        OutputShape::OperationList => match parse::<OperationList>(Some(value)) {
            Some(list) => {
                if list.items.is_empty() {
                    println!("No operations.");
                    return;
                }
                println!(
                    "{:<38} {:<24} {:<12} MESSAGE",
                    "OPERATION ID", "KIND", "STATUS"
                );
                for operation in &list.items {
                    println!(
                        "{:<38} {:<24} {:<12} {}",
                        operation.id,
                        truncate(&operation.kind, 24),
                        operation.status.as_str(),
                        truncate(operation.message.as_deref().unwrap_or("-"), 48)
                    );
                }
                println!(
                    "Showing {} of {} (offset {})",
                    list.items.len(),
                    list.total,
                    list.offset
                );
            }
            None => print_pretty_value(value),
        },
        OutputShape::NetworkStatus => match parse::<NetworkStatus>(Some(value)) {
            Some(status) => print_network_status(&status),
            None => print_pretty_value(value),
        },
        OutputShape::Delete => match parse::<DeleteResult>(Some(value)) {
            Some(result) => {
                println!(
                    "{} {}",
                    if result.deleted {
                        "Deleted"
                    } else {
                        "Not deleted"
                    },
                    result.id
                );
            }
            None => print_pretty_value(value),
        },
        OutputShape::Batch => match parse::<BatchResult>(Some(value)) {
            Some(batch) => {
                for item in &batch.items {
                    if item.ok {
                        println!(
                            "[{}] ok {}",
                            item.index,
                            item.operation_id
                                .as_ref()
                                .map(|id| format!("operation={id}"))
                                .unwrap_or_else(|| "completed".to_owned())
                        );
                    } else if let Some(error) = &item.error {
                        println!("[{}] error[{}]: {}", item.index, error.code, error.message);
                    }
                }
                println!(
                    "Batch finished: {} succeeded, {} failed{}",
                    batch.succeeded,
                    batch.failed,
                    if batch.stopped_early {
                        " (stopped early)"
                    } else {
                        ""
                    }
                );
            }
            None => print_pretty_value(value),
        },
        OutputShape::Credential => match parse::<CredentialMetadata>(Some(value)) {
            Some(metadata) => print_credential(&metadata),
            None => print_pretty_value(value),
        },
        OutputShape::CredentialList => match parse::<CredentialList>(Some(value)) {
            Some(list) => {
                if list.items.is_empty() {
                    println!("No credentials.");
                    return;
                }
                println!("{:<38} {:<18} {:<24} FINGERPRINT", "ID", "KIND", "LABEL");
                for item in &list.items {
                    println!(
                        "{:<38} {:<18} {:<24} {}",
                        item.id,
                        item.kind.as_str(),
                        truncate(&item.label, 24),
                        item.fingerprint.as_deref().unwrap_or("-")
                    );
                }
            }
            None => print_pretty_value(value),
        },
        OutputShape::CredentialStatus => match parse::<CredentialStatus>(Some(value)) {
            Some(status) => {
                println!("Vault backend: {}", status.backend.as_str());
                println!("Available: {}", status.available);
                println!("Description: {}", status.description);
            }
            None => print_pretty_value(value),
        },
        OutputShape::Service => match parse::<ServiceSpec>(Some(value)) {
            Some(service) => print_service(&service),
            None => print_pretty_value(value),
        },
        OutputShape::ServiceList => match parse::<ServiceList>(Some(value)) {
            Some(list) => {
                if list.items.is_empty() {
                    println!("No services.");
                    return;
                }
                println!(
                    "{:<38} {:<22} {:<6} {:<40} {:<22} REV",
                    "SERVICE ID", "NAME", "PROTO", "TARGET", "NODE"
                );
                for service in &list.items {
                    println!(
                        "{:<38} {:<22} {:<6} {:<40} {:<22} {}",
                        service.id,
                        truncate(&service.name, 22),
                        service.protocol.as_str(),
                        truncate(
                            &format_target(
                                service.protocol.as_str(),
                                &service.remote_virtual_ip,
                                service.remote_port,
                                &service.target_binding,
                            ),
                            40
                        ),
                        truncate(service.node_id.as_str(), 22),
                        service.revision
                    );
                }
            }
            None => print_pretty_value(value),
        },
        OutputShape::Forward => match parse::<ForwardView>(Some(value)) {
            Some(view) => print_forward(&view),
            None => print_pretty_value(value),
        },
        OutputShape::ForwardList => match parse::<ForwardList>(Some(value)) {
            Some(list) => print_forward_table(&list.items, None),
            None => print_pretty_value(value),
        },
        OutputShape::ForwardStatus => match parse::<ForwardStatusSnapshot>(Some(value)) {
            Some(snapshot) => print_forward_table(&snapshot.items, Some(snapshot.seq)),
            None => print_pretty_value(value),
        },
        OutputShape::ForwardHistory => match parse::<ForwardTrafficHistory>(Some(value)) {
            Some(history) => print_forward_history(&history),
            None => print_pretty_value(value),
        },
        OutputShape::Session => match parse::<Session>(Some(value)) {
            Some(session) => print_session(&session),
            None => print_pretty_value(value),
        },
        OutputShape::SessionList => match parse::<SessionList>(Some(value)) {
            Some(list) => {
                if list.items.is_empty() {
                    println!("No active sessions.");
                    return;
                }
                println!(
                    "{:<38} {:<13} {:<24} {:<9} {:<17} TITLE",
                    "SESSION ID", "STATUS", "TARGET", "PTY", "OUTPUT"
                );
                for session in &list.items {
                    println!(
                        "{:<38} {:<13} {:<24} {:<9} {:<17} {}",
                        session.id,
                        session.status.as_str(),
                        truncate(&session_target(session), 24),
                        format!("{}x{}", session.cols, session.rows),
                        format!(
                            "{}/{}",
                            session.output_start_offset, session.output_end_offset
                        ),
                        truncate(&session.title, 32)
                    );
                }
            }
            None => print_pretty_value(value),
        },
        OutputShape::SessionRead => match parse::<SessionReadResult>(Some(value)) {
            Some(read) => {
                if !read.data.is_empty() {
                    print!("{}", read.data);
                }
                eprintln!("next_offset: {}", read.next_offset);
            }
            None => print_pretty_value(value),
        },
        OutputShape::SessionSend => match parse::<SessionSendResult>(Some(value)) {
            Some(result) => {
                println!(
                    "{} {} bytes to {}",
                    if result.sent {
                        "Sent"
                    } else {
                        "Dry run: would send"
                    },
                    result.bytes,
                    result.session_id
                );
            }
            None => print_pretty_value(value),
        },
        OutputShape::ExecPreview => print_pretty_value(value),
        OutputShape::SftpList => match parse::<SftpListResult>(Some(value)) {
            Some(list) => print_sftp_list(&list),
            None => print_pretty_value(value),
        },
        OutputShape::Setting => match parse::<SettingItem>(Some(value)) {
            Some(item) => {
                println!("Key: {}", item.key);
                println!("Value: {}", compact(&item.value));
                println!("Default: {}", compact(&item.default_value));
                println!(
                    "Source: {}",
                    if item.is_default { "default" } else { "stored" }
                );
                println!("Sensitive: {}", item.sensitive);
                println!("Description: {}", item.description);
                if let Some(updated_at) = item.updated_at {
                    println!("Updated: {}", updated_at.to_rfc3339());
                }
            }
            None => print_pretty_value(value),
        },
        OutputShape::SettingsList => match parse::<SettingsList>(Some(value)) {
            Some(list) => {
                println!("{:<40} {:<36} SOURCE", "KEY", "VALUE");
                for item in &list.items {
                    println!(
                        "{:<40} {:<36} {}",
                        item.key,
                        truncate(&compact(&item.value), 36),
                        if item.is_default { "default" } else { "stored" }
                    );
                }
            }
            None => print_pretty_value(value),
        },
        OutputShape::AuditList => match parse::<AuditList>(Some(value)) {
            Some(list) => {
                if list.items.is_empty() {
                    println!("No audit entries.");
                    return;
                }
                let timestamp_width = list
                    .items
                    .iter()
                    .map(|item| item.ts.to_rfc3339().len())
                    .max()
                    .unwrap_or(24)
                    .max(24);
                println!(
                    "{:<38} {:<timestamp_width$} {:<10} {:<28} RESOURCE",
                    "AUDIT ID", "TIMESTAMP", "OUTCOME", "METHOD"
                );
                for item in &list.items {
                    let resource = match (&item.resource_type, &item.resource_id) {
                        (Some(kind), Some(id)) => format!("{kind}:{id}"),
                        (Some(kind), None) => kind.clone(),
                        _ => "-".to_owned(),
                    };
                    println!(
                        "{:<38} {:<timestamp_width$} {:<10} {:<28} {}",
                        item.id,
                        item.ts.to_rfc3339(),
                        item.outcome.as_str(),
                        truncate(&item.method, 28),
                        resource
                    );
                }
                println!(
                    "Showing {} of {} (offset {})",
                    list.items.len(),
                    list.total,
                    list.offset
                );
            }
            None => print_pretty_value(value),
        },
        OutputShape::Diagnosis => match parse::<Diagnosis>(Some(value)) {
            Some(diagnosis) => print_diagnosis(&diagnosis),
            None => print_pretty_value(value),
        },
        OutputShape::Pretty => print_pretty_value(value),
    }
}

fn print_host(host: &Host) {
    println!("ID: {}", host.id);
    println!("Name: {}", host.name);
    println!("Target: {}@{}:{}", host.username, host.hostname, host.port);
    if let Some(description) = &host.description {
        println!("Description: {description}");
    }
    if let Some(group) = &host.group {
        println!("Group: {} ({})", group.name, group.id);
    }
    println!(
        "Tags: {}",
        if host.tags.is_empty() {
            "-".to_owned()
        } else {
            host.tags.join(", ")
        }
    );
    println!(
        "Credential: {}",
        host.credential_ref
            .as_ref()
            .map(|cred| cred.as_str())
            .unwrap_or("-")
    );
    println!(
        "Proxy: {}  proxy credential: {}  jump hosts: {}",
        host.proxy_url.as_deref().unwrap_or("-"),
        host.proxy_credential_ref
            .as_ref()
            .map(|cred| cred.as_str())
            .unwrap_or("-"),
        format_list(
            &host
                .jump_host_ids
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        )
    );
    println!(
        "Timeout: {}ms  keepalive: {}s x {}  encoding: {}",
        host.connect_timeout_ms,
        host.keepalive_interval_s,
        host.keepalive_max_misses,
        host.encoding
    );
    println!(
        "Host key: {}  pin: {}  known_hosts: {}",
        host.host_key_policy.as_str(),
        host.host_key_pin.as_deref().unwrap_or("-"),
        host.known_hosts_path
            .as_deref()
            .unwrap_or("(Skein + ~/.ssh/known_hosts)")
    );
    if host.ssh_algorithms.is_empty() {
        println!("SSH algorithms: secure defaults");
    } else {
        println!(
            "SSH algorithms: kex={} ciphers={} macs={} host_keys={}",
            format_list(&host.ssh_algorithms.kex),
            format_list(&host.ssh_algorithms.ciphers),
            format_list(&host.ssh_algorithms.macs),
            format_list(&host.ssh_algorithms.host_key_algorithms)
        );
    }
    println!(
        "Reconnect: {} (max {} attempts, {}ms..{}ms)",
        if host.reconnect_enabled {
            "enabled"
        } else {
            "disabled"
        },
        host.reconnect_max_attempts,
        host.reconnect_initial_delay_ms,
        host.reconnect_max_delay_ms
    );
    println!("Revision: {}", host.revision);
    println!("Created: {}", host.created_at.to_rfc3339());
    println!("Updated: {}", host.updated_at.to_rfc3339());
}

fn print_group(group: &Group) {
    println!("ID: {}", group.id);
    println!("Name: {}", group.name);
    if let Some(description) = &group.description {
        println!("Description: {description}");
    }
    println!("Hosts: {}", group.host_count);
    println!("Sort order: {}", group.sort_order);
    println!("Revision: {}", group.revision);
    println!("Created: {}", group.created_at.to_rfc3339());
    println!("Updated: {}", group.updated_at.to_rfc3339());
}

fn print_service(service: &ServiceSpec) {
    println!("ID: {}", service.id);
    println!("Name: {}", service.name);
    println!("Network: {}", service.network_id);
    println!("Node: {}", service.node_id);
    println!(
        "Target: {}",
        format_target(
            service.protocol.as_str(),
            &service.remote_virtual_ip,
            service.remote_port,
            &service.target_binding,
        )
    );
    println!(
        "Target binding: {}",
        format_target_binding(&service.target_binding)
    );
    println!(
        "Allowed CIDRs: {}",
        format_list(&service.policy.allowed_cidrs)
    );
    println!(
        "Denied CIDRs: {}",
        format_list(&service.policy.denied_cidrs)
    );
    println!(
        "Allowed ports: {}",
        format_list(
            &service
                .policy
                .allowed_ports
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        )
    );
    println!(
        "Denied ports: {}",
        format_list(
            &service
                .policy
                .denied_ports
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        )
    );
    println!("Revision: {}", service.revision);
    println!("Created: {}", service.created_at.to_rfc3339());
    println!("Updated: {}", service.updated_at.to_rfc3339());
}

fn print_forward(view: &ForwardView) {
    let spec = &view.spec;
    println!("ID: {}", spec.id);
    println!("Name: {}", spec.name);
    println!("Status: {}", spec.status.as_str());
    println!("Enabled: {}", spec.enabled);
    println!(
        "Listen: {}://{}:{}",
        spec.protocol.as_str(),
        spec.bind_address,
        spec.local_port
    );
    println!(
        "Target: {} (node {})",
        format_target(
            spec.protocol.as_str(),
            &spec.remote_virtual_ip,
            spec.remote_port,
            &spec.target_binding,
        ),
        spec.node_id
    );
    println!("Service: {}", spec.service_id);
    println!(
        "Path: {}",
        view.peer_path
            .map(|path| match path {
                skein_types::PathKind::Connecting => "connecting",
                skein_types::PathKind::Direct => "direct",
                skein_types::PathKind::Relayed => "relayed",
                skein_types::PathKind::Unreachable => "unreachable",
            })
            .unwrap_or("-")
    );
    println!(
        "Connections: active {}  total {}  rejected {}",
        view.stats.connections_active,
        view.stats.connections_total,
        view.stats.connections_rejected
    );
    println!(
        "Traffic: sent {}  received {}  datagrams {}/{}",
        format_bytes(view.stats.bytes_sent),
        format_bytes(view.stats.bytes_received),
        view.stats.datagrams_sent,
        view.stats.datagrams_received
    );
    println!(
        "Limits: max_connections {}  idle_timeout {}ms",
        spec.max_connections, spec.idle_timeout_ms
    );
    if let Some(latency) = view.stats.last_connect_latency_ms {
        println!("Last connect latency: {latency:.2} ms");
    }
    if let Some(error) = &spec.last_error {
        println!("Last error: [{}] {}", error.code, error.message);
    }
    if let Some(error) = &view.stats.last_error {
        println!("Data-plane error: {error}");
    }
    println!("Revision: {}", spec.revision);
    println!("Created: {}", spec.created_at.to_rfc3339());
    println!("Updated: {}", spec.updated_at.to_rfc3339());
}

fn print_forward_table(items: &[ForwardView], seq: Option<u64>) {
    if let Some(seq) = seq {
        println!("Event seq: {seq}");
    }
    if items.is_empty() {
        println!("No forwards.");
        return;
    }
    println!(
        "{:<38} {:<20} {:<9} {:<24} {:<34} {:<11} {:>5} SENT/RECV",
        "FORWARD ID", "NAME", "STATUS", "LISTEN", "TARGET", "PATH", "CONN"
    );
    for view in items {
        let spec = &view.spec;
        println!(
            "{:<38} {:<20} {:<9} {:<24} {:<34} {:<11} {:>5} {}/{}",
            spec.id,
            truncate(&spec.name, 20),
            spec.status.as_str(),
            truncate(
                &format!(
                    "{}://{}:{}",
                    spec.protocol.as_str(),
                    spec.bind_address,
                    spec.local_port
                ),
                24
            ),
            truncate(
                &format_target(
                    spec.protocol.as_str(),
                    &spec.remote_virtual_ip,
                    spec.remote_port,
                    &spec.target_binding,
                ),
                34
            ),
            view.peer_path
                .map(|path| match path {
                    skein_types::PathKind::Connecting => "connecting",
                    skein_types::PathKind::Direct => "direct",
                    skein_types::PathKind::Relayed => "relayed",
                    skein_types::PathKind::Unreachable => "unreachable",
                })
                .unwrap_or("-"),
            view.stats.connections_active,
            format_bytes(view.stats.bytes_sent),
            format_bytes(view.stats.bytes_received)
        );
    }
}

fn print_forward_history(history: &ForwardTrafficHistory) {
    println!(
        "Retention: max rows {} · max age {}h · sample interval {}s",
        history.retention.max_rows,
        history.retention.max_age_hours,
        history.retention.sample_interval_s
    );
    if history.truncated {
        println!("Showing the most recent samples; older matching samples were truncated.");
    }
    if history.items.is_empty() {
        println!("No forward traffic history samples.");
        return;
    }
    println!(
        "{:<20} {:<30} {:<11} {:>4} {:>7} {:>5} {:>9} {:>9} {:>11}",
        "SAMPLED", "FORWARD", "PATH", "ACT", "TOTAL", "REJ", "SENT", "RECV", "DATAGRAMS"
    );
    for sample in &history.items {
        println!(
            "{:<20} {:<30} {:<11} {:>4} {:>7} {:>5} {:>9} {:>9} {:>11}",
            truncate(&sample.sampled_at.to_rfc3339(), 20),
            truncate(sample.forward_id.as_str(), 30),
            sample.path.map(|path| path.as_str()).unwrap_or("-"),
            sample.stats.connections_active,
            sample.stats.connections_total,
            sample.stats.connections_rejected,
            format_bytes(sample.stats.bytes_sent),
            format_bytes(sample.stats.bytes_received),
            format!(
                "{}/{}",
                format_number(sample.stats.datagrams_sent),
                format_number(sample.stats.datagrams_received)
            )
        );
    }
}

fn format_number(value: u64) -> String {
    let text = value.to_string();
    let mut grouped = String::new();
    for (index, ch) in text.chars().rev().enumerate() {
        if index > 0 && index % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    grouped.chars().rev().collect()
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.1}G", value / GIB)
    } else if value >= MIB {
        format!("{:.1}M", value / MIB)
    } else if value >= KIB {
        format!("{:.1}K", value / KIB)
    } else {
        format!("{bytes}B")
    }
}

fn format_target(
    protocol: &str,
    remote_virtual_ip: &str,
    remote_port: u16,
    binding: &ServiceTargetBinding,
) -> String {
    match binding {
        ServiceTargetBinding::VirtualIp => {
            format!("{protocol}://{remote_virtual_ip}:{remote_port}")
        }
        ServiceTargetBinding::LoopbackProxy { loopback_port } => {
            format!("{protocol}://{remote_virtual_ip}:{remote_port} -> 127.0.0.1:{loopback_port}")
        }
    }
}

fn format_target_binding(binding: &ServiceTargetBinding) -> String {
    match binding {
        ServiceTargetBinding::VirtualIp => "virtual_ip".to_owned(),
        ServiceTargetBinding::LoopbackProxy { loopback_port } => {
            format!("loopback_proxy (127.0.0.1:{loopback_port})")
        }
    }
}

fn print_network_status(status: &NetworkStatus) {
    let network = match (&status.network_name, &status.network_id) {
        (Some(name), Some(id)) => format!("{name} ({id})"),
        (Some(name), None) => name.clone(),
        (None, Some(id)) => id.to_string(),
        (None, None) => "-".to_owned(),
    };
    println!(
        "Network: {}  runtime: {}  seq: {}  cidr: {}  direct mode: {}",
        network,
        status.runtime.as_str(),
        status.seq,
        status.virtual_cidr.as_deref().unwrap_or("-"),
        status.direct_mode.map(|mode| mode.as_str()).unwrap_or("-")
    );
    match &status.local_node {
        Some(node) => println!(
            "Local node: {} ({})  virtual IP: {}  online: {}",
            node.node_name,
            node.node_id,
            node.virtual_ip.as_deref().unwrap_or("-"),
            yes_no(node.online)
        ),
        None => println!("Local node: -"),
    }
    let interface = &status.virtual_interface;
    println!(
        "Virtual interface: {}  up: {}  name: {}  local IP: {}  routes: {}",
        if interface.present {
            "present"
        } else {
            "absent"
        },
        yes_no(interface.up),
        interface.interface_name.as_deref().unwrap_or("-"),
        interface.local_virtual_ip.as_deref().unwrap_or("-"),
        if interface.routes_installed {
            "installed"
        } else {
            "not installed"
        }
    );
    println!(
        "Summary: nodes {}/{} online  peers direct {}  relayed {}  connecting {}  unreachable {}",
        status.summary.online_nodes,
        status.summary.total_nodes,
        status.summary.direct_peers,
        status.summary.relayed_peers,
        status.summary.connecting_peers,
        status.summary.unreachable_peers
    );
    for peer in &status.peers {
        println!(
            "Peer: {}  virtual IP: {}  online: {}  path: {}",
            peer.node_id,
            peer.virtual_ip.as_deref().unwrap_or("-"),
            yes_no(peer.online),
            peer.path.as_str()
        );
    }
    if let Some(error) = &status.last_error {
        println!("Last error: [{}] {}", error.code, error.message);
    }
    println!("Updated: {}", status.updated_at.to_rfc3339());
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

pub(crate) fn print_operation(operation: &Operation) {
    println!("Operation: {}", operation.id);
    println!("Kind: {}", operation.kind);
    println!("Status: {}", operation.status.as_str());
    if let Some(resource_id) = &operation.resource_id {
        println!("Resource: {resource_id}");
    }
    if let Some(message) = &operation.message {
        println!("Message: {message}");
    }
    if let Some(result) = &operation.result {
        if operation.kind == "exec"
            && let Ok(exec) = serde_json::from_value::<ExecResult>(result.clone())
        {
            print_exec_result(&exec);
        } else if operation.kind.starts_with("sftp.")
            && let Ok(transfer) = serde_json::from_value::<SftpTransferResult>(result.clone())
        {
            print_transfer_result(&transfer);
        } else {
            println!("Result: {}", compact(result));
        }
    }
    if let Some(error) = &operation.error {
        println!("Error: [{}] {}", error.code, error.message);
    }
    println!("Created: {}", operation.created_at.to_rfc3339());
    if let Some(finished_at) = &operation.finished_at {
        println!("Finished: {}", finished_at.to_rfc3339());
    }
}

fn print_transfer_result(transfer: &SftpTransferResult) {
    println!(
        "Direction: {}  file: {} bytes  transferred: {} bytes  resumed: {} bytes",
        transfer.direction.as_str(),
        transfer.file_bytes,
        transfer.transferred_bytes,
        transfer.resumed_bytes
    );
    println!("Local: {}", transfer.local_path);
    println!("Remote: {}", transfer.remote_path);
    println!(
        "SHA-256: {}  verification: {}  chunk: {} bytes",
        transfer.sha256,
        transfer.verified_by.as_str(),
        transfer.chunk_size_bytes
    );
    println!("Duration: {} ms", transfer.duration_ms);
}

fn print_sftp_list(list: &SftpListResult) {
    println!("Path: {}", list.path);
    if list.entries.is_empty() {
        println!("Directory is empty.");
    } else {
        println!(
            "{:<10} {:>10} {:<10} {:<20} NAME",
            "TYPE", "SIZE", "MODE", "MTIME"
        );
        for entry in &list.entries {
            let kind = match entry.kind {
                SftpEntryType::File => "file",
                SftpEntryType::Directory => "directory",
                SftpEntryType::Symlink => "symlink",
                SftpEntryType::Other => "other",
            };
            let size = entry
                .size
                .map(|value| value.to_string())
                .unwrap_or_else(|| "-".to_owned());
            println!(
                "{:<10} {:>10} {:<10} {:<20} {}",
                kind,
                size,
                entry.permissions_text.as_deref().unwrap_or("-"),
                entry
                    .mtime
                    .map(|value| truncate(&value.to_rfc3339(), 20))
                    .unwrap_or_else(|| "-".to_owned()),
                entry.name
            );
        }
    }
    println!(
        "Showing {} of {} entries (limit {}{})",
        list.returned_entries,
        list.total_entries,
        list.max_entries,
        if list.truncated { ", truncated" } else { "" }
    );
}

fn print_diagnosis(diagnosis: &Diagnosis) {
    println!(
        "{} {} (API {}, IPC protocol {}..={})",
        diagnosis.product,
        diagnosis.version,
        diagnosis.api_version,
        diagnosis.ipc_protocol_min,
        diagnosis.ipc_protocol_max
    );
    println!(
        "Daemon: pid {} uptime {}s connections {} running operations {} endpoint {}",
        diagnosis.daemon.pid,
        diagnosis.daemon.uptime_s,
        diagnosis.daemon.active_connections,
        diagnosis.daemon.running_operations,
        diagnosis.daemon.endpoint
    );
    println!(
        "Database: {} schema v{} journal {} foreign_keys {} size {} bytes path {}",
        if diagnosis.database.ok {
            "ok"
        } else {
            "degraded"
        },
        diagnosis.database.schema_version,
        diagnosis.database.journal_mode,
        diagnosis.database.foreign_keys,
        diagnosis.database.size_bytes,
        diagnosis.database.path
    );
    println!(
        "Vault: {} available={} ({})",
        diagnosis.vault.backend.as_str(),
        diagnosis.vault.available,
        diagnosis.vault.description
    );
    println!(
        "Events: latest seq {} retained {} (max rows {}, max age {}h) subscribers {}",
        diagnosis.events.latest_seq,
        diagnosis.events.retained_count,
        diagnosis.events.retention_max_rows,
        diagnosis.events.retention_max_age_hours,
        diagnosis.events.subscribers
    );
    println!(
        "Logs: captured {} warnings {} errors {}",
        diagnosis.log_summary.captured_entries,
        diagnosis.log_summary.warn_count,
        diagnosis.log_summary.error_count
    );
}

fn print_credential(metadata: &CredentialMetadata) {
    println!("ID: {}", metadata.id);
    println!("Kind: {}", metadata.kind.as_str());
    println!("Label: {}", metadata.label);
    println!(
        "Fingerprint: {}",
        metadata.fingerprint.as_deref().unwrap_or("-")
    );
    println!("Created: {}", metadata.created_at.to_rfc3339());
    println!("Updated: {}", metadata.updated_at.to_rfc3339());
}

fn print_session(session: &Session) {
    println!("ID: {}", session.id);
    println!("Kind: {}", session.kind.as_str());
    println!("Title: {}", session.title);
    println!("Status: {}", session.status.as_str());
    match session.kind {
        SessionKind::Ssh => println!(
            "Host: {}@{}:{} ({})",
            session.username, session.hostname, session.port, session.host_name
        ),
        SessionKind::Local => {
            println!("Shell: {}", session.shell.as_deref().unwrap_or("-"));
            println!("User: {} ({})", session.username, session.host_name);
        }
    }
    println!(
        "PTY: {}x{}  term: {}  encoding: {}",
        session.cols, session.rows, session.term, session.encoding
    );
    println!(
        "Output: retained {}/{} bytes (offsets {}..{}, dropped {}, chunks {})",
        session.output_buffered_bytes,
        session.output_buffer_bytes,
        session.output_start_offset,
        session.output_end_offset,
        session.output_dropped_bytes,
        session.output_seq
    );
    println!(
        "Reconnect: attempts {}  connected: {}",
        session.reconnect_attempts,
        session
            .connected_at
            .map(|time| time.to_rfc3339())
            .unwrap_or_else(|| "-".to_owned())
    );
    if let Some(fingerprint) = &session.host_key_fingerprint {
        println!("Host key: {fingerprint}");
    }
    if let Some(credential) = &session.credential_ref {
        println!("Credential: {credential}");
    }
    if let Some(error) = &session.last_error {
        println!("Last error: {error}");
    }
    println!("Created: {}", session.created_at.to_rfc3339());
    println!("Updated: {}", session.updated_at.to_rfc3339());
}

fn session_target(session: &Session) -> String {
    match session.kind {
        SessionKind::Local => format!("local:{}", session.shell.as_deref().unwrap_or("-")),
        SessionKind::Ssh => format!("{}@{}:{}", session.username, session.hostname, session.port),
    }
}

fn print_exec_result(exec: &ExecResult) {
    println!(
        "Exit status: {}",
        exec.exit_status
            .map(|status| status.to_string())
            .unwrap_or_else(|| "unknown".to_owned())
    );
    if let Some(signal) = &exec.signal {
        println!("Signal: {signal}");
    }
    println!("Duration: {} ms", exec.duration_ms);
    println!(
        "Stdout ({} bytes{}):",
        exec.stdout_bytes,
        if exec.stdout_truncated {
            ", truncated"
        } else {
            ""
        }
    );
    print!("{}", exec.stdout);
    if !exec.stdout.is_empty() && !exec.stdout.ends_with('\n') {
        println!();
    }
    eprintln!(
        "Stderr ({} bytes{}):",
        exec.stderr_bytes,
        if exec.stderr_truncated {
            ", truncated"
        } else {
            ""
        }
    );
    eprint!("{}", exec.stderr);
    if !exec.stderr.is_empty() && !exec.stderr.ends_with('\n') {
        eprintln!();
    }
}

fn format_list(values: &[String]) -> String {
    if values.is_empty() {
        "default".to_owned()
    } else {
        values.join(",")
    }
}

fn compact(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| value.to_string())
}

fn print_pretty_value(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    );
}

fn truncate(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    let mut output: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    output.push('…');
    output
}

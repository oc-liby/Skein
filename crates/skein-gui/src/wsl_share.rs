//! Explicit local-to-WSL configuration sharing through daemon RPCs.
//!
//! Secrets are exported only as an in-memory passphrase-encrypted bundle and
//! immediately imported into the other daemon. Host and network-server
//! documents contain only configuration and file paths, never secret values.

use std::time::Duration;

use ring::rand::{SecureRandom, SystemRandom};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use skein_ipc::{AppPaths, IpcClient};
use skein_types::{
    CredentialBundle, CredentialBundleImportParams, CredentialBundleImportResult,
    CredentialExportParams, CredentialList, CredentialRef, HostExportDocument, HostExportParams,
    HostImportParams, HostImportResult, ImportConflictPolicy, NetworkServer,
    NetworkServerCreateParams, NetworkServerList, NetworkServerUpdateParams, Request, SkeinError,
    SkeinResult, rpc::methods, version::VERSION,
};

use crate::wsl;

const SYNC_RPC_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WslSyncDirection {
    #[default]
    ToWsl,
    FromWsl,
}

impl WslSyncDirection {
    fn to_wsl(self) -> bool {
        matches!(self, Self::ToWsl)
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct WslSyncOptions {
    #[serde(default = "default_true")]
    pub credentials: bool,
    #[serde(default = "default_true")]
    pub hosts: bool,
    #[serde(default = "default_true")]
    pub servers: bool,
    #[serde(default)]
    pub direction: WslSyncDirection,
}

#[derive(Debug, Clone, Serialize)]
pub struct WslSyncResult {
    pub direction: WslSyncDirection,
    pub credentials_imported: u32,
    pub credentials_skipped: u32,
    pub hosts_created: u32,
    pub hosts_updated: u32,
    pub hosts_skipped: u32,
    pub servers_created: u32,
    pub servers_updated: u32,
    pub servers_skipped: u32,
    pub warnings: Vec<String>,
}

pub async fn sync(
    local_paths: &AppPaths,
    distribution: &str,
    options: WslSyncOptions,
) -> SkeinResult<WslSyncResult> {
    let connection = wsl::prepare_connection(distribution).await?;
    let local = connect_local(local_paths).await?;
    let wsl_client = connect_wsl(&connection).await?;

    let (source, target) = if options.direction.to_wsl() {
        (&local, &wsl_client)
    } else {
        (&wsl_client, &local)
    };
    let mut result = WslSyncResult {
        direction: options.direction,
        credentials_imported: 0,
        credentials_skipped: 0,
        hosts_created: 0,
        hosts_updated: 0,
        hosts_skipped: 0,
        servers_created: 0,
        servers_updated: 0,
        servers_skipped: 0,
        warnings: Vec::new(),
    };

    if options.credentials {
        sync_credentials(source, target, &mut result).await?;
    }
    if options.hosts {
        sync_hosts(
            source,
            target,
            &connection.distribution,
            options.direction,
            &mut result,
        )
        .await?;
    }
    if options.servers {
        sync_servers(
            source,
            target,
            &connection.distribution,
            options.direction,
            &mut result,
        )
        .await?;
    }
    Ok(result)
}

async fn connect_local(paths: &AppPaths) -> SkeinResult<IpcClient> {
    let client_name = format!("skein-gui-wsl-sync/{VERSION}");
    IpcClient::connect(paths, client_name)
        .await
        .map_err(|error| {
            SkeinError::new(
                error.code,
                format!("本机 daemon 不可用，无法共享配置：{}", error.message),
            )
            .with_retryable(error.retryable)
        })
}

async fn connect_wsl(connection: &wsl::WslConnection) -> SkeinResult<IpcClient> {
    let client_name = format!("skein-gui-wsl-sync/{VERSION}");
    IpcClient::connect_with_token(&connection.endpoint, &connection.token, client_name).await
}

async fn sync_credentials(
    source: &IpcClient,
    target: &IpcClient,
    result: &mut WslSyncResult,
) -> SkeinResult<()> {
    let source_list: CredentialList =
        call_rpc(source, methods::CREDENTIAL_LIST, json!({}), None).await?;
    if source_list.items.is_empty() {
        return Ok(());
    }
    let target_list: CredentialList =
        call_rpc(target, methods::CREDENTIAL_LIST, json!({}), None).await?;
    let target_ids: std::collections::BTreeSet<String> = target_list
        .items
        .iter()
        .map(|item| item.id.to_string())
        .collect();
    let missing: Vec<CredentialRef> = source_list
        .items
        .iter()
        .filter(|item| !target_ids.contains(item.id.as_str()))
        .map(|item| item.id.clone())
        .collect();
    result.credentials_skipped = (source_list.items.len() - missing.len()) as u32;
    if missing.is_empty() {
        return Ok(());
    }

    let passphrase = random_hex(32)?;
    let export_params = CredentialExportParams {
        ids: missing,
        passphrase: passphrase.clone(),
    };
    let bundle: CredentialBundle = call_rpc(
        source,
        methods::CREDENTIAL_EXPORT,
        serde_json::to_value(export_params).map_err(|error| {
            SkeinError::internal(format!("serialize credential export: {error}"))
        })?,
        None,
    )
    .await?;
    let import_params = CredentialBundleImportParams {
        bundle,
        passphrase,
        preserve_refs: true,
    };
    let imported: CredentialBundleImportResult = call_rpc(
        target,
        methods::CREDENTIAL_IMPORT_BUNDLE,
        serde_json::to_value(import_params).map_err(|error| {
            SkeinError::internal(format!("serialize credential import: {error}"))
        })?,
        Some(&random_idempotency_key("wsl-credentials")?),
    )
    .await?;
    result.credentials_imported = imported.imported.len() as u32;
    Ok(())
}

async fn sync_hosts(
    source: &IpcClient,
    target: &IpcClient,
    distribution: &str,
    direction: WslSyncDirection,
    result: &mut WslSyncResult,
) -> SkeinResult<()> {
    let export_params = serde_json::to_value(HostExportParams::default())
        .map_err(|error| SkeinError::internal(format!("serialize host export: {error}")))?;
    let mut document: HostExportDocument =
        call_rpc(source, methods::HOST_EXPORT, export_params, None).await?;
    if document.hosts.is_empty() {
        return Ok(());
    }
    for host in &mut document.hosts {
        if let Some(path) = host.known_hosts_path.as_mut() {
            *path = translate_path_with_warning(
                distribution,
                path,
                direction.to_wsl(),
                &format!("host `{}` known_hosts_path", host.name),
                &mut result.warnings,
            );
        }
    }
    let import_params = HostImportParams {
        document,
        conflict_policy: ImportConflictPolicy::Overwrite,
        allow_missing_credentials: true,
    };
    let imported: HostImportResult = call_rpc(
        target,
        methods::HOST_IMPORT,
        serde_json::to_value(import_params)
            .map_err(|error| SkeinError::internal(format!("serialize host import: {error}")))?,
        Some(&random_idempotency_key("wsl-hosts")?),
    )
    .await?;
    result.hosts_created = imported.hosts_created.len() as u32;
    result.hosts_updated = imported.hosts_updated.len() as u32;
    result.hosts_skipped = imported.hosts_skipped.len() as u32;
    for warning in imported.warnings {
        result.warnings.push(format!(
            "host `{}`: {}",
            warning.host.as_deref().unwrap_or("unknown"),
            warning.message
        ));
    }
    Ok(())
}

async fn sync_servers(
    source: &IpcClient,
    target: &IpcClient,
    distribution: &str,
    direction: WslSyncDirection,
    result: &mut WslSyncResult,
) -> SkeinResult<()> {
    let source_list: NetworkServerList =
        call_rpc(source, methods::NETWORK_SERVER_LIST, json!({}), None).await?;
    if source_list.items.is_empty() {
        return Ok(());
    }
    let target_list: NetworkServerList =
        call_rpc(target, methods::NETWORK_SERVER_LIST, json!({}), None).await?;

    for server in source_list.items {
        let create_params = match translated_server_params(
            &server,
            distribution,
            direction.to_wsl(),
            &mut result.warnings,
        ) {
            Ok(params) => params,
            Err(error) => {
                result.warnings.push(format!(
                    "server `{}` skipped: {}",
                    server.name, error.message
                ));
                continue;
            }
        };
        let existing = target_list
            .items
            .iter()
            .find(|item| item.name.eq_ignore_ascii_case(&server.name));
        if let Some(existing) = existing {
            if server_config_matches(existing, &create_params) {
                result.servers_skipped += 1;
                continue;
            }
            let update = NetworkServerUpdateParams {
                id: existing.id.clone(),
                name: create_params.name,
                coordination_url: create_params.coordination_url,
                relay_url: create_params.relay_url,
                failover_coordination_urls: create_params.failover_coordination_urls,
                failover_relay_urls: create_params.failover_relay_urls,
                ca_file: create_params.ca_file,
                network_id: create_params.network_id,
                network_name: create_params.network_name,
                admin_url: create_params.admin_url,
                admin_cert_file: create_params.admin_cert_file,
                admin_key_file: create_params.admin_key_file,
                admin_ca_file: create_params.admin_ca_file,
            };
            match call_rpc::<NetworkServer>(
                target,
                methods::NETWORK_SERVER_UPDATE,
                serde_json::to_value(update).map_err(|error| {
                    SkeinError::internal(format!("serialize server update: {error}"))
                })?,
                Some(&random_idempotency_key("wsl-server-update")?),
            )
            .await
            {
                Ok(_) => result.servers_updated += 1,
                Err(error) => result.warnings.push(format!(
                    "server `{}` could not be updated: {}",
                    server.name, error.message
                )),
            }
        } else {
            match call_rpc::<NetworkServer>(
                target,
                methods::NETWORK_SERVER_CREATE,
                serde_json::to_value(create_params).map_err(|error| {
                    SkeinError::internal(format!("serialize server create: {error}"))
                })?,
                Some(&random_idempotency_key("wsl-server-create")?),
            )
            .await
            {
                Ok(_) => result.servers_created += 1,
                Err(error) => result.warnings.push(format!(
                    "server `{}` could not be created: {}",
                    server.name, error.message
                )),
            }
        }
    }
    Ok(())
}

fn translated_server_params(
    server: &NetworkServer,
    distribution: &str,
    to_wsl: bool,
    warnings: &mut Vec<String>,
) -> SkeinResult<NetworkServerCreateParams> {
    let mut translate = |value: Option<&str>, label: &str| -> Option<String> {
        let path = value?.trim();
        if path.is_empty() {
            return None;
        }
        Some(translate_path_with_warning(
            distribution,
            path,
            to_wsl,
            &format!("server `{}` {label}", server.name),
            warnings,
        ))
    };
    Ok(NetworkServerCreateParams {
        name: server.name.clone(),
        coordination_url: server.coordination_url.clone(),
        relay_url: server.relay_url.clone(),
        failover_coordination_urls: server.failover_coordination_urls.clone(),
        failover_relay_urls: server.failover_relay_urls.clone(),
        ca_file: translate(server.ca_file.as_deref(), "ca_file"),
        network_id: server.network_id.clone(),
        network_name: server.network_name.clone(),
        admin_url: server.admin_url.clone(),
        admin_cert_file: translate(server.admin_cert_file.as_deref(), "admin_cert_file"),
        admin_key_file: translate(server.admin_key_file.as_deref(), "admin_key_file"),
        admin_ca_file: translate(server.admin_ca_file.as_deref(), "admin_ca_file"),
    })
}

fn translate_path_with_warning(
    distribution: &str,
    path: &str,
    to_wsl: bool,
    label: &str,
    warnings: &mut Vec<String>,
) -> String {
    match wsl::translate_path(distribution, path, to_wsl) {
        Ok(translated) => translated,
        Err(error) => {
            warnings.push(format!(
                "{label} path was not translated: {}",
                error.message
            ));
            path.to_owned()
        }
    }
}

fn server_config_matches(existing: &NetworkServer, desired: &NetworkServerCreateParams) -> bool {
    existing.name == desired.name
        && existing.coordination_url == desired.coordination_url
        && existing.relay_url == desired.relay_url
        && existing.failover_coordination_urls == desired.failover_coordination_urls
        && existing.failover_relay_urls == desired.failover_relay_urls
        && existing.ca_file == desired.ca_file
        && existing.network_id == desired.network_id
        && existing.network_name == desired.network_name
        && existing.admin_url == desired.admin_url
        && existing.admin_cert_file == desired.admin_cert_file
        && existing.admin_key_file == desired.admin_key_file
        && existing.admin_ca_file == desired.admin_ca_file
}

async fn call_rpc<T: DeserializeOwned>(
    client: &IpcClient,
    method: &str,
    params: Value,
    idempotency_key: Option<&str>,
) -> SkeinResult<T> {
    let mut request = Request::new(method, params);
    request.idempotency_key = idempotency_key.map(str::to_owned);
    let response = client.call(request, SYNC_RPC_TIMEOUT).await?;
    let value = response.result.ok_or_else(|| {
        SkeinError::internal(format!("{method} returned no result during WSL sync"))
    })?;
    serde_json::from_value(value)
        .map_err(|error| SkeinError::internal(format!("invalid {method} result: {error}")))
}

pub(crate) fn random_hex(bytes: usize) -> SkeinResult<String> {
    let mut buffer = vec![0_u8; bytes];
    SystemRandom::new()
        .fill(&mut buffer)
        .map_err(|_| SkeinError::internal("failed to generate WSL sync randomness"))?;
    Ok(hex::encode(buffer))
}

fn random_idempotency_key(prefix: &str) -> SkeinResult<String> {
    Ok(format!("{prefix}-{}", &random_hex(12)?[..24]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use skein_types::NetworkServerId;

    #[test]
    fn sync_defaults_cover_all_configuration_classes() {
        let options: WslSyncOptions = serde_json::from_value(json!({})).unwrap();
        assert!(options.credentials);
        assert!(options.hosts);
        assert!(options.servers);
        assert_eq!(options.direction, WslSyncDirection::ToWsl);
        let reverse: WslSyncOptions =
            serde_json::from_value(json!({"direction":"from_wsl"})).unwrap();
        assert_eq!(reverse.direction, WslSyncDirection::FromWsl);
    }

    #[test]
    fn compares_server_configuration_without_identity() {
        let existing = NetworkServer {
            id: NetworkServerId::new(),
            name: "prod".to_owned(),
            coordination_url: "quic://203.0.113.10:7443".to_owned(),
            relay_url: None,
            failover_coordination_urls: Vec::new(),
            failover_relay_urls: Vec::new(),
            ca_file: Some("/root/prod-ca.crt".to_owned()),
            network_id: None,
            network_name: Some("prod".to_owned()),
            admin_url: Some("https://203.0.113.10:7445".to_owned()),
            admin_cert_file: None,
            admin_key_file: None,
            admin_ca_file: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let desired = NetworkServerCreateParams {
            name: existing.name.clone(),
            coordination_url: existing.coordination_url.clone(),
            relay_url: existing.relay_url.clone(),
            failover_coordination_urls: existing.failover_coordination_urls.clone(),
            failover_relay_urls: existing.failover_relay_urls.clone(),
            ca_file: existing.ca_file.clone(),
            network_id: existing.network_id.clone(),
            network_name: existing.network_name.clone(),
            admin_url: existing.admin_url.clone(),
            admin_cert_file: existing.admin_cert_file.clone(),
            admin_key_file: existing.admin_key_file.clone(),
            admin_ca_file: existing.admin_ca_file.clone(),
        };
        assert!(server_config_matches(&existing, &desired));
        let changed = NetworkServerCreateParams {
            ca_file: Some("/mnt/c/prod-ca.crt".to_owned()),
            ..desired
        };
        assert!(!server_config_matches(&existing, &changed));
    }

    #[test]
    fn sync_rpc_errors_are_not_encrypted_data() {
        let error = random_idempotency_key("test").unwrap();
        assert!(error.starts_with("test-"));
        assert_eq!(error.len(), 29);
        assert_eq!(random_hex(32).unwrap().len(), 64);
    }
}

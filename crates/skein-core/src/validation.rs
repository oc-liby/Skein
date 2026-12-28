//! Input validation and normalization rules shared by all command surfaces.

use std::collections::HashSet;
use std::str::FromStr;

use skein_types::{
    ErrorCode, HostDraft, HostKeyPolicy, HostListQuery, HostPatch, SkeinError, SkeinResult,
    SshAlgorithmPreferences, version::MAX_PAGE_LIMIT,
};

use crate::encoding::EncodingSpec;
use crate::model::GroupDraft;
use crate::proxy::parse_proxy_url;

fn normalize_required_text(
    field: &str,
    value: &str,
    max_chars: usize,
    allow_whitespace: bool,
) -> SkeinResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(SkeinError::validation(format!("{field} must not be empty")));
    }
    if trimmed.chars().count() > max_chars {
        return Err(SkeinError::validation(format!(
            "{field} must be at most {max_chars} characters"
        )));
    }
    if trimmed.chars().any(|ch| ch.is_control()) {
        return Err(SkeinError::validation(format!(
            "{field} must not contain control characters"
        )));
    }
    if !allow_whitespace && trimmed.chars().any(char::is_whitespace) {
        return Err(SkeinError::validation(format!(
            "{field} must not contain whitespace"
        )));
    }
    Ok(trimmed.to_owned())
}

fn normalize_optional_description(
    field: &str,
    value: Option<String>,
    max_chars: usize,
) -> SkeinResult<Option<String>> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max_chars {
        return Err(SkeinError::validation(format!(
            "{field} must be at most {max_chars} characters"
        )));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(SkeinError::validation(format!(
            "{field} contains unsupported control characters"
        )));
    }
    Ok(Some(trimmed.to_owned()))
}

pub fn normalize_group_description(value: Option<String>) -> SkeinResult<Option<String>> {
    normalize_optional_description("description", value, 512)
}

fn normalize_hostname(raw: &str) -> SkeinResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SkeinError::validation("hostname must not be empty"));
    }
    if trimmed.contains("://") {
        return Err(SkeinError::validation(
            "hostname must be a host name or IP address, not a URL",
        ));
    }
    let unwrapped = trimmed
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(trimmed);
    if unwrapped.is_empty() || unwrapped.chars().count() > 253 {
        return Err(SkeinError::validation(
            "hostname must be between 1 and 253 characters",
        ));
    }
    if unwrapped
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace() || matches!(ch, '/' | '\\'))
    {
        return Err(SkeinError::validation(
            "hostname must not contain whitespace, slashes, or control characters",
        ));
    }
    Ok(unwrapped.to_owned())
}

fn normalize_tags(tags: Vec<String>) -> SkeinResult<Vec<String>> {
    if tags.len() > 32 {
        return Err(SkeinError::validation("a host may have at most 32 tags"));
    }
    let mut seen = HashSet::new();
    let mut normalized = Vec::with_capacity(tags.len());
    for raw in tags {
        let tag = normalize_required_text("tag", &raw, 32, false)?;
        if seen.insert(tag.to_lowercase()) {
            normalized.push(tag);
        }
    }
    Ok(normalized)
}

fn normalize_optional_path(field: &str, value: Option<String>) -> SkeinResult<Option<String>> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > 4096 || trimmed.contains('\0') {
        return Err(SkeinError::validation(format!(
            "{field} must be at most 4096 characters and contain no NUL bytes"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(SkeinError::validation(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(Some(trimmed.to_owned()))
}

fn normalize_host_key_pin(value: Option<String>) -> SkeinResult<Option<String>> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    russh::keys::ssh_key::Fingerprint::from_str(trimmed).map_err(|_| {
        SkeinError::validation(
            "host_key_pin must be an OpenSSH SHA-256/SHA-512 fingerprint such as SHA256:<base64>",
        )
    })?;
    Ok(Some(trimmed.to_owned()))
}

fn normalize_algorithm_list(
    field: &str,
    values: Vec<String>,
    validator: impl Fn(&str) -> bool,
) -> SkeinResult<Vec<String>> {
    let mut result = Vec::with_capacity(values.len());
    let mut seen = HashSet::new();
    for raw in values {
        let value = raw.trim();
        if value.is_empty() {
            return Err(SkeinError::validation(format!(
                "{field} must not contain empty algorithm names"
            )));
        }
        if !validator(value) {
            return Err(SkeinError::validation(format!(
                "unsupported algorithm `{value}` in {field}"
            )));
        }
        if seen.insert(value.to_owned()) {
            result.push(value.to_owned());
        }
    }
    Ok(result)
}

fn normalize_ssh_algorithms(
    preferences: SshAlgorithmPreferences,
) -> SkeinResult<SshAlgorithmPreferences> {
    let kex = normalize_algorithm_list("ssh_algorithms.kex", preferences.kex, |value| {
        !value.starts_with("ext-info")
            && !value.starts_with("kex-strict")
            && russh::kex::Name::try_from(value).is_ok()
    })?;
    let ciphers =
        normalize_algorithm_list("ssh_algorithms.ciphers", preferences.ciphers, |value| {
            russh::cipher::Name::try_from(value)
                .map(|name| name != russh::cipher::NONE && name != russh::cipher::CLEAR)
                .unwrap_or(false)
        })?;
    let macs = normalize_algorithm_list("ssh_algorithms.macs", preferences.macs, |value| {
        russh::mac::Name::try_from(value)
            .map(|name| name != russh::mac::NONE)
            .unwrap_or(false)
    })?;
    let host_key_algorithms = normalize_algorithm_list(
        "ssh_algorithms.host_key_algorithms",
        preferences.host_key_algorithms,
        ssh_algorithm_supported,
    )?;
    Ok(SshAlgorithmPreferences {
        kex,
        ciphers,
        macs,
        host_key_algorithms,
    })
}

fn ssh_algorithm_supported(value: &str) -> bool {
    match russh::keys::ssh_key::Algorithm::from_str(value) {
        Ok(russh::keys::ssh_key::Algorithm::Other(_)) | Err(_) => false,
        Ok(_) => true,
    }
}

pub fn validate_idempotency_key(key: &str) -> SkeinResult<()> {
    if key.is_empty()
        || key.len() > 128
        || key
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || !ch.is_ascii())
    {
        return Err(SkeinError::new(
            ErrorCode::ValidationFailed,
            "idempotency_key must be 1-128 printable ASCII characters without whitespace",
        ));
    }
    Ok(())
}

pub fn validate_host_draft(draft: HostDraft) -> SkeinResult<HostDraft> {
    let name = normalize_required_text("name", &draft.name, 128, true)?;
    let hostname = normalize_hostname(&draft.hostname)?;
    let username = normalize_required_text("username", &draft.username, 64, false)?;
    if draft.port == 0 {
        return Err(SkeinError::validation("port must be between 1 and 65535"));
    }
    let description = normalize_optional_description("description", draft.description, 1024)?;
    let tags = normalize_tags(draft.tags)?;
    if !(500..=120_000).contains(&draft.connect_timeout_ms) {
        return Err(SkeinError::validation(
            "connect_timeout_ms must be between 500 and 120000",
        ));
    }
    if draft.keepalive_interval_s != 0 && !(5..=3600).contains(&draft.keepalive_interval_s) {
        return Err(SkeinError::validation(
            "keepalive_interval_s must be 0 (disabled) or between 5 and 3600",
        ));
    }
    if !(1..=20).contains(&draft.keepalive_max_misses) {
        return Err(SkeinError::validation(
            "keepalive_max_misses must be between 1 and 20",
        ));
    }
    let encoding = EncodingSpec::parse(&draft.encoding)?.as_str().to_owned();
    let known_hosts_path = normalize_optional_path("known_hosts_path", draft.known_hosts_path)?;
    let host_key_pin = normalize_host_key_pin(draft.host_key_pin)?;
    let ssh_algorithms = normalize_ssh_algorithms(draft.ssh_algorithms)?;
    let proxy_url = match draft.proxy_url {
        Some(raw) if raw.trim().is_empty() => None,
        Some(raw) => Some(raw.trim().to_owned()),
        None => None,
    };
    let parsed_proxy = proxy_url.as_deref().map(parse_proxy_url).transpose()?;
    if draft.proxy_credential_ref.is_some() && parsed_proxy.is_none() {
        return Err(SkeinError::validation(
            "proxy_credential_ref requires proxy_url",
        ));
    }
    if let Some(proxy) = &parsed_proxy
        && draft.proxy_credential_ref.is_some()
        && proxy.username.is_none()
    {
        return Err(SkeinError::validation(
            "proxy_credential_ref requires a username in proxy_url",
        ));
    }
    if draft.jump_host_ids.len() > 16 {
        return Err(SkeinError::validation(
            "jump_host_ids supports at most 16 hops",
        ));
    }
    let mut jump_seen = HashSet::new();
    if draft
        .jump_host_ids
        .iter()
        .any(|id| !jump_seen.insert(id.clone()))
    {
        return Err(SkeinError::validation(
            "jump_host_ids must not contain duplicate hosts",
        ));
    }
    if proxy_url.is_some() && !draft.jump_host_ids.is_empty() {
        return Err(SkeinError::validation(
            "proxy_url and jump_host_ids are mutually exclusive; configure proxy on an entry jump host instead",
        ));
    }
    if draft.reconnect_enabled {
        if !(1..=100).contains(&draft.reconnect_max_attempts) {
            return Err(SkeinError::validation(
                "reconnect_max_attempts must be between 1 and 100",
            ));
        }
        if !(50..=60_000).contains(&draft.reconnect_initial_delay_ms) {
            return Err(SkeinError::validation(
                "reconnect_initial_delay_ms must be between 50 and 60000",
            ));
        }
        if !(50..=300_000).contains(&draft.reconnect_max_delay_ms) {
            return Err(SkeinError::validation(
                "reconnect_max_delay_ms must be between 50 and 300000",
            ));
        }
        if draft.reconnect_max_delay_ms < draft.reconnect_initial_delay_ms {
            return Err(SkeinError::validation(
                "reconnect_max_delay_ms must be greater than or equal to reconnect_initial_delay_ms",
            ));
        }
    }
    let host_key_policy = match draft.host_key_policy {
        HostKeyPolicy::Strict | HostKeyPolicy::AcceptNew | HostKeyPolicy::Insecure => {
            draft.host_key_policy
        }
    };

    Ok(HostDraft {
        name,
        hostname,
        port: draft.port,
        username,
        description,
        group_id: draft.group_id,
        tags,
        credential_ref: draft.credential_ref,
        network_node_id: draft.network_node_id,
        proxy_url,
        proxy_credential_ref: draft.proxy_credential_ref,
        jump_host_ids: draft.jump_host_ids,
        connect_timeout_ms: draft.connect_timeout_ms,
        keepalive_interval_s: draft.keepalive_interval_s,
        keepalive_max_misses: draft.keepalive_max_misses,
        encoding,
        host_key_policy,
        known_hosts_path,
        host_key_pin,
        ssh_algorithms,
        reconnect_enabled: draft.reconnect_enabled,
        reconnect_max_attempts: draft.reconnect_max_attempts,
        reconnect_initial_delay_ms: draft.reconnect_initial_delay_ms,
        reconnect_max_delay_ms: draft.reconnect_max_delay_ms,
    })
}

pub fn validate_host_patch(patch: &HostPatch) -> SkeinResult<()> {
    if patch.is_empty() {
        return Err(SkeinError::validation(
            "patch must contain at least one field",
        ));
    }
    Ok(())
}

pub fn validate_host_list_query(mut query: HostListQuery) -> SkeinResult<HostListQuery> {
    if query.limit == 0 || query.limit > MAX_PAGE_LIMIT {
        return Err(SkeinError::validation(format!(
            "limit must be between 1 and {MAX_PAGE_LIMIT}"
        )));
    }
    if query.offset > 1_000_000 {
        return Err(SkeinError::validation("offset must not exceed 1000000"));
    }
    query.search = query
        .search
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(search) = &query.search
        && search.chars().count() > 128
    {
        return Err(SkeinError::validation(
            "search must be at most 128 characters",
        ));
    }
    query.tags = normalize_tags(query.tags)?;
    Ok(query)
}

pub fn validate_group_draft(draft: GroupDraft) -> SkeinResult<GroupDraft> {
    let name = normalize_required_text("name", &draft.name, 64, true)?;
    let description = normalize_group_description(draft.description)?;
    if !(-1_000_000..=1_000_000).contains(&draft.sort_order) {
        return Err(SkeinError::validation(
            "sort_order must be between -1000000 and 1000000",
        ));
    }
    Ok(GroupDraft {
        name,
        description,
        sort_order: draft.sort_order,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use skein_types::{DEFAULT_CONNECT_TIMEOUT_MS, HostDraft};

    fn sample_draft() -> HostDraft {
        HostDraft {
            name: "  Prod Edge  ".to_owned(),
            hostname: "[::1]".to_owned(),
            port: 22,
            username: "deploy".to_owned(),
            description: Some("  ".to_owned()),
            group_id: None,
            tags: vec!["Prod".to_owned(), "prod".to_owned(), " edge ".to_owned()],
            credential_ref: None,
            network_node_id: None,
            proxy_url: None,
            proxy_credential_ref: None,
            jump_host_ids: Vec::new(),
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            keepalive_interval_s: 30,
            keepalive_max_misses: 3,
            encoding: "UTF8".to_owned(),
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
    fn normalizes_host_fields() {
        let draft = validate_host_draft(sample_draft()).unwrap();
        assert_eq!(draft.name, "Prod Edge");
        assert_eq!(draft.hostname, "::1");
        assert_eq!(draft.description, None);
        assert_eq!(draft.tags, vec!["Prod", "edge"]);
        assert_eq!(draft.encoding, "utf-8");
    }

    #[test]
    fn rejects_url_as_hostname_and_bad_ports() {
        let mut draft = sample_draft();
        draft.hostname = "ssh://example.com".to_owned();
        assert_eq!(
            validate_host_draft(draft).unwrap_err().code,
            ErrorCode::ValidationFailed
        );

        let mut draft = sample_draft();
        draft.port = 0;
        assert!(validate_host_draft(draft).is_err());
    }

    #[test]
    fn idempotency_keys_are_restricted_to_safe_chars() {
        assert!(validate_idempotency_key("cli:create-host-001").is_ok());
        assert!(validate_idempotency_key("contains space").is_err());
        assert!(validate_idempotency_key("").is_err());
    }
}

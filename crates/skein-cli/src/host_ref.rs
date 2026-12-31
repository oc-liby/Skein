//! Resolve user-facing host references into canonical `host_*` identifiers.

use std::time::Duration;

use serde_json::json;
use skein_ipc::IpcClient;
use skein_types::{
    Host, HostId, Page, Request, SkeinError, SkeinResult, rpc::methods, version::MAX_PAGE_LIMIT,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct HostCandidate {
    id: String,
    name: String,
    hostname: String,
    tags: Vec<String>,
}

impl From<Host> for HostCandidate {
    fn from(host: Host) -> Self {
        Self {
            id: host.id.to_string(),
            name: host.name,
            hostname: host.hostname,
            tags: host.tags,
        }
    }
}

pub struct HostResolver<'a> {
    client: &'a IpcClient,
    timeout: Duration,
    hosts: Option<Vec<HostCandidate>>,
}

impl<'a> HostResolver<'a> {
    pub fn new(client: &'a IpcClient, timeout: Duration) -> Self {
        Self {
            client,
            timeout,
            hosts: None,
        }
    }

    pub async fn resolve(&mut self, reference: &str) -> SkeinResult<String> {
        if let Some(id) = canonical_id_reference(reference)? {
            return Ok(id);
        }
        self.ensure_loaded().await?;
        let hosts = self.hosts.as_deref().unwrap_or_default();
        resolve_candidate(hosts, reference)
    }

    pub async fn resolve_all(&mut self, reference: &str) -> SkeinResult<Vec<String>> {
        if let Some(id) = canonical_id_reference(reference)? {
            return Ok(vec![id]);
        }
        self.ensure_loaded().await?;
        let hosts = self.hosts.as_deref().unwrap_or_default();
        if let Some(tag) = reference.strip_prefix("tag:") {
            if tag.trim().is_empty() {
                return Err(SkeinError::validation(
                    "tag reference must not be empty (expected `tag:<tag>`)",
                ));
            }
            let mut matches: Vec<_> = hosts
                .iter()
                .filter(|host| {
                    host.tags
                        .iter()
                        .any(|candidate| candidate.eq_ignore_ascii_case(tag))
                })
                .map(|host| host.id.clone())
                .collect();
            matches.sort();
            if matches.is_empty() {
                return Err(SkeinError::not_found(format!(
                    "no host matches tag `{tag}` (reference `{reference}`)"
                )));
            }
            return Ok(matches);
        }
        let matches = matching_hosts(hosts, false, reference);
        match matches.len() {
            0 => Err(SkeinError::not_found(format!(
                "no host matches `{reference}` by name, hostname, or tag; use `skein host list` or a host ID"
            ))),
            1 => Ok(vec![matches[0].id.clone()]),
            _ => Err(ambiguous_error(reference, matches)),
        }
    }

    async fn ensure_loaded(&mut self) -> SkeinResult<()> {
        if self.hosts.is_none() {
            self.hosts = Some(self.load_hosts().await?);
        }
        Ok(())
    }

    async fn load_hosts(&self) -> SkeinResult<Vec<HostCandidate>> {
        let mut hosts = Vec::new();
        let mut offset = 0_u32;
        loop {
            let request = Request::new(
                methods::HOST_LIST,
                json!({
                    "limit": MAX_PAGE_LIMIT,
                    "offset": offset,
                    "sort": "name",
                    "descending": false,
                }),
            );
            let response = self.client.call(request, self.timeout).await?;
            let result = response
                .result
                .ok_or_else(|| SkeinError::internal("host.list returned no result"))?;
            let page: Page<Host> = serde_json::from_value(result).map_err(|error| {
                SkeinError::internal(format!("invalid host.list result: {error}"))
            })?;
            let total = page.total;
            let received = page.items.len() as u32;
            hosts.extend(page.items.into_iter().map(HostCandidate::from));
            offset = offset.saturating_add(received);
            if received == 0 || offset >= total {
                break;
            }
        }
        Ok(hosts)
    }
}

fn resolve_candidate(hosts: &[HostCandidate], reference: &str) -> SkeinResult<String> {
    let (tag_only, needle) = match reference.strip_prefix("tag:") {
        Some(tag) => {
            if tag.trim().is_empty() {
                return Err(SkeinError::validation(
                    "tag reference must not be empty (expected `tag:<tag>`)",
                ));
            }
            (true, tag)
        }
        None => (false, reference),
    };
    let matches = matching_hosts(hosts, tag_only, needle);
    if matches.is_empty() {
        let message = if tag_only {
            format!("no host matches tag `{needle}` (reference `{reference}`)")
        } else {
            format!(
                "no host matches `{reference}` by name, hostname, or tag; use `skein host list` or a host ID"
            )
        };
        return Err(SkeinError::not_found(message));
    }
    if matches.len() == 1 {
        return Ok(matches[0].id.clone());
    }
    Err(ambiguous_error(reference, matches))
}

fn canonical_id_reference(reference: &str) -> SkeinResult<Option<String>> {
    if reference.trim().is_empty() {
        return Err(SkeinError::validation("host reference must not be empty"));
    }
    if let Ok(id) = HostId::parse(reference) {
        return Ok(Some(id.to_string()));
    }
    if reference.starts_with("host_") {
        return Err(SkeinError::invalid_request(format!(
            "invalid HostId identifier: {reference}"
        )));
    }
    Ok(None)
}

fn matching_hosts<'a>(
    hosts: &'a [HostCandidate],
    tag_only: bool,
    needle: &str,
) -> Vec<&'a HostCandidate> {
    hosts
        .iter()
        .filter(|host| {
            if tag_only {
                host.tags.iter().any(|tag| tag.eq_ignore_ascii_case(needle))
            } else {
                host.name.eq_ignore_ascii_case(needle)
                    || host.hostname.eq_ignore_ascii_case(needle)
                    || host.tags.iter().any(|tag| tag.eq_ignore_ascii_case(needle))
            }
        })
        .collect()
}

fn ambiguous_error(reference: &str, mut matches: Vec<&HostCandidate>) -> SkeinError {
    matches.sort_by(|left, right| left.id.cmp(&right.id));
    let candidates: Vec<_> = matches
        .iter()
        .map(|host| {
            json!({
                "id": host.id,
                "name": host.name,
                "hostname": host.hostname,
                "tags": host.tags,
            })
        })
        .collect();
    let labels = matches
        .iter()
        .map(|host| {
            format!(
                "{} (name: {}, hostname: {})",
                host.id, host.name, host.hostname
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    SkeinError::conflict(format!(
        "host reference `{reference}` is ambiguous ({} matches): {labels}. Use a host ID instead.",
        matches.len()
    ))
    .with_details(json!({ "candidates": candidates }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use skein_types::ErrorCode;

    fn candidate(id: &str, name: &str, hostname: &str, tags: &[&str]) -> HostCandidate {
        HostCandidate {
            id: id.to_owned(),
            name: name.to_owned(),
            hostname: hostname.to_owned(),
            tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
        }
    }

    #[test]
    fn resolves_exact_name_hostname_and_tag() {
        let hosts = vec![
            candidate("host_a", "VPS 43.161.223.60", "43.161.223.60", &["vps"]),
            candidate("host_b", "Builder", "builder.internal", &["ci"]),
        ];
        assert_eq!(
            resolve_candidate(&hosts, "VPS 43.161.223.60").unwrap(),
            "host_a"
        );
        assert_eq!(
            resolve_candidate(&hosts, "43.161.223.60").unwrap(),
            "host_a"
        );
        assert_eq!(resolve_candidate(&hosts, "tag:vps").unwrap(), "host_a");
        assert_eq!(resolve_candidate(&hosts, "CI").unwrap(), "host_b");
    }

    #[test]
    fn tag_prefix_only_matches_tags() {
        let hosts = vec![candidate("host_a", "tag:vps", "example.com", &[])];
        let error = resolve_candidate(&hosts, "tag:vps").unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn ambiguous_matches_list_candidates_and_use_id_hint() {
        let hosts = vec![
            candidate("host_b", "Shared", "shared.example", &["prod"]),
            candidate("host_a", "Other", "shared.example", &["prod"]),
        ];
        let error = resolve_candidate(&hosts, "shared.example").unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(error.message.contains("host_a"));
        assert!(error.message.contains("host_b"));
        assert!(error.message.contains("Use a host ID"));
        assert_eq!(
            error.details.unwrap()["candidates"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let error = resolve_candidate(&hosts, "tag:prod").unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
    }

    #[test]
    fn missing_reference_is_not_found() {
        let hosts = vec![candidate("host_a", "Alpha", "alpha.example", &["vps"])];
        assert_eq!(
            resolve_candidate(&hosts, "missing").unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(
            resolve_candidate(&hosts, "tag:").unwrap_err().code,
            ErrorCode::ValidationFailed
        );
    }

    #[test]
    fn canonical_id_references_preserve_id_behavior() {
        assert_eq!(
            canonical_id_reference("host_0193C5E0D4B27F3A8B1C5E9F6A2D4B70").unwrap(),
            Some("host_0193c5e0d4b27f3a8b1c5e9f6a2d4b70".to_owned())
        );
        let error = canonical_id_reference("host_not-a-valid-id").unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(error.message.contains("invalid HostId identifier"));
    }
}

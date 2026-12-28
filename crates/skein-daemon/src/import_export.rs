//! Portable host configuration export and validated, atomic import planning.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use serde_json::json;
use skein_core::credentials::{CredentialVault, validate_host_credential_kind};
use skein_core::validation::{validate_group_draft, validate_host_draft};
use skein_core::{
    GroupService, HostService, MutationContext, MutationMeta, request_hash as compute_request_hash,
};
use skein_store::SqliteStore;
use skein_store::import_export::{
    GroupImportPlan, HostImportOutcome, HostImportPlan, HostImportPlanBundle, ImportWriteAction,
};
use skein_types::{
    CredentialKind, CredentialRef, ErrorCode, ExportedGroup, ExportedHost, Group, GroupId,
    HOST_EXPORT_FORMAT, HOST_EXPORT_VERSION, Host, HostDraft, HostExportDocument, HostExportParams,
    HostId, HostImportConflict, HostImportParams, HostImportPreview, HostImportWarning,
    HostListQuery, ImportConflictPolicy, LEGACY_HOST_EXPORT_FORMAT, SkeinError, SkeinResult,
};

const MAX_IMPORT_GROUPS: usize = 1_000;
const MAX_IMPORT_HOSTS: usize = 1_000;

pub fn export_hosts(
    hosts: &HostService,
    groups: &GroupService,
    params: HostExportParams,
) -> SkeinResult<HostExportDocument> {
    if params.host_ids.len() > MAX_IMPORT_HOSTS {
        return Err(SkeinError::validation(format!(
            "host.export supports at most {MAX_IMPORT_HOSTS} explicit host IDs"
        )));
    }
    let query = HostListQuery {
        search: None,
        group_id: params.group_id.clone(),
        tags: params.tags.clone(),
        limit: 200,
        offset: 0,
        ..HostListQuery::default()
    };
    let normalized_tags = skein_core::validation::validate_host_list_query(query.clone())?.tags;
    let all_groups = groups.list()?.items;

    let mut exported_hosts = Vec::new();
    if params.host_ids.is_empty() {
        let mut offset = 0_u32;
        loop {
            let page = hosts.list(HostListQuery {
                limit: 200,
                offset,
                ..query.clone()
            })?;
            let fetched = page.items.len();
            exported_hosts.extend(page.items);
            offset = offset.saturating_add(fetched as u32);
            if fetched == 0 || offset >= page.total {
                break;
            }
        }
    } else {
        for host_id in &params.host_ids {
            let host = hosts.get(host_id)?;
            if let Some(group_id) = &params.group_id
                && host.group.as_ref().map(|group| &group.id) != Some(group_id)
            {
                continue;
            }
            if !normalized_tags.is_empty()
                && !normalized_tags.iter().all(|wanted| {
                    host.tags
                        .iter()
                        .any(|actual| actual.eq_ignore_ascii_case(wanted))
                })
            {
                continue;
            }
            exported_hosts.push(host);
        }
    }
    exported_hosts.sort_by(|left, right| left.id.cmp(&right.id));

    let groups_to_export =
        if params.host_ids.is_empty() && params.group_id.is_none() && normalized_tags.is_empty() {
            all_groups
        } else {
            let referenced: HashSet<GroupId> = exported_hosts
                .iter()
                .filter_map(|host| host.group.as_ref().map(|group| group.id.clone()))
                .chain(params.group_id.clone())
                .collect();
            all_groups
                .into_iter()
                .filter(|group| referenced.contains(&group.id))
                .collect()
        };

    let exported_groups = groups_to_export
        .into_iter()
        .map(|group| ExportedGroup {
            id: group.id,
            name: group.name,
            description: group.description,
            sort_order: group.sort_order,
        })
        .collect();

    let mut exported = Vec::with_capacity(exported_hosts.len());
    for host in exported_hosts {
        let mut jump_host_names = Vec::with_capacity(host.jump_host_ids.len());
        for jump_id in &host.jump_host_ids {
            let name = match hosts.get(jump_id) {
                Ok(jump) => jump.name,
                Err(error) if error.code == ErrorCode::NotFound => jump_id.to_string(),
                Err(error) => return Err(error),
            };
            jump_host_names.push(name);
        }
        exported.push(ExportedHost::from_host(
            &host,
            host.group.as_ref().map(|group| group.name.clone()),
            jump_host_names,
        ));
    }

    Ok(HostExportDocument {
        format: HOST_EXPORT_FORMAT.to_owned(),
        version: HOST_EXPORT_VERSION,
        exported_at: Utc::now(),
        groups: exported_groups,
        hosts: exported,
    })
}

#[derive(Debug, Clone)]
pub struct ImportExecution {
    pub preview: HostImportPreview,
    pub plan: HostImportPlanBundle,
}

#[allow(clippy::too_many_arguments)]
pub fn plan_import(
    store: &SqliteStore,
    hosts: &HostService,
    groups: &GroupService,
    vault: &dyn CredentialVault,
    params: HostImportParams,
) -> SkeinResult<ImportExecution> {
    let document = params.document;
    if !is_supported_import_format(&document.format) {
        return Err(SkeinError::validation(format!(
            "unsupported import format `{}`; expected `{HOST_EXPORT_FORMAT}` (legacy `{LEGACY_HOST_EXPORT_FORMAT}` is also accepted)",
            document.format,
        )));
    }
    if document.version != HOST_EXPORT_VERSION {
        return Err(SkeinError::validation(format!(
            "unsupported import version {}; expected {HOST_EXPORT_VERSION}",
            document.version
        )));
    }
    if document.groups.len() > MAX_IMPORT_GROUPS {
        return Err(SkeinError::validation(format!(
            "import document contains more than {MAX_IMPORT_GROUPS} groups"
        )));
    }
    if document.hosts.len() > MAX_IMPORT_HOSTS {
        return Err(SkeinError::validation(format!(
            "import document contains more than {MAX_IMPORT_HOSTS} hosts"
        )));
    }

    let policy = params.conflict_policy;
    let mut warnings = Vec::new();
    let mut conflicts = Vec::new();
    let existing_groups = groups.list()?.items;
    let existing_hosts = list_all_hosts(hosts)?;

    let existing_groups_by_id: HashMap<GroupId, Group> = existing_groups
        .iter()
        .cloned()
        .map(|group| (group.id.clone(), group))
        .collect();
    let existing_groups_by_name: HashMap<String, Group> = existing_groups
        .iter()
        .cloned()
        .map(|group| (group.name.to_lowercase(), group))
        .collect();
    let existing_hosts_by_id: HashMap<HostId, Host> = existing_hosts
        .iter()
        .cloned()
        .map(|host| (host.id.clone(), host))
        .collect();
    let mut existing_hosts_by_name: HashMap<String, Vec<Host>> = HashMap::new();
    for host in &existing_hosts {
        existing_hosts_by_name
            .entry(host.name.to_lowercase())
            .or_default()
            .push(host.clone());
    }

    let mut group_plans = Vec::new();
    let mut group_map: HashMap<GroupId, GroupId> = HashMap::new();
    let mut group_name_map: HashMap<String, GroupId> = HashMap::new();
    let mut used_group_names: HashSet<String> = existing_groups_by_name.keys().cloned().collect();
    let mut used_group_ids: HashSet<GroupId> = existing_groups_by_id.keys().cloned().collect();
    let mut seen_document_group_ids: HashSet<GroupId> = HashSet::new();
    let mut seen_document_group_names: HashSet<String> = HashSet::new();

    for exported in &document.groups {
        if !seen_document_group_ids.insert(exported.id.clone()) {
            return Err(SkeinError::validation(format!(
                "duplicate group id in import document: {}",
                exported.id
            )));
        }
        let normalized = validate_group_draft(skein_core::GroupDraft {
            name: exported.name.clone(),
            description: exported.description.clone(),
            sort_order: exported.sort_order,
        })?;
        let lower_name = normalized.name.to_lowercase();
        if !seen_document_group_names.insert(lower_name.clone()) {
            return Err(SkeinError::validation(format!(
                "duplicate group name in import document: {}",
                normalized.name
            )));
        }
        let existing = existing_groups_by_name
            .get(&lower_name)
            .or_else(|| existing_groups_by_id.get(&exported.id));
        if let Some(existing) = existing {
            let resolution = match policy {
                ImportConflictPolicy::Fail => "fail",
                ImportConflictPolicy::Skip => "skip",
                ImportConflictPolicy::Overwrite => "overwrite",
                ImportConflictPolicy::Rename => "rename",
            };
            conflicts.push(HostImportConflict {
                kind: "group".to_owned(),
                name: normalized.name.clone(),
                id: Some(existing.id.to_string()),
                resolution: resolution.to_owned(),
            });
            match policy {
                ImportConflictPolicy::Fail | ImportConflictPolicy::Skip => {
                    group_map.insert(exported.id.clone(), existing.id.clone());
                    group_name_map.insert(lower_name, existing.id.clone());
                    group_name_map.insert(existing.name.to_lowercase(), existing.id.clone());
                }
                ImportConflictPolicy::Overwrite => {
                    group_map.insert(exported.id.clone(), existing.id.clone());
                    group_name_map.insert(lower_name.clone(), existing.id.clone());
                    used_group_names.insert(lower_name);
                    group_plans.push(GroupImportPlan {
                        id: existing.id.clone(),
                        name: normalized.name,
                        description: normalized.description,
                        sort_order: normalized.sort_order,
                        action: ImportWriteAction::Update,
                        existing_revision: Some(existing.revision),
                    });
                }
                ImportConflictPolicy::Rename => {
                    let renamed = unique_name(&normalized.name, &used_group_names);
                    used_group_names.insert(renamed.to_lowercase());
                    let id = fresh_group_id(&used_group_ids);
                    used_group_ids.insert(id.clone());
                    group_map.insert(exported.id.clone(), id.clone());
                    group_name_map.insert(lower_name, id.clone());
                    group_name_map.insert(renamed.to_lowercase(), id.clone());
                    group_plans.push(GroupImportPlan {
                        id,
                        name: renamed,
                        description: normalized.description,
                        sort_order: normalized.sort_order,
                        action: ImportWriteAction::Create,
                        existing_revision: None,
                    });
                }
            }
        } else {
            let id = if used_group_ids.contains(&exported.id) {
                fresh_group_id(&used_group_ids)
            } else {
                exported.id.clone()
            };
            used_group_ids.insert(id.clone());
            used_group_names.insert(lower_name.clone());
            group_map.insert(exported.id.clone(), id.clone());
            group_name_map.insert(lower_name, id.clone());
            group_plans.push(GroupImportPlan {
                id,
                name: normalized.name,
                description: normalized.description,
                sort_order: normalized.sort_order,
                action: ImportWriteAction::Create,
                existing_revision: None,
            });
        }
    }

    let mut host_candidates = Vec::with_capacity(document.hosts.len());
    let mut host_map: HashMap<HostId, HostId> = HashMap::new();
    let mut source_host_names: HashMap<String, Vec<HostId>> = HashMap::new();
    for exported in &document.hosts {
        source_host_names
            .entry(exported.name.trim().to_lowercase())
            .or_default()
            .push(exported.id.clone());
    }

    let mut used_host_ids: HashSet<HostId> = existing_hosts_by_id.keys().cloned().collect();
    let mut used_host_names: HashSet<String> = existing_hosts
        .iter()
        .map(|host| host.name.to_lowercase())
        .collect();
    let mut seen_document_host_ids = HashSet::new();

    for exported in &document.hosts {
        if !seen_document_host_ids.insert(exported.id.clone()) {
            return Err(SkeinError::validation(format!(
                "duplicate host id in import document: {}",
                exported.id
            )));
        }
        let mut draft = validate_host_draft(exported.draft())?;
        validate_import_credentials(
            vault,
            &draft,
            params.allow_missing_credentials,
            &mut warnings,
        )?;

        let existing_by_id = existing_hosts_by_id.get(&exported.id);
        let existing_by_name = existing_hosts_by_name
            .get(&draft.name.to_lowercase())
            .and_then(|items| items.first());
        let existing = existing_by_id.or(existing_by_name);

        let (target_id, action, existing_revision, renamed_to, conflicted) =
            if let Some(existing) = existing {
                let resolution = match policy {
                    ImportConflictPolicy::Fail => "fail",
                    ImportConflictPolicy::Skip => "skip",
                    ImportConflictPolicy::Overwrite => "overwrite",
                    ImportConflictPolicy::Rename => "rename",
                };
                conflicts.push(HostImportConflict {
                    kind: "host".to_owned(),
                    name: draft.name.clone(),
                    id: Some(existing.id.to_string()),
                    resolution: resolution.to_owned(),
                });
                match policy {
                    ImportConflictPolicy::Fail => (
                        existing.id.clone(),
                        ImportWriteAction::Skip,
                        None,
                        None,
                        true,
                    ),
                    ImportConflictPolicy::Skip => (
                        existing.id.clone(),
                        ImportWriteAction::Skip,
                        None,
                        None,
                        false,
                    ),
                    ImportConflictPolicy::Overwrite => (
                        existing.id.clone(),
                        ImportWriteAction::Update,
                        Some(existing.revision),
                        None,
                        false,
                    ),
                    ImportConflictPolicy::Rename => {
                        let renamed = unique_name(&draft.name, &used_host_names);
                        used_host_names.insert(renamed.to_lowercase());
                        draft.name = renamed.clone();
                        let id = fresh_host_id(&used_host_ids);
                        used_host_ids.insert(id.clone());
                        (id, ImportWriteAction::Create, None, Some(renamed), false)
                    }
                }
            } else {
                let id = if used_host_ids.contains(&exported.id) {
                    fresh_host_id(&used_host_ids)
                } else {
                    exported.id.clone()
                };
                used_host_ids.insert(id.clone());
                used_host_names.insert(draft.name.to_lowercase());
                (id, ImportWriteAction::Create, None, None, false)
            };
        host_map.insert(exported.id.clone(), target_id.clone());
        host_candidates.push(ImportHostCandidate {
            source: exported.clone(),
            target_id,
            draft,
            action,
            existing_revision,
            renamed_to,
            conflicted,
        });
    }

    for candidate in &mut host_candidates {
        let source_draft = candidate.source.draft();
        candidate.draft.group_id = resolve_import_group(
            source_draft.group_id.as_ref(),
            candidate.source.group_name.as_deref(),
            &group_map,
            &group_name_map,
            &existing_groups_by_id,
        )?;
        candidate.draft.jump_host_ids = resolve_import_jumps(
            &candidate.source,
            &host_map,
            &source_host_names,
            &existing_hosts_by_id,
            &existing_hosts_by_name,
        )?;
        if let Some(target_id) = Some(&candidate.target_id)
            && candidate.draft.jump_host_ids.contains(target_id)
        {
            return Err(SkeinError::validation(format!(
                "host `{}` would jump through itself after import",
                candidate.draft.name
            )));
        }
    }

    validate_import_jump_graph(&existing_hosts, &host_candidates)?;

    let mut host_plans = Vec::with_capacity(host_candidates.len());
    let mut hosts_to_create = Vec::new();
    let mut hosts_updated = Vec::new();
    let mut hosts_skipped = Vec::new();
    let mut hosts_renamed = Vec::new();
    for candidate in host_candidates {
        if let Some(renamed) = candidate.renamed_to {
            hosts_renamed.push(renamed);
        }
        if !candidate.conflicted {
            match candidate.action {
                ImportWriteAction::Create => hosts_to_create.push(candidate.draft.name.clone()),
                ImportWriteAction::Update => hosts_updated.push(candidate.draft.name.clone()),
                ImportWriteAction::Skip => hosts_skipped.push(candidate.draft.name.clone()),
            }
        }
        host_plans.push(HostImportPlan {
            id: candidate.target_id,
            draft: candidate.draft,
            action: candidate.action,
            existing_revision: candidate.existing_revision,
        });
    }

    let groups_to_create = group_plans
        .iter()
        .filter(|plan| plan.action == ImportWriteAction::Create)
        .count() as u32;
    let groups_updated = group_plans
        .iter()
        .filter(|plan| plan.action == ImportWriteAction::Update)
        .count() as u32;
    let would_fail = policy == ImportConflictPolicy::Fail && !conflicts.is_empty();

    let preview = HostImportPreview {
        dry_run: false,
        conflict_policy: policy,
        groups_to_create,
        groups_updated,
        hosts_to_create,
        hosts_updated,
        hosts_skipped,
        hosts_renamed: hosts_renamed.clone(),
        conflicts,
        warnings: warnings.clone(),
        would_fail,
    };
    let plan = HostImportPlanBundle {
        conflict_policy: policy,
        groups: group_plans,
        hosts: host_plans,
        warnings,
        hosts_renamed,
    };
    let _ = store;
    Ok(ImportExecution { preview, plan })
}

pub fn apply_import(
    store: &SqliteStore,
    execution: &ImportExecution,
    request_id: skein_types::RequestId,
    actor: String,
    idempotency_key: Option<String>,
    request_params: &serde_json::Value,
) -> SkeinResult<HostImportOutcome> {
    if execution.preview.would_fail {
        return Err(SkeinError::conflict(format!(
            "import contains {} conflicts under conflict_policy=fail",
            execution.preview.conflicts.len()
        ))
        .with_details(json!({ "conflicts": execution.preview.conflicts })));
    }
    let meta = MutationMeta {
        method: "host.import".to_owned(),
        request_id,
        actor,
        idempotency_key,
        request_hash: compute_request_hash("host.import", request_params),
        at: Utc::now(),
    };
    store.apply_host_import(&execution.plan, &meta)
}

pub fn preview_for(mut execution: ImportExecution, dry_run: bool) -> HostImportPreview {
    execution.preview.dry_run = dry_run;
    execution.preview
}

pub fn import_meta_context(
    request_id: skein_types::RequestId,
    actor: String,
    dry_run: bool,
    idempotency_key: Option<String>,
    request_params: &serde_json::Value,
) -> MutationContext {
    MutationContext::new(
        request_id,
        actor,
        dry_run,
        idempotency_key,
        compute_request_hash("host.import", request_params),
    )
}

#[derive(Debug, Clone)]
struct ImportHostCandidate {
    source: ExportedHost,
    target_id: HostId,
    draft: HostDraft,
    action: ImportWriteAction,
    existing_revision: Option<u64>,
    renamed_to: Option<String>,
    conflicted: bool,
}

fn list_all_hosts(hosts: &HostService) -> SkeinResult<Vec<Host>> {
    let mut all = Vec::new();
    let mut offset = 0_u32;
    loop {
        let page = hosts.list(HostListQuery {
            limit: 200,
            offset,
            ..HostListQuery::default()
        })?;
        let fetched = page.items.len();
        all.extend(page.items);
        offset = offset.saturating_add(fetched as u32);
        if fetched == 0 || offset >= page.total {
            break;
        }
    }
    Ok(all)
}

fn validate_import_credentials(
    vault: &dyn CredentialVault,
    draft: &HostDraft,
    allow_missing: bool,
    warnings: &mut Vec<HostImportWarning>,
) -> SkeinResult<()> {
    if let Some(reference) = &draft.credential_ref {
        match vault.metadata(reference) {
            Ok(metadata) => validate_host_credential_kind(metadata.kind)?,
            Err(error) if error.code == ErrorCode::CredentialNotFound && allow_missing => {
                warnings.push(missing_credential_warning(reference, "host", &draft.name));
            }
            Err(error) => return Err(with_host_name(error, &draft.name)),
        }
    }
    if let Some(reference) = &draft.proxy_credential_ref {
        match vault.metadata(reference) {
            Ok(metadata) => {
                if metadata.kind != CredentialKind::ProxyPassword {
                    return Err(SkeinError::validation(format!(
                        "host `{}` proxy_credential_ref {reference} must reference a proxy_password credential",
                        draft.name
                    )));
                }
            }
            Err(error) if error.code == ErrorCode::CredentialNotFound && allow_missing => {
                warnings.push(missing_credential_warning(reference, "proxy", &draft.name));
            }
            Err(error) => return Err(with_host_name(error, &draft.name)),
        }
    }
    Ok(())
}

fn missing_credential_warning(
    reference: &CredentialRef,
    kind: &str,
    host_name: &str,
) -> HostImportWarning {
    HostImportWarning {
        code: "credential_missing".to_owned(),
        message: format!(
            "{kind} credential reference {reference} was not found; the reference was preserved"
        ),
        host: Some(host_name.to_owned()),
    }
}

fn with_host_name(mut error: SkeinError, host_name: &str) -> SkeinError {
    let mut details = error.details.take().unwrap_or_else(|| json!({}));
    if let Some(object) = details.as_object_mut() {
        object.insert("host".to_owned(), json!(host_name));
    }
    error.details = Some(details);
    error
}

fn resolve_import_group(
    group_id: Option<&GroupId>,
    group_name: Option<&str>,
    group_map: &HashMap<GroupId, GroupId>,
    group_name_map: &HashMap<String, GroupId>,
    existing_groups_by_id: &HashMap<GroupId, Group>,
) -> SkeinResult<Option<GroupId>> {
    if let Some(group_id) = group_id {
        if let Some(mapped) = group_map.get(group_id) {
            return Ok(Some(mapped.clone()));
        }
        if existing_groups_by_id.contains_key(group_id) {
            return Ok(Some(group_id.clone()));
        }
    }
    if let Some(name) = group_name {
        if let Some(mapped) = group_name_map.get(&name.to_lowercase()) {
            return Ok(Some(mapped.clone()));
        }
        return Err(SkeinError::validation(format!(
            "host references group `{name}` which is not present in the import document or daemon"
        )));
    }
    if group_id.is_some() {
        return Err(SkeinError::validation(format!(
            "host references unknown group {}",
            group_id.map(ToString::to_string).unwrap_or_default()
        )));
    }
    Ok(None)
}

fn resolve_import_jumps(
    exported: &ExportedHost,
    host_map: &HashMap<HostId, HostId>,
    source_host_names: &HashMap<String, Vec<HostId>>,
    existing_hosts_by_id: &HashMap<HostId, Host>,
    existing_hosts_by_name: &HashMap<String, Vec<Host>>,
) -> SkeinResult<Vec<HostId>> {
    let mut resolved = Vec::with_capacity(exported.jump_host_ids.len());
    for (index, jump_id) in exported.jump_host_ids.iter().enumerate() {
        let target = if let Some(mapped) = host_map.get(jump_id) {
            mapped.clone()
        } else if existing_hosts_by_id.contains_key(jump_id) {
            jump_id.clone()
        } else if let Some(name) = exported.jump_host_names.get(index) {
            resolve_jump_by_name(name, host_map, source_host_names, existing_hosts_by_name)?
                .ok_or_else(|| {
                    SkeinError::validation(format!(
                        "host `{}` references jump host `{name}` which was not found",
                        exported.name
                    ))
                })?
        } else {
            return Err(SkeinError::validation(format!(
                "host `{}` references jump host {jump_id} which was not found",
                exported.name
            )));
        };
        if resolved.contains(&target) {
            return Err(SkeinError::validation(format!(
                "host `{}` lists the same jump host more than once",
                exported.name
            )));
        }
        resolved.push(target);
    }
    Ok(resolved)
}

fn resolve_jump_by_name(
    name: &str,
    host_map: &HashMap<HostId, HostId>,
    source_host_names: &HashMap<String, Vec<HostId>>,
    existing_hosts_by_name: &HashMap<String, Vec<Host>>,
) -> SkeinResult<Option<HostId>> {
    let lower = name.trim().to_lowercase();
    if let Some(source_ids) = source_host_names.get(&lower) {
        if source_ids.len() != 1 {
            return Err(SkeinError::validation(format!(
                "jump host name `{name}` is ambiguous in the import document"
            )));
        }
        if let Some(mapped) = host_map.get(&source_ids[0]) {
            return Ok(Some(mapped.clone()));
        }
    }
    if let Some(existing) = existing_hosts_by_name.get(&lower) {
        if existing.len() != 1 {
            return Err(SkeinError::validation(format!(
                "jump host name `{name}` is ambiguous in the daemon"
            )));
        }
        return Ok(Some(existing[0].id.clone()));
    }
    Ok(None)
}

fn validate_import_jump_graph(
    existing_hosts: &[Host],
    candidates: &[ImportHostCandidate],
) -> SkeinResult<()> {
    let mut graph: HashMap<HostId, Vec<HostId>> = existing_hosts
        .iter()
        .map(|host| (host.id.clone(), host.jump_host_ids.clone()))
        .collect();
    for candidate in candidates {
        graph.insert(
            candidate.target_id.clone(),
            candidate.draft.jump_host_ids.clone(),
        );
    }
    let mut state: HashMap<HostId, u8> = HashMap::new();
    for host_id in graph.keys() {
        if state.get(host_id).copied().unwrap_or(0) == 0 {
            detect_graph_cycle(host_id, &graph, &mut state, &mut Vec::new())?;
        }
    }
    Ok(())
}

fn detect_graph_cycle(
    node: &HostId,
    graph: &HashMap<HostId, Vec<HostId>>,
    state: &mut HashMap<HostId, u8>,
    path: &mut Vec<HostId>,
) -> SkeinResult<()> {
    state.insert(node.clone(), 1);
    path.push(node.clone());
    if let Some(neighbors) = graph.get(node) {
        for next in neighbors {
            match state.get(next).copied().unwrap_or(0) {
                0 => detect_graph_cycle(next, graph, state, path)?,
                1 => {
                    return Err(SkeinError::validation(
                        "import would create a jump_host_ids cycle",
                    )
                    .with_details(json!({
                        "cycle": path.iter().map(ToString::to_string).collect::<Vec<_>>(),
                        "next": next,
                    })));
                }
                _ => {}
            }
        }
    }
    path.pop();
    state.insert(node.clone(), 2);
    Ok(())
}

fn unique_name(base: &str, used_lowercase: &HashSet<String>) -> String {
    let mut index = 1_u32;
    loop {
        let suffix = if index == 1 {
            " (imported)".to_owned()
        } else {
            format!(" (imported {index})")
        };
        let candidate = format!("{base}{suffix}");
        if !used_lowercase.contains(&candidate.to_lowercase()) {
            return candidate;
        }
        index += 1;
    }
}

fn fresh_group_id(used: &HashSet<GroupId>) -> GroupId {
    loop {
        let id = GroupId::new();
        if !used.contains(&id) {
            return id;
        }
    }
}

fn fresh_host_id(used: &HashSet<HostId>) -> HostId {
    loop {
        let id = HostId::new();
        if !used.contains(&id) {
            return id;
        }
    }
}

fn is_supported_import_format(format: &str) -> bool {
    format == HOST_EXPORT_FORMAT || format == LEGACY_HOST_EXPORT_FORMAT
}

#[cfg(test)]
mod tests {
    use super::{HOST_EXPORT_FORMAT, LEGACY_HOST_EXPORT_FORMAT, is_supported_import_format};

    #[test]
    fn accepts_current_and_legacy_host_export_formats() {
        assert!(is_supported_import_format(HOST_EXPORT_FORMAT));
        assert!(is_supported_import_format(LEGACY_HOST_EXPORT_FORMAT));
        assert!(!is_supported_import_format("unknown.hosts"));
    }
}

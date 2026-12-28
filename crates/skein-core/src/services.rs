//! Application services for host and group configuration.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use serde::de::DeserializeOwned;
use serde_json::Value;
use skein_types::{
    DeleteResult, Group, GroupCreate, GroupId, GroupList, GroupRef, GroupUpdate, Host, HostCreate,
    HostDraft, HostId, HostListQuery, HostUpdate, Page, SkeinError, SkeinResult,
};

use crate::credentials::{CredentialVault, validate_host_credential_kind};
use crate::model::{GroupDraft, MutationContext};
use crate::ports::{EventPublisher, GroupRepository, HostRepository, MutationOutcome};
use crate::validation::{
    validate_group_draft, validate_host_draft, validate_host_list_query, validate_host_patch,
    validate_idempotency_key,
};

pub struct HostService {
    repository: Arc<dyn HostRepository>,
    groups: Arc<dyn GroupRepository>,
    events: Arc<dyn EventPublisher>,
    credentials: Arc<dyn CredentialVault>,
}

impl HostService {
    pub fn new(
        repository: Arc<dyn HostRepository>,
        groups: Arc<dyn GroupRepository>,
        events: Arc<dyn EventPublisher>,
        credentials: Arc<dyn CredentialVault>,
    ) -> Self {
        Self {
            repository,
            groups,
            events,
            credentials,
        }
    }

    pub fn list(&self, query: HostListQuery) -> SkeinResult<Page<Host>> {
        let query = validate_host_list_query(query)?;
        self.repository.list_hosts(&query)
    }

    pub fn get(&self, id: &HostId) -> SkeinResult<Host> {
        self.repository.get_host(id)
    }

    pub fn create(
        &self,
        input: HostCreate,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<Host>> {
        validate_context(ctx)?;
        if let Some(replayed) = self.lookup_replay::<Host>(ctx, "host.create")? {
            return Ok(MutationOutcome {
                value: replayed,
                replayed: true,
                event: None,
            });
        }

        let draft = validate_host_draft(input.into_draft())?;
        self.validate_credential(draft.credential_ref.as_ref())?;
        self.validate_proxy_credential(
            draft.proxy_credential_ref.as_ref(),
            draft.proxy_url.is_some(),
        )?;
        validate_jump_hosts(&self.repository, None, &draft.jump_host_ids)?;
        let group = self.resolve_group(draft.group_id.as_ref())?;

        if ctx.dry_run {
            let now = Utc::now();
            let preview = host_from_parts(HostId::new(), draft, group, 1, now, now);
            return Ok(MutationOutcome::fresh(preview, None));
        }

        let meta = ctx.meta("host.create");
        let outcome = self.repository.create_host(HostId::new(), draft, &meta)?;
        self.publish_if_new(&outcome);
        Ok(outcome)
    }

    pub fn update(
        &self,
        update: HostUpdate,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<Host>> {
        validate_context(ctx)?;
        validate_host_patch(&update.patch)?;
        if let Some(replayed) = self.lookup_replay::<Host>(ctx, "host.update")? {
            return Ok(MutationOutcome {
                value: replayed,
                replayed: true,
                event: None,
            });
        }

        let existing = self.repository.get_host(&update.id)?;
        let mut draft = existing.draft();
        update.patch.apply_to(&mut draft);
        let draft = validate_host_draft(draft)?;
        self.validate_credential(draft.credential_ref.as_ref())?;
        self.validate_proxy_credential(
            draft.proxy_credential_ref.as_ref(),
            draft.proxy_url.is_some(),
        )?;
        validate_jump_hosts(&self.repository, Some(&update.id), &draft.jump_host_ids)?;
        let group = self.resolve_group(draft.group_id.as_ref())?;

        if ctx.dry_run {
            let preview = host_from_parts(
                existing.id.clone(),
                draft,
                group,
                existing.revision + 1,
                existing.created_at,
                Utc::now(),
            );
            return Ok(MutationOutcome::fresh(preview, None));
        }

        let meta = ctx.meta("host.update");
        let outcome =
            self.repository
                .update_host(&update.id, draft, update.expected_revision, &meta)?;
        self.publish_if_new(&outcome);
        Ok(outcome)
    }

    pub fn delete(
        &self,
        id: HostId,
        expected_revision: Option<u64>,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<DeleteResult>> {
        validate_context(ctx)?;
        if let Some(replayed) = self.lookup_replay::<DeleteResult>(ctx, "host.delete")? {
            return Ok(MutationOutcome {
                value: replayed,
                replayed: true,
                event: None,
            });
        }

        let references = self.repository.hosts_referencing_jump_host(&id)?;
        if !references.is_empty() {
            return Err(
                SkeinError::conflict(format!("host {id} is still used as a jump host"))
                    .with_details(serde_json::json!({ "references": references })),
            );
        }

        if ctx.dry_run {
            let existing = self.repository.get_host(&id)?;
            if let Some(expected) = expected_revision
                && existing.revision != expected
            {
                return Err(SkeinError::conflict(format!(
                    "revision mismatch: expected {expected}, current {}",
                    existing.revision
                ))
                .with_details(serde_json::json!({
                    "current_revision": existing.revision,
                    "expected_revision": expected
                })));
            }
            return Ok(MutationOutcome::fresh(
                DeleteResult {
                    id: id.to_string(),
                    deleted: true,
                },
                None,
            ));
        }

        let meta = ctx.meta("host.delete");
        let outcome = self.repository.delete_host(&id, expected_revision, &meta)?;
        self.publish_if_new(&outcome);
        Ok(outcome)
    }

    fn resolve_group(&self, group_id: Option<&GroupId>) -> SkeinResult<Option<GroupRef>> {
        let Some(group_id) = group_id else {
            return Ok(None);
        };
        let group = self.groups.get_group(group_id)?;
        Ok(Some(GroupRef {
            id: group.id,
            name: group.name,
        }))
    }

    fn validate_credential(
        &self,
        reference: Option<&skein_types::CredentialRef>,
    ) -> SkeinResult<()> {
        let Some(reference) = reference else {
            return Ok(());
        };
        let metadata = self.credentials.metadata(reference)?;
        validate_host_credential_kind(metadata.kind)
    }

    fn validate_proxy_credential(
        &self,
        reference: Option<&skein_types::CredentialRef>,
        has_proxy: bool,
    ) -> SkeinResult<()> {
        let Some(reference) = reference else {
            return Ok(());
        };
        if !has_proxy {
            return Err(SkeinError::validation(
                "proxy_credential_ref requires proxy_url",
            ));
        }
        let metadata = self.credentials.metadata(reference)?;
        if metadata.kind != skein_types::CredentialKind::ProxyPassword {
            return Err(SkeinError::validation(format!(
                "credential {reference} has kind {} but proxy_credential_ref requires proxy_password",
                metadata.kind.as_str()
            )));
        }
        Ok(())
    }

    fn lookup_replay<T: DeserializeOwned>(
        &self,
        ctx: &MutationContext,
        method: &str,
    ) -> SkeinResult<Option<T>> {
        if ctx.dry_run {
            return Ok(None);
        }
        let Some(key) = &ctx.idempotency_key else {
            return Ok(None);
        };
        match self
            .repository
            .lookup_idempotency(key, method, &ctx.request_hash)?
        {
            Some(value) => deserialize_cached(value).map(Some),
            None => Ok(None),
        }
    }

    fn publish_if_new<T>(&self, outcome: &MutationOutcome<T>) {
        if !outcome.replayed
            && let Some(event) = &outcome.event
        {
            self.events.publish(event.clone());
        }
    }
}

fn validate_context(ctx: &MutationContext) -> SkeinResult<()> {
    if let Some(key) = &ctx.idempotency_key {
        validate_idempotency_key(key)?;
    }
    Ok(())
}

fn deserialize_cached<T: DeserializeOwned>(value: Value) -> SkeinResult<T> {
    serde_json::from_value(value).map_err(|error| {
        SkeinError::internal(format!("stored idempotent result is invalid: {error}"))
    })
}

fn validate_jump_hosts(
    repository: &Arc<dyn HostRepository>,
    current: Option<&HostId>,
    jump_ids: &[HostId],
) -> SkeinResult<()> {
    if let Some(current) = current
        && jump_ids.iter().any(|id| id == current)
    {
        return Err(SkeinError::validation(
            "a host cannot include itself in jump_host_ids",
        ));
    }
    for jump_id in jump_ids {
        let jump = repository.get_host(jump_id).map_err(|error| {
            if error.code == skein_types::ErrorCode::NotFound {
                SkeinError::validation(format!("jump host {jump_id} does not exist"))
                    .with_details(serde_json::json!({ "jump_host_id": jump_id }))
            } else {
                error
            }
        })?;
        let mut visiting = HashSet::from([jump.id.clone()]);
        let mut path = vec![jump.id.to_string()];
        detect_jump_cycle(
            repository,
            current,
            &jump.jump_host_ids,
            &mut visiting,
            &mut path,
        )?;
    }
    Ok(())
}

fn detect_jump_cycle(
    repository: &Arc<dyn HostRepository>,
    current: Option<&HostId>,
    jump_ids: &[HostId],
    visiting: &mut HashSet<HostId>,
    path: &mut Vec<String>,
) -> SkeinResult<()> {
    for next_id in jump_ids {
        if current.is_some_and(|id| id == next_id) || visiting.contains(next_id) {
            return Err(
                SkeinError::validation("jump_host_ids must not contain a cycle").with_details(
                    serde_json::json!({
                        "cycle": path.clone(),
                        "next": next_id,
                    }),
                ),
            );
        }
        let next = repository.get_host(next_id).map_err(|error| {
            if error.code == skein_types::ErrorCode::NotFound {
                SkeinError::validation(format!("jump host {next_id} does not exist"))
            } else {
                error
            }
        })?;
        visiting.insert(next.id.clone());
        path.push(next.id.to_string());
        detect_jump_cycle(repository, current, &next.jump_host_ids, visiting, path)?;
        path.pop();
        visiting.remove(&next.id);
    }
    Ok(())
}

fn host_from_parts(
    id: HostId,
    draft: HostDraft,
    group: Option<GroupRef>,
    revision: u64,
    created_at: chrono::DateTime<Utc>,
    updated_at: chrono::DateTime<Utc>,
) -> Host {
    Host {
        id,
        name: draft.name,
        hostname: draft.hostname,
        port: draft.port,
        username: draft.username,
        description: draft.description,
        group,
        tags: draft.tags,
        credential_ref: draft.credential_ref,
        network_node_id: draft.network_node_id,
        proxy_url: draft.proxy_url,
        proxy_credential_ref: draft.proxy_credential_ref,
        jump_host_ids: draft.jump_host_ids,
        connect_timeout_ms: draft.connect_timeout_ms,
        keepalive_interval_s: draft.keepalive_interval_s,
        keepalive_max_misses: draft.keepalive_max_misses,
        encoding: draft.encoding,
        host_key_policy: draft.host_key_policy,
        known_hosts_path: draft.known_hosts_path,
        host_key_pin: draft.host_key_pin,
        ssh_algorithms: draft.ssh_algorithms,
        reconnect_enabled: draft.reconnect_enabled,
        reconnect_max_attempts: draft.reconnect_max_attempts,
        reconnect_initial_delay_ms: draft.reconnect_initial_delay_ms,
        reconnect_max_delay_ms: draft.reconnect_max_delay_ms,
        revision,
        created_at,
        updated_at,
    }
}

pub struct GroupService {
    repository: Arc<dyn GroupRepository>,
    events: Arc<dyn EventPublisher>,
}

impl GroupService {
    pub fn new(repository: Arc<dyn GroupRepository>, events: Arc<dyn EventPublisher>) -> Self {
        Self { repository, events }
    }

    pub fn list(&self) -> SkeinResult<GroupList> {
        self.repository.list_groups()
    }

    pub fn get(&self, id: &GroupId) -> SkeinResult<Group> {
        self.repository.get_group(id)
    }

    pub fn create(
        &self,
        input: GroupCreate,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<Group>> {
        validate_context(ctx)?;
        if let Some(replayed) = self.lookup_replay::<Group>(ctx, "group.create")? {
            return Ok(MutationOutcome {
                value: replayed,
                replayed: true,
                event: None,
            });
        }
        let draft = validate_group_draft(GroupDraft {
            name: input.name,
            description: input.description,
            sort_order: input.sort_order.unwrap_or(0),
        })?;
        if ctx.dry_run {
            let now = Utc::now();
            return Ok(MutationOutcome::fresh(
                Group {
                    id: GroupId::new(),
                    name: draft.name,
                    description: draft.description,
                    sort_order: draft.sort_order,
                    host_count: 0,
                    revision: 1,
                    created_at: now,
                    updated_at: now,
                },
                None,
            ));
        }

        let meta = ctx.meta("group.create");
        let outcome = self.repository.create_group(GroupId::new(), draft, &meta)?;
        self.publish_if_new(&outcome);
        Ok(outcome)
    }

    pub fn update(
        &self,
        update: GroupUpdate,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<Group>> {
        validate_context(ctx)?;
        if update.patch.name.is_none()
            && update.patch.description.is_none()
            && update.patch.sort_order.is_none()
        {
            return Err(SkeinError::validation(
                "patch must contain at least one field",
            ));
        }
        if let Some(replayed) = self.lookup_replay::<Group>(ctx, "group.update")? {
            return Ok(MutationOutcome {
                value: replayed,
                replayed: true,
                event: None,
            });
        }

        let existing = self.repository.get_group(&update.id)?;
        let current_draft = GroupDraft {
            name: existing.name.clone(),
            description: existing.description.clone(),
            sort_order: existing.sort_order,
        };
        let draft = validate_group_draft(GroupDraft::from_patch(&current_draft, &update.patch))?;

        if ctx.dry_run {
            return Ok(MutationOutcome::fresh(
                Group {
                    id: existing.id,
                    name: draft.name,
                    description: draft.description,
                    sort_order: draft.sort_order,
                    host_count: existing.host_count,
                    revision: existing.revision + 1,
                    created_at: existing.created_at,
                    updated_at: Utc::now(),
                },
                None,
            ));
        }

        let meta = ctx.meta("group.update");
        let outcome =
            self.repository
                .update_group(&update.id, draft, update.expected_revision, &meta)?;
        self.publish_if_new(&outcome);
        Ok(outcome)
    }

    pub fn delete(
        &self,
        id: GroupId,
        expected_revision: Option<u64>,
        ctx: &MutationContext,
    ) -> SkeinResult<MutationOutcome<DeleteResult>> {
        validate_context(ctx)?;
        if let Some(replayed) = self.lookup_replay::<DeleteResult>(ctx, "group.delete")? {
            return Ok(MutationOutcome {
                value: replayed,
                replayed: true,
                event: None,
            });
        }
        if ctx.dry_run {
            let existing = self.repository.get_group(&id)?;
            if let Some(expected) = expected_revision
                && existing.revision != expected
            {
                return Err(SkeinError::conflict(format!(
                    "revision mismatch: expected {expected}, current {}",
                    existing.revision
                )));
            }
            return Ok(MutationOutcome::fresh(
                DeleteResult {
                    id: id.to_string(),
                    deleted: true,
                },
                None,
            ));
        }

        let meta = ctx.meta("group.delete");
        let outcome = self
            .repository
            .delete_group(&id, expected_revision, &meta)?;
        self.publish_if_new(&outcome);
        Ok(outcome)
    }

    fn lookup_replay<T: DeserializeOwned>(
        &self,
        ctx: &MutationContext,
        method: &str,
    ) -> SkeinResult<Option<T>> {
        if ctx.dry_run {
            return Ok(None);
        }
        let Some(key) = &ctx.idempotency_key else {
            return Ok(None);
        };
        match self
            .repository
            .lookup_idempotency(key, method, &ctx.request_hash)?
        {
            Some(value) => deserialize_cached(value).map(Some),
            None => Ok(None),
        }
    }

    fn publish_if_new<T>(&self, outcome: &MutationOutcome<T>) {
        if !outcome.replayed
            && let Some(event) = &outcome.event
        {
            self.events.publish(event.clone());
        }
    }
}

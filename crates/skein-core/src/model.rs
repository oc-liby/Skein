//! Application-layer helper models.

use chrono::Utc;
use serde::{Deserialize, Serialize};

use skein_types::{GroupPatch, RequestId};

use crate::ports::MutationMeta;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupDraft {
    pub name: String,
    pub description: Option<String>,
    pub sort_order: i32,
}

impl GroupDraft {
    /// Applies a wire patch literally; validation happens in one place via
    /// `validate_group_draft` after the patch is applied.
    pub fn from_patch(current: &GroupDraft, patch: &GroupPatch) -> Self {
        let mut next = current.clone();
        if let Some(name) = &patch.name {
            next.name = name.clone();
        }
        if let Some(description) = &patch.description {
            next.description = description.clone();
        }
        if let Some(sort_order) = patch.sort_order {
            next.sort_order = sort_order;
        }
        next
    }
}

/// Caller-supplied metadata for one mutable command.
#[derive(Debug, Clone)]
pub struct MutationContext {
    pub request_id: RequestId,
    pub actor: String,
    pub dry_run: bool,
    pub idempotency_key: Option<String>,
    pub request_hash: String,
}

impl MutationContext {
    pub fn new(
        request_id: RequestId,
        actor: impl Into<String>,
        dry_run: bool,
        idempotency_key: Option<String>,
        request_hash: impl Into<String>,
    ) -> Self {
        Self {
            request_id,
            actor: actor.into(),
            dry_run,
            idempotency_key,
            request_hash: request_hash.into(),
        }
    }

    pub fn meta(&self, method: &str) -> MutationMeta {
        MutationMeta {
            method: method.to_owned(),
            request_id: self.request_id.clone(),
            actor: self.actor.clone(),
            idempotency_key: self.idempotency_key.clone(),
            request_hash: self.request_hash.clone(),
            at: Utc::now(),
        }
    }
}

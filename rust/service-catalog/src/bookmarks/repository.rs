use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use async_trait::async_trait;

use dataviz_service_core::{ServiceError, ServiceResult};

use crate::bookmarks::models::{
    BookmarkCreateParams, BookmarkRecord, BookmarkUpdateParams, BookmarkVisibility, Patch,
    bookmark_validation_error, default_bookmark_limit_error, validate_bookmark_limit,
    validate_visibility_and_recipients,
};

#[async_trait]
pub trait BookmarkRepository: Send + Sync {
    async fn bookmark_list(
        &self,
        tenant_id: &str,
        version_id: &str,
        principal_id: &str,
        include_shared: bool,
        limit: i64,
    ) -> ServiceResult<Vec<BookmarkRecord>>;

    async fn bookmark_get(
        &self,
        tenant_id: &str,
        version_id: &str,
        bookmark_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Option<BookmarkRecord>>;

    async fn bookmark_create(
        &self,
        tenant_id: &str,
        params: BookmarkCreateParams,
    ) -> ServiceResult<BookmarkRecord>;

    async fn bookmark_update(
        &self,
        tenant_id: &str,
        params: BookmarkUpdateParams,
    ) -> ServiceResult<Option<BookmarkRecord>>;

    async fn bookmark_delete(
        &self,
        tenant_id: &str,
        version_id: &str,
        bookmark_id: &str,
        owner_principal_id: &str,
    ) -> ServiceResult<bool>;
}

#[derive(Default)]
struct InMemoryBookmarkState {
    records: BTreeMap<(String, String), BookmarkRecord>,
    versions: BTreeMap<(String, String), String>,
    version_row_security: BTreeMap<(String, String), Option<bool>>,
    readable: BTreeSet<(String, String, String)>,
    suspended_tenants: BTreeSet<String>,
}

impl InMemoryBookmarkState {
    fn readable_project_id(
        &self,
        tenant_id: &str,
        principal_id: &str,
        version_id: &str,
    ) -> Option<String> {
        if self.suspended_tenants.contains(tenant_id) {
            return None;
        }
        if !self.readable.contains(&(
            tenant_id.to_owned(),
            principal_id.to_owned(),
            version_id.to_owned(),
        )) {
            return None;
        }
        self.versions
            .get(&(tenant_id.to_owned(), version_id.to_owned()))
            .cloned()
    }

    fn version_has_row_security(&self, tenant_id: &str, version_id: &str) -> Option<bool> {
        self.version_row_security
            .get(&(tenant_id.to_owned(), version_id.to_owned()))
            .copied()
            .flatten()
    }

    fn require_readable_recipients(
        &self,
        tenant_id: &str,
        version_id: &str,
        recipients: &[String],
    ) -> ServiceResult<()> {
        for recipient in recipients {
            if self
                .readable_project_id(tenant_id, recipient, version_id)
                .is_none()
            {
                return Err(bookmark_validation_error("Invalid shared_with recipient."));
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct InMemoryBookmarkRepository {
    state: Mutex<InMemoryBookmarkState>,
}

impl InMemoryBookmarkRepository {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_state(&self) -> ServiceResult<std::sync::MutexGuard<'_, InMemoryBookmarkState>> {
        self.state
            .lock()
            .map_err(|_| ServiceError::internal("bookmark memory lock poisoned"))
    }

    pub fn register_version(
        &self,
        tenant_id: impl Into<String>,
        project_id: impl Into<String>,
        version_id: impl Into<String>,
    ) {
        if let Ok(mut guard) = self.state.lock() {
            let tenant = tenant_id.into();
            let version = version_id.into();
            guard
                .versions
                .insert((tenant.clone(), version.clone()), project_id.into());
            guard
                .version_row_security
                .entry((tenant, version))
                .or_insert(Some(false));
        }
    }

    pub fn set_version_row_security(
        &self,
        tenant_id: impl Into<String>,
        version_id: impl Into<String>,
        has_row_security: Option<bool>,
    ) {
        if let Ok(mut guard) = self.state.lock() {
            guard
                .version_row_security
                .insert((tenant_id.into(), version_id.into()), has_row_security);
        }
    }

    pub fn grant_version_read(
        &self,
        tenant_id: impl Into<String>,
        principal_id: impl Into<String>,
        version_id: impl Into<String>,
    ) {
        if let Ok(mut guard) = self.state.lock() {
            guard
                .readable
                .insert((tenant_id.into(), principal_id.into(), version_id.into()));
        }
    }

    pub fn revoke_version_read(&self, tenant_id: &str, principal_id: &str, version_id: &str) {
        if let Ok(mut guard) = self.state.lock() {
            guard.readable.remove(&(
                tenant_id.to_owned(),
                principal_id.to_owned(),
                version_id.to_owned(),
            ));
        }
    }

    pub fn suspend_tenant(&self, tenant_id: impl Into<String>) {
        if let Ok(mut guard) = self.state.lock() {
            guard.suspended_tenants.insert(tenant_id.into());
        }
    }
}

#[async_trait]
impl BookmarkRepository for InMemoryBookmarkRepository {
    async fn bookmark_list(
        &self,
        tenant_id: &str,
        version_id: &str,
        principal_id: &str,
        include_shared: bool,
        limit: i64,
    ) -> ServiceResult<Vec<BookmarkRecord>> {
        let clean_limit = validate_bookmark_limit(limit)?;
        let guard = self.lock_state()?;
        let Some(project_id) = guard.readable_project_id(tenant_id, principal_id, version_id)
        else {
            return Err(ServiceError::access_denied());
        };
        let row_security = guard.version_has_row_security(tenant_id, version_id);
        let mut matches: Vec<BookmarkRecord> = guard
            .records
            .values()
            .filter(|record| {
                record.tenant_id == tenant_id
                    && record.project_id == project_id
                    && record.version_id == version_id
                    && (record.owner_principal_id == principal_id
                        || (include_shared
                            && (record.visibility == BookmarkVisibility::Version
                                || (record.visibility == BookmarkVisibility::Shared
                                    && record.shared_with.iter().any(|r| r == principal_id)))))
            })
            .cloned()
            .map(|mut record| {
                record.version_has_row_security = row_security;
                record
            })
            .collect();
        matches.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        matches.truncate(clean_limit as usize);
        Ok(matches)
    }

    async fn bookmark_get(
        &self,
        tenant_id: &str,
        version_id: &str,
        bookmark_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Option<BookmarkRecord>> {
        let guard = self.lock_state()?;
        let Some(project_id) = guard.readable_project_id(tenant_id, principal_id, version_id)
        else {
            return Err(ServiceError::access_denied());
        };
        let Some(record) = guard
            .records
            .get(&(tenant_id.to_owned(), bookmark_id.to_owned()))
        else {
            return Ok(None);
        };
        if record.project_id != project_id || record.version_id != version_id {
            return Ok(None);
        }
        let visible = record.owner_principal_id == principal_id
            || record.visibility == BookmarkVisibility::Version
            || (record.visibility == BookmarkVisibility::Shared
                && record.shared_with.iter().any(|r| r == principal_id));
        if visible {
            let mut found = record.clone();
            found.version_has_row_security = guard.version_has_row_security(tenant_id, version_id);
            Ok(Some(found))
        } else {
            Ok(None)
        }
    }

    async fn bookmark_create(
        &self,
        tenant_id: &str,
        params: BookmarkCreateParams,
    ) -> ServiceResult<BookmarkRecord> {
        if params.max_per_owner < 1 {
            return Err(default_bookmark_limit_error());
        }
        let (clean_visibility, clean_recipients) = validate_visibility_and_recipients(
            params.visibility,
            &params.shared_with,
            &params.owner_principal_id,
        )?;
        let mut guard = self.lock_state()?;
        let Some(resolved_project_id) =
            guard.readable_project_id(tenant_id, &params.owner_principal_id, &params.version_id)
        else {
            return Err(ServiceError::access_denied());
        };
        if params
            .project_id
            .as_deref()
            .is_some_and(|pid| pid != resolved_project_id)
        {
            return Err(ServiceError::access_denied());
        }
        if clean_visibility == BookmarkVisibility::Shared {
            guard.require_readable_recipients(tenant_id, &params.version_id, &clean_recipients)?;
        }
        let key = (tenant_id.to_owned(), params.bookmark_id.clone());
        if guard.records.contains_key(&key) {
            return Err(bookmark_validation_error("Duplicate bookmark identifier."));
        }
        let existing_count = guard
            .records
            .values()
            .filter(|record| {
                record.tenant_id == tenant_id
                    && record.project_id == resolved_project_id
                    && record.version_id == params.version_id
                    && record.owner_principal_id == params.owner_principal_id
            })
            .count() as i64;
        if existing_count >= params.max_per_owner {
            return Err(default_bookmark_limit_error());
        }
        let row_security = guard.version_has_row_security(tenant_id, &params.version_id);
        let record = BookmarkRecord {
            id: params.bookmark_id,
            tenant_id: tenant_id.to_owned(),
            project_id: resolved_project_id,
            version_id: params.version_id,
            owner_principal_id: params.owner_principal_id,
            name: params.name,
            description: params.description,
            visibility: clean_visibility,
            shared_with: clean_recipients,
            state: params.state,
            version_has_row_security: row_security,
            created_at: params.now,
            updated_at: params.now,
        };
        guard.records.insert(key, record.clone());
        Ok(record)
    }

    async fn bookmark_update(
        &self,
        tenant_id: &str,
        params: BookmarkUpdateParams,
    ) -> ServiceResult<Option<BookmarkRecord>> {
        let mut guard = self.lock_state()?;
        let Some(resolved_project_id) =
            guard.readable_project_id(tenant_id, &params.owner_principal_id, &params.version_id)
        else {
            return Err(ServiceError::access_denied());
        };
        let key = (tenant_id.to_owned(), params.bookmark_id.clone());
        let Some(existing) = guard.records.get(&key).cloned() else {
            return Ok(None);
        };
        if existing.project_id != resolved_project_id
            || existing.version_id != params.version_id
            || existing.owner_principal_id != params.owner_principal_id
        {
            return Ok(None);
        }
        let next_name = match params.name {
            Patch::Unset => existing.name.clone(),
            Patch::Value(name) => name,
        };
        let next_description = match params.description {
            Patch::Unset => existing.description.clone(),
            Patch::Value(description) => description,
        };
        let next_state = match params.state {
            Patch::Unset => existing.state.clone(),
            Patch::Value(state) => state,
        };
        let visibility_changed = !params.visibility.is_unset();
        let shared_changed = !params.shared_with.is_unset();
        let next_visibility_raw = match params.visibility {
            Patch::Unset => existing.visibility,
            Patch::Value(v) => v,
        };
        let next_shared_raw = match params.shared_with {
            Patch::Value(list) => list,
            Patch::Unset
                if visibility_changed && next_visibility_raw != BookmarkVisibility::Shared =>
            {
                Vec::new()
            }
            Patch::Unset => existing.shared_with.clone(),
        };
        let (next_visibility, next_recipients) = validate_visibility_and_recipients(
            next_visibility_raw,
            &next_shared_raw,
            &params.owner_principal_id,
        )?;
        if (visibility_changed || shared_changed) && next_visibility == BookmarkVisibility::Shared {
            guard.require_readable_recipients(tenant_id, &params.version_id, &next_recipients)?;
        }
        let effective_now = params.now.max(existing.created_at).max(existing.updated_at);
        let row_security = guard.version_has_row_security(tenant_id, &params.version_id);
        let updated = BookmarkRecord {
            id: existing.id,
            tenant_id: existing.tenant_id,
            project_id: existing.project_id,
            version_id: existing.version_id,
            owner_principal_id: existing.owner_principal_id,
            name: next_name,
            description: next_description,
            visibility: next_visibility,
            shared_with: next_recipients,
            state: next_state,
            version_has_row_security: row_security,
            created_at: existing.created_at,
            updated_at: effective_now,
        };
        guard.records.insert(key, updated.clone());
        Ok(Some(updated))
    }

    async fn bookmark_delete(
        &self,
        tenant_id: &str,
        version_id: &str,
        bookmark_id: &str,
        owner_principal_id: &str,
    ) -> ServiceResult<bool> {
        let mut guard = self.lock_state()?;
        let Some(resolved_project_id) =
            guard.readable_project_id(tenant_id, owner_principal_id, version_id)
        else {
            return Err(ServiceError::access_denied());
        };
        let key = (tenant_id.to_owned(), bookmark_id.to_owned());
        let Some(existing) = guard.records.get(&key) else {
            return Ok(false);
        };
        if existing.project_id != resolved_project_id
            || existing.version_id != version_id
            || existing.owner_principal_id != owner_principal_id
        {
            return Ok(false);
        }
        guard.records.remove(&key);
        Ok(true)
    }
}

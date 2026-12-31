use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use uuid::Uuid;

use dataviz_service_core::{Principal, Scope, ServiceError, ServiceResult};

use crate::bookmarks::models::{
    BookmarkCreateParams, BookmarkRecord, BookmarkUpdateParams, BookmarkView, BookmarkVisibility,
    MAX_BOOKMARKS_PER_USER_VERSION, MAX_SHARED_RECIPIENTS, Patch, bookmark_validation_error,
    clean_identifier, validate_bookmark_limit, validate_visibility_and_recipients,
};
use crate::bookmarks::repository::BookmarkRepository;
use crate::bookmarks::validation::{
    clean_optional_description, clean_text, validate_bookmark_id, validate_bookmark_state,
};

pub type ClockFn = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

const ROW_SECURITY_SAFE_STATE_KEYS: [&str; 2] = ["schema_version", "target_page_id"];

fn redact_state_for_row_security(state: Map<String, Value>) -> Map<String, Value> {
    state
        .into_iter()
        .filter(|(key, value)| {
            ROW_SECURITY_SAFE_STATE_KEYS.contains(&key.as_str()) && value.is_string()
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct BookmarkCreateRequest {
    pub name: String,
    pub state: Map<String, Value>,
    pub description: Option<String>,
    pub visibility: BookmarkVisibility,
    pub shared_with: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct BookmarkUpdateRequest {
    pub expected_updated_at: Option<DateTime<Utc>>,
    pub name: Patch<String>,
    pub description: Patch<Option<String>>,
    pub state: Patch<Map<String, Value>>,
    pub visibility: Patch<BookmarkVisibility>,
    pub shared_with: Patch<Vec<String>>,
}

pub struct BookmarkService {
    repository: Arc<dyn BookmarkRepository>,
    clock: ClockFn,
    max_per_owner_version: i64,
}

impl BookmarkService {
    pub fn new(repository: Arc<dyn BookmarkRepository>) -> Self {
        Self {
            repository,
            clock: Arc::new(Utc::now),
            max_per_owner_version: MAX_BOOKMARKS_PER_USER_VERSION,
        }
    }

    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_max_per_owner_version(mut self, max_per_owner_version: i64) -> ServiceResult<Self> {
        if max_per_owner_version < 1 {
            return Err(ServiceError::bad_request(
                "max_per_owner_version must be a positive integer.",
            ));
        }
        self.max_per_owner_version = max_per_owner_version;
        Ok(self)
    }

    fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    fn validate_principal_and_version(
        &self,
        principal: &Principal,
        version_id: &str,
    ) -> ServiceResult<String> {
        clean_identifier(&principal.tenant_id, "tenant_id", 128)
            .map_err(|_| ServiceError::access_denied())?;
        clean_identifier(&principal.id, "principal_id", 200)
            .map_err(|_| ServiceError::access_denied())?;
        if principal.is_expired(self.now()) {
            return Err(ServiceError::access_denied());
        }
        let has_scope = principal.scopes.contains(&Scope::Admin)
            || principal.scopes.contains(&Scope::Write)
            || principal.scopes.contains(&Scope::Read);
        if !has_scope {
            return Err(ServiceError::access_denied());
        }
        clean_identifier(version_id, "version_id", 200)
    }

    fn can_view_record(record: &BookmarkRecord, principal: &Principal, version_id: &str) -> bool {
        if record.tenant_id != principal.tenant_id || record.version_id != version_id {
            return false;
        }
        if record.owner_principal_id == principal.id {
            return true;
        }
        if record.visibility == BookmarkVisibility::Version {
            return true;
        }
        record.visibility == BookmarkVisibility::Shared
            && record.shared_with.iter().any(|r| r == &principal.id)
    }

    fn to_view(record: BookmarkRecord, principal: &Principal) -> BookmarkView {
        let is_owner = record.owner_principal_id == principal.id;
        let values_withheld = !is_owner && record.version_has_row_security.unwrap_or(true);
        let state = if values_withheld {
            redact_state_for_row_security(record.state)
        } else {
            record.state
        };
        BookmarkView {
            id: record.id,
            version_id: record.version_id,
            project_id: record.project_id,
            owner_principal_id: record.owner_principal_id,
            is_owner,
            name: record.name,
            description: record.description,
            visibility: record.visibility,
            shared_with: if is_owner {
                record.shared_with
            } else {
                Vec::new()
            },
            state,
            values_withheld,
            created_at: record.created_at,
            updated_at: record.updated_at,
        }
    }

    pub async fn list_bookmarks(
        &self,
        principal: &Principal,
        version_id: &str,
        include_shared: bool,
        limit: i64,
    ) -> ServiceResult<Vec<BookmarkView>> {
        let clean_version_id = self.validate_principal_and_version(principal, version_id)?;
        let clean_limit = validate_bookmark_limit(limit)?;
        let rows = self
            .repository
            .bookmark_list(
                &principal.tenant_id,
                &clean_version_id,
                &principal.id,
                include_shared,
                clean_limit,
            )
            .await?;
        Ok(rows
            .into_iter()
            .filter(|record| Self::can_view_record(record, principal, &clean_version_id))
            .map(|record| Self::to_view(record, principal))
            .collect())
    }

    pub async fn get_bookmark(
        &self,
        principal: &Principal,
        version_id: &str,
        bookmark_id: &str,
    ) -> ServiceResult<BookmarkView> {
        let clean_version_id = self.validate_principal_and_version(principal, version_id)?;
        let clean_id = validate_bookmark_id(bookmark_id)?;
        let record = self
            .repository
            .bookmark_get(
                &principal.tenant_id,
                &clean_version_id,
                &clean_id,
                &principal.id,
            )
            .await?;
        let Some(record) =
            record.filter(|r| Self::can_view_record(r, principal, &clean_version_id))
        else {
            return Err(ServiceError::access_denied());
        };
        Ok(Self::to_view(record, principal))
    }

    pub async fn create_bookmark(
        &self,
        principal: &Principal,
        version_id: &str,
        request: BookmarkCreateRequest,
    ) -> ServiceResult<BookmarkView> {
        let clean_version_id = self.validate_principal_and_version(principal, version_id)?;
        let clean_name = clean_text(Some(&Value::String(request.name)), 1, 120, "name")?;
        let clean_description = clean_optional_description(request.description.as_deref())?;
        let (clean_visibility, clean_recipients) = validate_visibility_and_recipients(
            request.visibility,
            &request.shared_with,
            &principal.id,
        )?;
        let clean_state = validate_bookmark_state(&request.state)?;
        let bookmark_id = format!("bm_{}", Uuid::new_v4().simple());
        let record = self
            .repository
            .bookmark_create(
                &principal.tenant_id,
                BookmarkCreateParams {
                    bookmark_id: bookmark_id.clone(),
                    version_id: clean_version_id.clone(),
                    owner_principal_id: principal.id.clone(),
                    name: clean_name,
                    description: clean_description,
                    visibility: clean_visibility,
                    shared_with: clean_recipients,
                    state: clean_state,
                    now: self.now(),
                    project_id: None,
                    max_per_owner: self.max_per_owner_version,
                },
            )
            .await?;
        tracing::info!(
            tenant = %principal.tenant_id,
            version = %clean_version_id,
            bookmark = %bookmark_id,
            owner = %principal.id,
            visibility = clean_visibility.as_str(),
            "bookmark_created"
        );
        Ok(Self::to_view(record, principal))
    }

    pub async fn update_bookmark(
        &self,
        principal: &Principal,
        version_id: &str,
        bookmark_id: &str,
        request: BookmarkUpdateRequest,
    ) -> ServiceResult<BookmarkView> {
        let clean_version_id = self.validate_principal_and_version(principal, version_id)?;
        let clean_id = validate_bookmark_id(bookmark_id)?;
        if request.name.is_unset()
            && request.description.is_unset()
            && request.state.is_unset()
            && request.visibility.is_unset()
            && request.shared_with.is_unset()
        {
            return Err(bookmark_validation_error(
                "At least one bookmark field must be updated.",
            ));
        }

        let next_name = match request.name {
            Patch::Unset => Patch::Unset,
            Patch::Value(name) => {
                Patch::Value(clean_text(Some(&Value::String(name)), 1, 120, "name")?)
            }
        };
        let next_description = match request.description {
            Patch::Unset => Patch::Unset,
            Patch::Value(desc) => Patch::Value(clean_optional_description(desc.as_deref())?),
        };
        let next_state = match request.state {
            Patch::Unset => Patch::Unset,
            Patch::Value(state) => Patch::Value(validate_bookmark_state(&state)?),
        };
        let mut next_visibility = request.visibility;
        let mut next_shared = match request.shared_with {
            Patch::Unset => Patch::Unset,
            Patch::Value(list) => {
                if list.len() > MAX_SHARED_RECIPIENTS {
                    return Err(bookmark_validation_error(
                        "Shared bookmarks require between 1 and 50 recipients.",
                    ));
                }
                let mut cleaned = Vec::with_capacity(list.len());
                for recipient in list {
                    cleaned.push(clean_identifier(&recipient, "shared_with recipient", 200)?);
                }
                Patch::Value(cleaned)
            }
        };
        if let (Patch::Value(vis), Patch::Value(shared)) = (&next_visibility, &next_shared) {
            let (validated_vis, validated_shared) =
                validate_visibility_and_recipients(*vis, shared, &principal.id)?;
            next_visibility = Patch::Value(validated_vis);
            next_shared = Patch::Value(validated_shared);
        }

        let updated = self
            .repository
            .bookmark_update(
                &principal.tenant_id,
                BookmarkUpdateParams {
                    expected_updated_at: request.expected_updated_at,
                    version_id: clean_version_id.clone(),
                    bookmark_id: clean_id.clone(),
                    owner_principal_id: principal.id.clone(),
                    name: next_name,
                    description: next_description,
                    visibility: next_visibility,
                    shared_with: next_shared,
                    state: next_state,
                    now: self.now(),
                },
            )
            .await?;
        let Some(updated) = updated.filter(|record| {
            record.tenant_id == principal.tenant_id
                && record.version_id == clean_version_id
                && record.owner_principal_id == principal.id
        }) else {
            return Err(ServiceError::access_denied());
        };
        tracing::info!(
            tenant = %principal.tenant_id,
            version = %clean_version_id,
            bookmark = %clean_id,
            owner = %principal.id,
            visibility = updated.visibility.as_str(),
            "bookmark_updated"
        );
        Ok(Self::to_view(updated, principal))
    }

    pub async fn share_bookmark(
        &self,
        principal: &Principal,
        version_id: &str,
        bookmark_id: &str,
        visibility: BookmarkVisibility,
        shared_with: Vec<String>,
    ) -> ServiceResult<BookmarkView> {
        self.update_bookmark(
            principal,
            version_id,
            bookmark_id,
            BookmarkUpdateRequest {
                visibility: Patch::Value(visibility),
                shared_with: Patch::Value(shared_with),
                ..BookmarkUpdateRequest::default()
            },
        )
        .await
    }

    pub async fn delete_bookmark(
        &self,
        principal: &Principal,
        version_id: &str,
        bookmark_id: &str,
    ) -> ServiceResult<()> {
        let clean_version_id = self.validate_principal_and_version(principal, version_id)?;
        let clean_id = validate_bookmark_id(bookmark_id)?;
        let deleted = self
            .repository
            .bookmark_delete(
                &principal.tenant_id,
                &clean_version_id,
                &clean_id,
                &principal.id,
            )
            .await?;
        if !deleted {
            return Err(ServiceError::access_denied());
        }
        tracing::info!(
            tenant = %principal.tenant_id,
            version = %clean_version_id,
            bookmark = %clean_id,
            owner = %principal.id,
            "bookmark_deleted"
        );
        Ok(())
    }
}

use std::collections::BTreeSet;
use std::sync::Arc;

use dataviz_pycompat::truthy;
use dataviz_semantic_authoring::value::text;
use dataviz_semantic_authoring::{SemanticModel, Target};
use dataviz_service_core::{Principal, ServiceError, ServiceResult};
use serde_json::{Map, Value, json};
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, Row};

use crate::canonical::canonical_sha256;
use crate::catalog::json_column;
use crate::data_roles::uses_data_roles;
use crate::errors::{
    access_denied, runtime_changed, runtime_materialization, semantic_rls_unavailable,
};
use crate::grants::{VERSION_ACCESS_SQL, VersionAccess};
use crate::ir::{blocking, canonical_ir_snapshot, items};
use crate::snapshots::DatasetManifest;
use crate::store::PostgresStore;
use crate::version_cache::weight;

const REVISION_SQL: &str = "SELECT v.xmin::text || ':' || v.ctid::text AS runtime_revision FROM versions v WHERE v.tenant_id=$1 AND v.id=$2";

const QUERY_VERSION_SQL: &str =
    "SELECT v.semantic_model, v.presentation_ir, v.interaction_ir, v.checksum,
       v.dataset_binding_sha256, v.xmin::text || ':' || v.ctid::text AS runtime_revision
FROM versions v
WHERE v.tenant_id = $1 AND v.id = $2";

const RUNTIME_SQL: &str = "SELECT render_plan, runtime_results, credential_scan, semantic_model,
       v.xmin::text || ':' || v.ctid::text AS runtime_revision,
       presentation_ir, interaction_ir, checksum, dataset_binding_sha256
FROM versions v
WHERE tenant_id = $1 AND id = $2";

const RUNTIME_PAGE_SQL: &str = "WITH target AS (
    SELECT v.render_plan, v.runtime_results, v.credential_scan, v.semantic_model,
           v.presentation_ir, v.interaction_ir, v.checksum, v.dataset_binding_sha256,
           v.xmin::text || ':' || v.ctid::text AS runtime_revision,
           COALESCE($3::text, NULLIF(v.render_plan #>> '{visuals,0,page}', ''), 'Overview') AS selected_page
    FROM versions v
    WHERE v.tenant_id = $1 AND v.id = $2
)
SELECT render_plan, credential_scan, semantic_model, presentation_ir, interaction_ir,
       checksum, dataset_binding_sha256, runtime_revision,
       CASE WHEN runtime_results IS NULL THEN NULL
            WHEN semantic_model -> 'rls_intents' <> '[]'::jsonb THEN '{}'::jsonb
            ELSE (runtime_results - ARRAY['visuals', 'forecast_models']) || COALESCE((
                SELECT jsonb_object_agg(section, COALESCE((
                    SELECT jsonb_object_agg(visual ->> 'name', entries -> (visual ->> 'name'))
                    FROM jsonb_array_elements(
                        CASE WHEN jsonb_typeof(render_plan -> 'visuals') = 'array'
                             THEN render_plan -> 'visuals' ELSE '[]'::jsonb END
                    ) AS items(visual)
                    WHERE COALESCE(NULLIF(visual ->> 'page', ''), 'Overview') = selected_page
                      AND entries ? (visual ->> 'name')
                ), '{}'::jsonb))
                FROM jsonb_each(runtime_results) AS sections(section, entries)
                WHERE section IN ('visuals', 'forecast_models')
            ), '{}'::jsonb)
       END AS runtime_results
FROM target";

const QUERY_DATASET_SQL: &str = "SELECT v.semantic_model, v.presentation_ir, v.interaction_ir, v.checksum, v.dataset_binding_sha256,
       v.xmin::text || ':' || v.ctid::text AS runtime_revision,
       c.status,
       CASE WHEN c.status = 'ready' THEN c.dataset END AS dataset
FROM versions v
CROSS JOIN LATERAL (
    SELECT
        CASE
            WHEN NOT (v.datasets ? $3::text) THEN 'missing'
            WHEN jsonb_typeof(v.datasets -> $3::text) <> 'object' THEN 'malformed'
            WHEN jsonb_typeof((v.datasets -> $3::text) -> 'rows') IS DISTINCT FROM 'array'
                THEN 'malformed'
            WHEN jsonb_array_length((v.datasets -> $3::text) -> 'rows') > $4::bigint THEN 'oversized'
            ELSE 'ready'
        END AS status,
        v.datasets -> $3::text AS dataset
    ) c
WHERE v.tenant_id = $1 AND v.id = $2";

const SNAPSHOT_METADATA_SQL: &str = "SELECT v.checksum,
                       v.dataset_binding_sha256,b.manifest_sha256,b.dataset_name,s.manifest,
                       v.xmin::text || ':' || v.ctid::text AS runtime_revision,
                       COALESCE((SELECT jsonb_agg(jsonb_build_array(x.datasource,x.manifest_sha256,x.dataset_name)
                           ORDER BY x.datasource COLLATE \"C\") FROM version_dataset_bindings x
                           WHERE x.tenant_id=v.tenant_id AND x.version_id=v.id),'[]'::jsonb) AS binding_identity
                       FROM versions v
                       LEFT JOIN version_dataset_bindings b ON b.tenant_id=v.tenant_id
                           AND b.version_id=v.id AND b.datasource=$3
                       LEFT JOIN dataset_snapshots s ON s.tenant_id=b.tenant_id
                           AND s.manifest_sha256=b.manifest_sha256
                       WHERE v.tenant_id=$1 AND v.id=$2";

const SNAPSHOT_METADATA_BATCH_SQL: &str = "SELECT v.checksum,
                       v.dataset_binding_sha256,b.manifest_sha256,b.dataset_name,s.manifest,
                       v.xmin::text || ':' || v.ctid::text AS runtime_revision,
                       CASE WHEN o.ordinal=1 THEN
                           COALESCE((SELECT jsonb_agg(jsonb_build_array(x.datasource,x.manifest_sha256,x.dataset_name)
                           ORDER BY x.datasource COLLATE \"C\") FROM version_dataset_bindings x
                           WHERE x.tenant_id=v.tenant_id AND x.version_id=v.id),'[]'::jsonb) END AS binding_identity
                       FROM versions v
                       CROSS JOIN unnest($3::text[]) WITH ORDINALITY AS o(datasource,ordinal)
                       LEFT JOIN version_dataset_bindings b ON b.tenant_id=v.tenant_id
                           AND b.version_id=v.id AND b.datasource=o.datasource
                       LEFT JOIN dataset_snapshots s ON s.tenant_id=b.tenant_id
                           AND s.manifest_sha256=b.manifest_sha256
                       WHERE v.tenant_id=$1 AND v.id=$2
                       ORDER BY o.ordinal";

const NAVIGATION_KEYS: [&str; 3] = ["kind", "trigger_source_id", "target_page_id"];
const NAVIGATION_KINDS: [&str; 3] = ["back", "page_nav", "bookmark"];
const VISIBILITY_KEYS: [&str; 2] = ["show", "hide"];
const DRILL_KEYS: [&str; 5] = [
    "target_visual_id",
    "hierarchy_levels",
    "drill_through_page_id",
    "allow_drill_down",
    "allow_drill_up",
];

#[derive(Debug, Clone)]
pub struct QueryVersion {
    pub semantic_model: Option<Value>,
    pub presentation_ir: Option<Value>,
    pub interaction_ir: Option<Value>,
    pub checksum: String,
    pub dataset_binding_sha256: Option<String>,
    pub runtime_revision: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatasetStatus {
    Ready,
    Missing,
    Malformed,
    Oversized,
}

#[derive(Debug, Clone)]
pub struct LegacyDatasetRow {
    pub version: QueryVersion,
    pub status: DatasetStatus,
    pub dataset: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct BoundManifest {
    pub manifest: DatasetManifest,
    pub manifest_sha256: String,
    pub dataset_name: String,
}

#[derive(Debug, Clone)]
pub struct SnapshotQueryMetadata {
    pub checksum: String,
    pub dataset_binding_sha256: String,
    pub runtime_revision: String,
    pub binding_identity: Value,
    pub snapshot: Option<BoundManifest>,
}

#[derive(Debug, Clone)]
pub struct RuntimeRow {
    pub version: QueryVersion,
    pub render_plan: Option<Value>,
    pub runtime_results: Option<Value>,
    pub credential_scan: Option<Value>,
}

impl DatasetStatus {
    fn parse(status: &str) -> Option<Self> {
        match status {
            "ready" => Some(Self::Ready),
            "missing" => Some(Self::Missing),
            "malformed" => Some(Self::Malformed),
            "oversized" => Some(Self::Oversized),
            _ => None,
        }
    }
}

impl RuntimeRow {
    fn weight(&self) -> usize {
        [
            &self.version.semantic_model,
            &self.version.presentation_ir,
            &self.version.interaction_ir,
            &self.render_plan,
            &self.runtime_results,
            &self.credential_scan,
        ]
        .into_iter()
        .flatten()
        .map(weight)
        .sum()
    }
}

impl QueryVersion {
    fn read(row: &Row) -> ServiceResult<Self> {
        Ok(Self {
            semantic_model: json_column(row, "semantic_model")?,
            presentation_ir: json_column(row, "presentation_ir")?,
            interaction_ir: json_column(row, "interaction_ir")?,
            checksum: row.try_get("checksum")?,
            dataset_binding_sha256: row.try_get("dataset_binding_sha256")?,
            runtime_revision: row.try_get("runtime_revision")?,
        })
    }

    pub fn identity(&self) -> String {
        json!([
            self.checksum,
            self.dataset_binding_sha256,
            self.semantic_model,
            self.presentation_ir,
            self.interaction_ir,
        ])
        .to_string()
    }

    pub fn validate_canonical_triple(&self) -> ServiceResult<Option<SemanticModel>> {
        if self.semantic_model.is_none()
            || self.presentation_ir.is_none()
            || self.interaction_ir.is_none()
        {
            return Ok(None);
        }
        let snapshot = canonical_ir_snapshot(
            self.semantic_model.as_ref(),
            self.presentation_ir.as_ref(),
            self.interaction_ir.as_ref(),
        )?;
        if snapshot.checksum != self.checksum {
            return Err(runtime_materialization(
                "Persisted canonical version checksum does not match its three-IR content.",
            ));
        }
        Ok(Some(snapshot.ir.semantic))
    }

    pub fn semantic_model_for_analytics(
        &self,
        authenticated: bool,
    ) -> ServiceResult<Option<SemanticModel>> {
        let Some(raw) = &self.semantic_model else {
            return Ok(None);
        };
        let model = match self.validate_canonical_triple()? {
            Some(model) => model,
            None => SemanticModel::parse(raw)
                .map_err(|_| runtime_materialization("Persisted semantic model is invalid."))?,
        };
        if !model.section(Target::RlsIntent).is_empty() && !authenticated {
            return Err(semantic_rls_unavailable(
                "Semantic row-level security requires an authenticated principal.",
            ));
        }
        Ok(Some(model))
    }
}

pub fn assert_rls_identity(tenant_id: &str, principal: Option<&Principal>) -> ServiceResult<()> {
    if principal.is_some_and(|principal| principal.tenant_id != tenant_id) {
        return Err(semantic_rls_unavailable(
            "RLS identity does not belong to the tenant.",
        ));
    }
    Ok(())
}

pub async fn load_semantic_model_for_analytics(
    version: QueryVersion,
    principal: Option<&Principal>,
) -> ServiceResult<Option<SemanticModel>> {
    let authenticated = principal.is_some();
    blocking(move || version.semantic_model_for_analytics(authenticated)).await
}

fn project(source: &Value, keys: &[&str]) -> Value {
    let entries: Map<String, Value> = keys
        .iter()
        .map(|key| {
            (
                (*key).to_owned(),
                source.get(*key).cloned().unwrap_or(Value::Null),
            )
        })
        .collect();
    Value::Object(entries)
}

fn page_titles(presentation: &Value) -> Map<String, Value> {
    items(presentation, "pages")
        .iter()
        .map(|page| {
            let title = match text(page, "display_name") {
                "" => text(page, "name"),
                title => title,
            };
            (text(page, "page_id").to_owned(), title.into())
        })
        .collect()
}

fn visual_accents(presentation: &Value) -> Map<String, Value> {
    let chosen = |color: &Value, default: &str| {
        color
            .as_str()
            .filter(|color| {
                !color.eq_ignore_ascii_case(default)
                    && color.len() == 7
                    && color.starts_with('#')
                    && color[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .map(str::to_owned)
    };
    items(presentation, "pages")
        .iter()
        .flat_map(|page| items(page, "visuals"))
        .filter_map(|visual| {
            let style = &visual["style"];
            let accent = chosen(&style["primary_color"], "#111827")
                .or_else(|| chosen(&style["color_palette"][0], "#2563EB"))?;
            Some((text(visual, "visual_id").to_owned(), accent.into()))
        })
        .collect()
}

pub fn viewer_plan(
    plan: Value,
    presentation: Option<&Value>,
    interaction: Option<&Value>,
) -> Value {
    let Value::Object(mut entries) = plan else {
        return plan;
    };
    let mut metadata = match entries.get("metadata") {
        None => Map::new(),
        Some(Value::Object(metadata)) => metadata.clone(),
        Some(_) => return Value::Object(entries),
    };
    let mut additions = Map::new();
    if let Some(presentation) = presentation
        && presentation["metadata"]["origin"] == "power_bi"
        && !metadata.contains_key("origin")
    {
        additions.insert("origin".to_owned(), "power_bi".into());
        additions.insert("page_titles".to_owned(), page_titles(presentation).into());
    }
    if let Some(presentation) = presentation {
        let title = text(presentation, "title");
        if !title.is_empty() && !metadata.contains_key("title") {
            additions.insert("title".to_owned(), title.into());
        }
        let mut titles = page_titles(presentation);
        titles.retain(|id, title| title != id && title != "");
        if !titles.is_empty()
            && !metadata.contains_key("page_titles")
            && !additions.contains_key("page_titles")
        {
            additions.insert("page_titles".to_owned(), titles.into());
        }
        let accents = visual_accents(presentation);
        if !accents.is_empty() {
            additions.insert("visual_accents".to_owned(), accents.into());
        }
    }
    let mut pages = Vec::new();
    let interaction = interaction
        .filter(|_| !metadata.contains_key("interaction_ir"))
        .unwrap_or(&Value::Null);
    for page in items(interaction, "pages") {
        let navigations: Vec<Value> = items(page, "navigations")
            .iter()
            .filter(|action| {
                action["kind"]
                    .as_str()
                    .is_some_and(|kind| NAVIGATION_KINDS.contains(&kind))
            })
            .map(navigation)
            .collect();
        let drills: Vec<Value> = items(page, "drills")
            .iter()
            .filter(|drill| truthy(&drill["drill_through_page_id"]))
            .map(|drill| project(drill, &DRILL_KEYS))
            .collect();
        if !navigations.is_empty() || !drills.is_empty() {
            pages.push(json!({
                "page_id": page["page_id"],
                "navigations": navigations,
                "drills": drills,
            }));
        }
    }
    if !pages.is_empty() {
        additions.insert("interaction_ir".to_owned(), json!({"pages": pages}));
    }
    if !additions.is_empty() {
        metadata.extend(additions);
        entries.insert("metadata".to_owned(), Value::Object(metadata));
    }
    Value::Object(entries)
}

fn navigation(action: &Value) -> Value {
    let mut exposed = project(action, &NAVIGATION_KEYS);
    let parameters = &action["parameters"];
    if action["kind"] != "bookmark" {
        return exposed;
    }
    if parameters["label"]
        .as_str()
        .is_some_and(|label| !label.is_empty())
    {
        exposed["parameters"] = project(parameters, &["label", "show", "hide"]);
    } else if VISIBILITY_KEYS
        .iter()
        .any(|key| !items(parameters, key).is_empty())
    {
        exposed["parameters"] = project(parameters, &VISIBILITY_KEYS);
    }
    exposed
}

fn bound_manifest(
    row: &Row,
    raw: &Value,
    tenant_id: &str,
    datasource: &str,
) -> ServiceResult<BoundManifest> {
    let invalid = || runtime_materialization("Invalid snapshot manifest.");
    let manifest = DatasetManifest::from_value(raw).map_err(|_| invalid())?;
    let manifest_sha256: String = row.try_get("manifest_sha256")?;
    if manifest.tenant_id != tenant_id
        || manifest.datasource != datasource
        || manifest.sha256()? != manifest_sha256
    {
        return Err(invalid());
    }
    Ok(BoundManifest {
        manifest,
        manifest_sha256,
        dataset_name: row.try_get("dataset_name")?,
    })
}

fn verified_identity(row: &Row, binding: &str) -> ServiceResult<Value> {
    let identity: Value = row.try_get("binding_identity")?;
    if canonical_sha256(&identity)? != binding {
        return Err(runtime_materialization(
            "Version dataset binding digest mismatch.",
        ));
    }
    Ok(identity)
}

fn snapshot_metadata(
    row: &Row,
    dataset_binding_sha256: String,
    binding_identity: Value,
    tenant_id: &str,
    datasource: &str,
) -> ServiceResult<SnapshotQueryMetadata> {
    Ok(SnapshotQueryMetadata {
        checksum: row.try_get("checksum")?,
        dataset_binding_sha256,
        runtime_revision: row.try_get("runtime_revision")?,
        binding_identity,
        snapshot: json_column(row, "manifest")?
            .map(|raw| bound_manifest(row, &raw, tenant_id, datasource))
            .transpose()?,
    })
}

async fn version_row(
    client: &Client,
    tenant_id: &str,
    version_id: &str,
) -> ServiceResult<QueryVersion> {
    let row = client
        .query_opt(QUERY_VERSION_SQL, &[&tenant_id, &version_id])
        .await?
        .ok_or_else(|| ServiceError::not_found("Version", version_id))?;
    QueryVersion::read(&row)
}

fn reads_roles(model: &SemanticModel) -> bool {
    model
        .section(Target::RlsIntent)
        .iter()
        .any(|policy| uses_data_roles(policy) || !items(policy, "roles").is_empty())
}

pub struct DeliveredRevision<'a> {
    pub expected: &'a str,
    pub observed: &'a str,
}

impl PostgresStore {
    pub async fn query_version_row(
        &self,
        tenant_id: &str,
        version_id: &str,
    ) -> ServiceResult<QueryVersion> {
        let row = self
            .database
            .tenant_row(tenant_id, QUERY_VERSION_SQL, &[&tenant_id, &version_id])
            .await?
            .ok_or_else(|| ServiceError::not_found("Version", version_id))?;
        QueryVersion::read(&row)
    }

    pub async fn query_dataset_row(
        &self,
        tenant_id: &str,
        version_id: &str,
        datasource: &str,
    ) -> ServiceResult<LegacyDatasetRow> {
        let row = self
            .database
            .tenant_row(
                tenant_id,
                QUERY_DATASET_SQL,
                &[&tenant_id, &version_id, &datasource, &self.max_query_rows],
            )
            .await?;
        let row = row.ok_or_else(|| ServiceError::not_found("Version", version_id))?;
        Ok(LegacyDatasetRow {
            version: QueryVersion::read(&row)?,
            status: DatasetStatus::parse(row.try_get("status")?)
                .ok_or_else(|| ServiceError::internal("unknown dataset status"))?,
            dataset: json_column(&row, "dataset")?,
        })
    }

    pub async fn snapshot_query_metadata(
        &self,
        tenant_id: &str,
        version_id: &str,
        datasource: &str,
    ) -> ServiceResult<Option<SnapshotQueryMetadata>> {
        if self.storage().is_none() {
            return Ok(None);
        }
        let row = self
            .database
            .tenant_row(
                tenant_id,
                SNAPSHOT_METADATA_SQL,
                &[&tenant_id, &version_id, &datasource],
            )
            .await?;
        let row = row.ok_or_else(|| ServiceError::not_found("Version", version_id))?;
        let binding: Option<String> = row.try_get("dataset_binding_sha256")?;
        let Some(dataset_binding_sha256) = binding else {
            return Ok(None);
        };
        let identity = verified_identity(&row, &dataset_binding_sha256)?;
        snapshot_metadata(
            &row,
            dataset_binding_sha256,
            identity,
            tenant_id,
            datasource,
        )
        .map(Some)
    }

    pub async fn snapshot_query_metadata_batch(
        &self,
        tenant_id: &str,
        version_id: &str,
        datasources: &[String],
    ) -> ServiceResult<Vec<ServiceResult<Option<SnapshotQueryMetadata>>>> {
        let unavailable = || -> Vec<ServiceResult<Option<SnapshotQueryMetadata>>> {
            datasources.iter().map(|_| Ok(None)).collect()
        };
        if datasources.is_empty() || self.storage().is_none() {
            return Ok(unavailable());
        }
        let rows = self
            .database
            .tenant_rows(
                tenant_id,
                SNAPSHOT_METADATA_BATCH_SQL,
                &[&tenant_id, &version_id, &datasources],
            )
            .await?;
        let first = rows
            .first()
            .ok_or_else(|| ServiceError::not_found("Version", version_id))?;
        if rows.len() != datasources.len() {
            return Err(ServiceError::internal("unexpected snapshot binding rows"));
        }
        let binding: Option<String> = first.try_get("dataset_binding_sha256")?;
        let Some(binding) = binding else {
            return Ok(unavailable());
        };
        let identity = verified_identity(first, &binding)?;
        Ok(rows
            .iter()
            .zip(datasources)
            .map(|(row, datasource)| {
                snapshot_metadata(
                    row,
                    binding.clone(),
                    identity.clone(),
                    tenant_id,
                    datasource,
                )
                .map(Some)
            })
            .collect())
    }

    async fn load_runtime_row(
        &self,
        tenant_id: &str,
        version_id: &str,
        statement: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> ServiceResult<RuntimeRow> {
        let row = self
            .database
            .tenant_row(tenant_id, statement, params)
            .await?
            .ok_or_else(|| ServiceError::not_found("Version", version_id))?;
        Ok(RuntimeRow {
            version: QueryVersion::read(&row)?,
            render_plan: json_column(&row, "render_plan")?,
            runtime_results: json_column(&row, "runtime_results")?,
            credential_scan: json_column(&row, "credential_scan")?,
        })
    }

    pub async fn runtime_row(
        &self,
        tenant_id: &str,
        version_id: &str,
    ) -> ServiceResult<RuntimeRow> {
        self.load_runtime_row(
            tenant_id,
            version_id,
            RUNTIME_SQL,
            &[&tenant_id, &version_id],
        )
        .await
    }

    async fn stored_revision(
        &self,
        tenant_id: &str,
        version_id: &str,
    ) -> ServiceResult<Option<String>> {
        let row = self
            .database
            .tenant_row(tenant_id, REVISION_SQL, &[&tenant_id, &version_id])
            .await?;
        Ok(row.map(|row| row.try_get(0)).transpose()?)
    }

    pub async fn runtime_page_row(
        &self,
        tenant_id: &str,
        version_id: &str,
        page_id: Option<&str>,
        known_revision: Option<&str>,
    ) -> ServiceResult<RuntimeRow> {
        let revision = match known_revision {
            Some(revision) => revision.to_owned(),
            None => self
                .stored_revision(tenant_id, version_id)
                .await?
                .ok_or_else(|| ServiceError::not_found("Version", version_id))?,
        };
        if let Some(row) = self
            .runtime_rows
            .get(tenant_id, version_id, page_id, &revision)
        {
            return Ok((*row).clone());
        }
        let row = self
            .load_runtime_row(
                tenant_id,
                version_id,
                RUNTIME_PAGE_SQL,
                &[&tenant_id, &version_id, &page_id],
            )
            .await?;
        self.runtime_rows.put(
            tenant_id,
            version_id,
            page_id,
            &row.version.runtime_revision,
            row.weight(),
            Arc::new(row.clone()),
        );
        Ok(row)
    }

    pub async fn get_query_semantic_model(
        &self,
        tenant_id: &str,
        version_id: &str,
        principal: &Principal,
    ) -> ServiceResult<Option<SemanticModel>> {
        let denied = || access_denied("Version access denied.");
        let mut lease = self.publication_lease(tenant_id, version_id).await?;
        if principal.tenant_id != tenant_id {
            return Err(denied());
        }
        let transaction = self.lease_transaction(&mut lease, tenant_id).await?;
        let access = VersionAccess::new(tenant_id, &principal.id, version_id);
        if transaction
            .query_opt(&VERSION_ACCESS_SQL, &access.params())
            .await?
            .is_none()
        {
            return Err(denied());
        }
        let version = version_row(&transaction, tenant_id, version_id).await?;
        transaction.commit().await?;
        let model = load_semantic_model_for_analytics(version, Some(principal)).await?;
        self.finish_lease(lease, false).await?;
        Ok(model)
    }

    pub async fn query_rls_roles(
        &self,
        tenant_id: &str,
        version_id: &str,
        model: Option<&SemanticModel>,
        principal: Option<&Principal>,
    ) -> ServiceResult<BTreeSet<String>> {
        let (Some(model), Some(principal)) = (model, principal) else {
            return Ok(BTreeSet::new());
        };
        if !reads_roles(model) {
            return Ok(BTreeSet::new());
        }
        let data_roles = model.section(Target::RlsIntent).iter().any(uses_data_roles);
        let version = self.get_version(tenant_id, version_id).await?;
        let (mut roles, _) = self
            .authorization_grants(
                tenant_id,
                &principal.id,
                tenant_id,
                Some(&version.project_id),
                Some(version_id),
            )
            .await?;
        if data_roles {
            roles.extend(
                self.data_roles(tenant_id, &version.project_id, &principal.id)
                    .await?,
            );
        }
        Ok(roles)
    }

    pub async fn validate_query_delivery(
        &self,
        tenant_id: &str,
        version_id: &str,
        principal: Option<&Principal>,
        model: Option<&SemanticModel>,
        roles: &BTreeSet<String>,
        revision: DeliveredRevision<'_>,
    ) -> ServiceResult<()> {
        let current_roles = self
            .query_rls_roles(tenant_id, version_id, model, principal)
            .await?;
        if *roles != current_roles {
            return Err(semantic_rls_unavailable(
                "RLS roles changed during the request.",
            ));
        }
        let current = if model.is_some_and(reads_roles) {
            self.stored_revision(tenant_id, version_id).await?
        } else {
            Some(revision.observed.to_owned())
        };
        if current.as_deref() != Some(revision.expected) {
            return Err(runtime_changed(
                "Dashboard materialization changed during the request.",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(semantic: Option<Value>) -> QueryVersion {
        QueryVersion {
            semantic_model: semantic,
            presentation_ir: None,
            interaction_ir: None,
            checksum: "c".to_owned(),
            dataset_binding_sha256: None,
            runtime_revision: "1:(0,1)".to_owned(),
        }
    }

    #[test]
    fn viewer_plan_only_exposes_navigation_metadata() {
        let plan = json!({"visuals": [], "metadata": {"t": 1}});
        let interaction = json!({"pages": [
            {
                "page_id": "p",
                "navigations": [
                    {"kind": "url", "trigger_source_id": "v"},
                    {"kind": "back", "trigger_source_id": "v", "x": 1},
                ],
                "drills": [
                    {"target_visual_id": "v", "drill_through_page_id": "q"},
                    {"target_visual_id": "w", "drill_through_page_id": null},
                ],
            },
            {"page_id": "z"},
        ]});
        assert_eq!(
            viewer_plan(plan.clone(), None, Some(&interaction)).to_string(),
            concat!(
                r#"{"visuals":[],"metadata":{"t":1,"interaction_ir":{"pages":[{"page_id":"p","#,
                r#""navigations":[{"kind":"back","trigger_source_id":"v","target_page_id":null}],"#,
                r#""drills":[{"target_visual_id":"v","hierarchy_levels":null,"drill_through_page_id":"q","#,
                r#""allow_drill_down":null,"allow_drill_up":null}]}]}}}"#
            )
        );
        assert_eq!(viewer_plan(plan.clone(), None, None), plan);
        let exposed = json!({"metadata": {"interaction_ir": {}}});
        assert_eq!(
            viewer_plan(exposed.clone(), None, Some(&interaction)),
            exposed
        );
        assert_eq!(viewer_plan(json!([]), None, Some(&interaction)), json!([]));
    }

    #[test]
    fn viewer_plan_carries_the_visuals_a_bookmark_button_sets() {
        let interaction = json!({"pages": [{"page_id": "p", "navigations": [
            {"kind": "bookmark", "trigger_source_id": "a", "parameters": {"show": ["x"], "hide": [], "other": 1}},
            {"kind": "bookmark", "trigger_source_id": "b", "target_page_id": "q", "parameters": {}},
            {"kind": "back", "trigger_source_id": "c", "parameters": {"show": ["x"], "label": "L"}},
            {"kind": "bookmark", "trigger_source_id": "d", "parameters": {"label": "Sales", "show": ["x"], "other": 1}},
            {"kind": "bookmark", "trigger_source_id": "e", "parameters": {"label": ""}},
        ]}]});
        let viewed = viewer_plan(json!({"visuals": []}), None, Some(&interaction));
        assert_eq!(
            viewed["metadata"]["interaction_ir"]["pages"][0]["navigations"],
            json!([
                {
                    "kind": "bookmark", "trigger_source_id": "a", "target_page_id": null,
                    "parameters": {"show": ["x"], "hide": []},
                },
                {"kind": "bookmark", "trigger_source_id": "b", "target_page_id": "q"},
                {"kind": "back", "trigger_source_id": "c", "target_page_id": null},
                {
                    "kind": "bookmark", "trigger_source_id": "d", "target_page_id": null,
                    "parameters": {"label": "Sales", "show": ["x"], "hide": null},
                },
                {"kind": "bookmark", "trigger_source_id": "e", "target_page_id": null},
            ])
        );
    }

    #[test]
    fn viewer_plan_carries_page_names_and_chosen_colors() {
        let visual = |id: &str, primary: &str, palette: &str| json!({"visual_id": id, "style": {"primary_color": primary, "color_palette": [palette]}});
        let presentation = json!({"pages": [
            {"page_id": "resumen", "name": "Resumen de Ventas", "visuals": [
                visual("default", "#111827", "#2563EB"),
                visual("palette", "#111827", "#7C3AED"),
                visual("primary", "#ff0000", "#2563EB"),
                visual("unsafe", "red;}", "url(x)"),
            ]},
            {"page_id": "same", "name": "same", "visuals": []},
        ]});
        assert_eq!(
            viewer_plan(json!({"visuals": []}), Some(&presentation), None)["metadata"],
            json!({
                "page_titles": {"resumen": "Resumen de Ventas"},
                "visual_accents": {"palette": "#7C3AED", "primary": "#ff0000"},
            })
        );
    }

    #[test]
    fn viewer_plan_carries_the_dashboard_title() {
        let named = json!({"title": "Sales overview", "pages": []});
        assert_eq!(
            viewer_plan(json!({"visuals": []}), Some(&named), None)["metadata"],
            json!({"title": "Sales overview"})
        );
        let kept = json!({"visuals": [], "metadata": {"title": "Kept"}});
        assert_eq!(viewer_plan(kept.clone(), Some(&named), None), kept);
    }

    #[test]
    fn viewer_plan_restores_power_bi_provenance_lost_by_edits() {
        let presentation = |origin: &str| {
            json!({"metadata": {"origin": origin}, "pages": [
                {"page_id": "a1", "name": "Sales", "display_name": "Sales overview"},
                {"page_id": "b2", "name": "Detail", "display_name": ""},
            ]})
        };
        let edited = json!({"visuals": [], "metadata": {"derivation": "d"}});
        assert_eq!(
            viewer_plan(edited.clone(), Some(&presentation("power_bi")), None)["metadata"],
            json!({
                "derivation": "d", "origin": "power_bi",
                "page_titles": {"a1": "Sales overview", "b2": "Detail"},
            })
        );
        assert_eq!(
            viewer_plan(edited, Some(&presentation("tableau")), None)["metadata"],
            json!({
                "derivation": "d",
                "page_titles": {"a1": "Sales overview", "b2": "Detail"},
            })
        );
        let imported = json!({"metadata": {"origin": "power_bi", "page_titles": {"a1": "Kept"}}});
        assert_eq!(
            viewer_plan(imported.clone(), Some(&presentation("power_bi")), None),
            imported
        );
    }

    #[test]
    fn semantic_rls_requires_an_authenticated_principal() {
        let secured = version(Some(json!({
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{"name": "Sales", "fields": [{"name": "region", "data_type": "string"}]}],
            "rls_intents": [{
                "name": "region",
                "entity": "Sales",
                "expression": {"kind": "literal", "value": true, "data_type": "boolean"},
                "roles": ["viewer"],
            }],
        })));
        let error = secured.semantic_model_for_analytics(false).unwrap_err();
        assert_eq!(
            (error.status, error.code.as_str()),
            (403, "SEMANTIC_RLS_UNAVAILABLE")
        );
        assert!(
            secured
                .semantic_model_for_analytics(true)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn invalid_or_mismatched_models_are_never_queried() {
        assert!(
            version(None)
                .semantic_model_for_analytics(false)
                .unwrap()
                .is_none()
        );
        let invalid = version(Some(json!({"name": "m"})));
        assert_eq!(
            invalid
                .semantic_model_for_analytics(true)
                .unwrap_err()
                .message,
            "Persisted semantic model is invalid."
        );
        let mut mismatched = version(Some(json!({"schema_version": "2.0.0", "name": "m"})));
        mismatched.presentation_ir = Some(json!({"schema_version": "1.0.0", "doc_id": "d"}));
        mismatched.interaction_ir = Some(json!({"schema_version": "1.1.0", "doc_id": "d"}));
        assert_eq!(
            mismatched
                .semantic_model_for_analytics(true)
                .unwrap_err()
                .message,
            "Persisted canonical version checksum does not match its three-IR content."
        );
    }
}

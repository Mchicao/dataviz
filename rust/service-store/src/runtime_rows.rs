use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use chrono::NaiveDate;
use dataviz_pycompat::truthy;
use dataviz_semantic_authoring::interaction::{drop_saved_filters, is_row_secured};
use dataviz_semantic_authoring::value::text;
use dataviz_semantic_authoring::{SemanticModel, Target};
use dataviz_service_core::{Principal, ServiceError, ServiceResult};
use serde_json::{Map, Value, json};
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
use crate::version_cache::{VersionCache, weight};

const REVISION_SQL: &str = "SELECT v.xmin::text || ':' || v.ctid::text AS runtime_revision FROM versions v WHERE v.tenant_id=$1 AND v.id=$2";

const QUERY_VERSION_SQL: &str =
    "SELECT v.semantic_model, v.presentation_ir, v.interaction_ir, v.checksum,
       v.dataset_binding_sha256, v.xmin::text || ':' || v.ctid::text AS runtime_revision
FROM versions v
WHERE v.tenant_id = $1 AND v.id = $2";

const RUNTIME_SQL: &str = "SELECT render_plan, runtime_results, credential_scan, semantic_model,
       v.xmin::text || ':' || v.ctid::text AS runtime_revision,
       presentation_ir, interaction_ir, checksum, dataset_binding_sha256,
       NULL::text AS selected_page
FROM versions v
WHERE tenant_id = $1 AND id = $2";

const PAGE_SELECTION: &str = "COALESCE($3::text, (
               SELECT COALESCE(NULLIF(visual ->> 'page', ''), 'Overview')
               FROM jsonb_array_elements(
                   CASE WHEN jsonb_typeof(v.render_plan -> 'visuals') = 'array'
                        THEN v.render_plan -> 'visuals' ELSE '[]'::jsonb END
               ) WITH ORDINALITY AS items(visual, place)
               ORDER BY COALESCE(NULLIF(visual ->> 'page', ''), 'Overview') = ANY (ARRAY(
                   SELECT hidden #>> '{}'
                   FROM jsonb_path_query(v.presentation_ir, '$.pages[*] ? (@.is_hidden == true).page_id') AS hidden
               )), place
               LIMIT 1
           ), 'Overview') AS selected_page";

const PAGE_SLICE: &str = "CASE WHEN runtime_results IS NULL THEN NULL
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
       END";

static RUNTIME_PAGE_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "WITH target AS (
    SELECT v.render_plan, v.runtime_results, v.credential_scan, v.semantic_model,
           v.presentation_ir, v.interaction_ir, v.checksum, v.dataset_binding_sha256,
           v.xmin::text || ':' || v.ctid::text AS runtime_revision,
           {PAGE_SELECTION}
    FROM versions v
    WHERE v.tenant_id = $1 AND v.id = $2
)
SELECT render_plan, credential_scan, semantic_model, presentation_ir, interaction_ir,
       checksum, dataset_binding_sha256, runtime_revision, selected_page,
       {PAGE_SLICE} AS runtime_results
FROM target"
    )
});

static RUNTIME_SLICE_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "WITH target AS (
    SELECT v.render_plan, v.runtime_results, v.credential_scan, v.semantic_model,
           v.xmin::text || ':' || v.ctid::text AS runtime_revision,
           {PAGE_SELECTION}
    FROM versions v
    WHERE v.tenant_id = $1 AND v.id = $2
)
SELECT credential_scan, runtime_revision, selected_page,
       {PAGE_SLICE} AS runtime_results
FROM target"
    )
});

const RUNTIME_CONTENT_SQL: &str = "SELECT v.semantic_model, v.presentation_ir, v.render_plan,
       v.xmin::text || ':' || v.ctid::text AS runtime_revision,
       v.interaction_ir, v.checksum, v.dataset_binding_sha256
FROM versions v
WHERE v.tenant_id = $1 AND v.id = $2";

const QUERY_DATASET_SQL: &str = "SELECT v.semantic_model, v.presentation_ir, v.interaction_ir, v.checksum, v.dataset_binding_sha256,
       v.xmin::text || ':' || v.ctid::text AS runtime_revision,
       c.status,
       CASE WHEN c.status = 'ready' THEN c.dataset END AS dataset
FROM versions v
CROSS JOIN LATERAL (
    SELECT
        CASE
            WHEN (v.datasets ? $3::text) IS NOT TRUE THEN 'missing'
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
const NAVIGATION_KINDS: [&str; 5] = [
    "back",
    "page_nav",
    "bookmark",
    "clear_filters",
    "apply_filters",
];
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
pub struct VersionContent {
    pub version: QueryVersion,
    pub render_plan: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct RuntimePage {
    pub revision: String,
    pub runtime_results: Option<Value>,
    pub selected_page: Option<String>,
    pub credential_scan: Option<Value>,
}

struct FoundPage {
    content: Option<VersionContent>,
    page: RuntimePage,
}

#[async_trait]
trait PageReads: Send + Sync {
    async fn revision(&self, tenant_id: &str, version_id: &str) -> ServiceResult<Option<String>>;
    async fn page(
        &self,
        tenant_id: &str,
        version_id: &str,
        page: Option<&str>,
        whole: bool,
    ) -> ServiceResult<Option<FoundPage>>;
    async fn content(&self, tenant_id: &str, version_id: &str) -> ServiceResult<VersionContent>;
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

#[derive(Clone, Copy)]
pub struct ResultsKey<'a> {
    pub tenant_id: &'a str,
    pub version_id: &'a str,
    pub revision: &'a str,
    pub as_of: NaiveDate,
}

#[derive(Default)]
pub struct RecomputedResults(VersionCache<Value>);

impl ResultsKey<'_> {
    fn stamp(&self) -> String {
        format!("{} {}", self.revision, self.as_of)
    }
}

impl RecomputedResults {
    pub fn get(&self, key: ResultsKey<'_>, page_id: Option<&str>) -> Option<Arc<Value>> {
        self.0
            .get(key.tenant_id, key.version_id, page_id, &key.stamp())
    }

    pub fn keep(
        &self,
        key: ResultsKey<'_>,
        page_id: Option<&str>,
        plan: &Value,
        results: Arc<Value>,
    ) {
        let has_no_query = |name: &str| {
            plan["visuals"].as_array().is_some_and(|visuals| {
                visuals
                    .iter()
                    .any(|visual| visual["name"] == name && visual["query"].is_null())
            })
        };
        let is_complete = results["visuals"].as_object().is_some_and(|visuals| {
            visuals
                .iter()
                .all(|(name, visual)| visual.get("status").is_none() || has_no_query(name))
        });
        if is_complete {
            let weight = weight(&results);
            self.0.put(
                key.tenant_id,
                key.version_id,
                page_id,
                &key.stamp(),
                weight,
                results,
            );
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct RuntimeDocuments {
    pub plan: Value,
    pub results: Value,
    pub credential_scan: Value,
}

impl VersionContent {
    fn read(row: &Row) -> ServiceResult<Self> {
        Ok(Self {
            version: QueryVersion::read(row)?,
            render_plan: json_column(row, "render_plan")?,
        })
    }

    fn weight(&self) -> usize {
        [
            &self.version.semantic_model,
            &self.version.presentation_ir,
            &self.version.interaction_ir,
            &self.render_plan,
        ]
        .into_iter()
        .flatten()
        .map(weight)
        .sum()
    }

    pub fn into_documents(
        self: Arc<Self>,
        page: Arc<RuntimePage>,
        refreshed: Option<Value>,
    ) -> RuntimeDocuments {
        let page = Arc::unwrap_or_clone(page);
        let results = refreshed.or(page.runtime_results).unwrap_or(Value::Null);
        let scan = page.credential_scan.unwrap_or(Value::Null);
        let documents = |version: &QueryVersion, plan: Option<Value>| RuntimeDocuments {
            plan: viewer_plan(
                plan.unwrap_or(Value::Null),
                version.presentation_ir.as_ref(),
                version.interaction_ir.as_ref(),
                version.semantic_model.as_ref(),
            ),
            results,
            credential_scan: scan,
        };
        match Arc::try_unwrap(self) {
            Ok(content) => {
                let VersionContent {
                    version,
                    render_plan,
                } = content;
                documents(&version, render_plan)
            }
            Err(content) => documents(&content.version, content.render_plan.clone()),
        }
    }
}

impl RuntimePage {
    fn read(row: &Row) -> ServiceResult<Self> {
        Ok(Self {
            revision: row.try_get("runtime_revision")?,
            runtime_results: json_column(row, "runtime_results")?,
            selected_page: row.try_get("selected_page")?,
            credential_scan: json_column(row, "credential_scan")?,
        })
    }

    fn weight(&self) -> usize {
        [&self.runtime_results, &self.credential_scan]
            .into_iter()
            .flatten()
            .map(weight)
            .sum()
    }
}

async fn content_for<R: PageReads>(
    reads: &R,
    contents: &VersionCache<VersionContent>,
    tenant_id: &str,
    version_id: &str,
    revision: &str,
) -> ServiceResult<Arc<VersionContent>> {
    if let Some(found) = contents.get(tenant_id, version_id, None, revision) {
        return Ok(found);
    }
    let found = reads.content(tenant_id, version_id).await?;
    if found.version.runtime_revision != revision {
        return Err(runtime_changed(
            "Dashboard materialization changed during the request.",
        ));
    }
    let found = Arc::new(found);
    contents.put(
        tenant_id,
        version_id,
        None,
        revision,
        found.weight(),
        found.clone(),
    );
    Ok(found)
}

async fn page_row<R: PageReads>(
    reads: &R,
    rows: &VersionCache<RuntimePage>,
    contents: &VersionCache<VersionContent>,
    tenant_id: &str,
    version_id: &str,
    page: Option<&str>,
    known: Option<&str>,
) -> ServiceResult<(Arc<VersionContent>, Arc<RuntimePage>)> {
    let revision = match known {
        Some(revision) => revision.to_owned(),
        None => reads
            .revision(tenant_id, version_id)
            .await?
            .ok_or_else(|| ServiceError::not_found("Version", version_id))?,
    };
    let content = contents.get(tenant_id, version_id, None, &revision);
    if let (Some(content), Some(page)) =
        (&content, rows.get(tenant_id, version_id, page, &revision))
    {
        return Ok((content.clone(), page));
    }
    let whole = content.is_none();
    let Some(found) = reads.page(tenant_id, version_id, page, whole).await? else {
        return Err(ServiceError::not_found("Version", version_id));
    };
    let content = match found.content {
        Some(content) => {
            let content = Arc::new(content);
            contents.put(
                tenant_id,
                version_id,
                None,
                &found.page.revision,
                content.weight(),
                content.clone(),
            );
            content
        }
        None => content_for(reads, contents, tenant_id, version_id, &found.page.revision).await?,
    };
    let row = Arc::new(found.page);
    rows.put(
        tenant_id,
        version_id,
        page,
        &row.revision,
        row.weight(),
        row.clone(),
    );
    Ok((content, row))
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

fn chosen_color(color: &Value, default: &str) -> Option<String> {
    color
        .as_str()
        .filter(|color| {
            !color.eq_ignore_ascii_case(default)
                && color.len() == 7
                && color.starts_with('#')
                && color[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .map(str::to_owned)
}

fn visual_accents(presentation: &Value) -> Map<String, Value> {
    items(presentation, "pages")
        .iter()
        .flat_map(|page| items(page, "visuals"))
        .filter_map(|visual| {
            let style = &visual["style"];
            let accent = chosen_color(&style["primary_color"], "#111827")
                .or_else(|| chosen_color(&style["color_palette"][0], "#2563EB"))?;
            Some((text(visual, "visual_id").to_owned(), accent.into()))
        })
        .collect()
}

const LOOK_PROPERTIES: [&str; 10] = [
    "paragraphs",
    "series_colors",
    "category_colors",
    "color_scale",
    "axes",
    "axis_ranges",
    "shared_axis",
    "line_type",
    "label_color",
    "reference_lines",
];
const LOOK_STYLES: [&str; 4] = [
    "font_family",
    "underline",
    "title_background_color",
    "color",
];

fn visual_look(visual: &Value) -> Map<String, Value> {
    let properties = &visual["properties"];
    let style = &visual["style"];
    let mut look = Map::new();
    for (source, keys) in [
        (properties, &LOOK_PROPERTIES[..]),
        (&properties["display_style"], &LOOK_STYLES[..]),
    ] {
        for key in keys {
            if !source[*key].is_null() {
                look.insert((*key).to_owned(), source[*key].clone());
            }
        }
    }
    let width = &style["border_width_px"];
    if width.as_f64().is_some_and(|width| width > 0.0) {
        look.insert(
            "border".to_owned(),
            json!({"color": style["border_color"], "width": width}),
        );
    }
    let palette = &style["color_palette"];
    if chosen_color(&palette[0], "#2563EB").is_some() {
        look.insert("color_palette".to_owned(), palette.clone());
    }
    look
}

fn add_looks(visuals: &mut [Value], presentation: &Value) {
    let looks: BTreeMap<&str, Map<String, Value>> = items(presentation, "pages")
        .iter()
        .flat_map(|page| items(page, "visuals"))
        .map(|visual| (text(visual, "visual_id"), visual_look(visual)))
        .filter(|(_, look)| !look.is_empty())
        .collect();
    for visual in visuals {
        let look = looks.get(text(visual, "name")).cloned();
        if let (Some(look), Value::Object(visual)) = (look, visual) {
            visual.insert("look".to_owned(), look.into());
        }
    }
}

fn page_backgrounds(presentation: &Value) -> Map<String, Value> {
    items(presentation, "pages")
        .iter()
        .filter_map(|page| {
            let color = page["theme"]["background_color"].as_str()?;
            if color.len() != 7
                || !color.starts_with('#')
                || !color[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return None;
            }
            Some((text(page, "page_id").to_owned(), color.into()))
        })
        .collect()
}

fn page_images(presentation: &Value) -> Map<String, Value> {
    items(presentation, "pages")
        .iter()
        .filter_map(|page| {
            let image = &page["properties"]["image"];
            if !crate::is_sha256(image["sha256"].as_str()?) {
                return None;
            }
            let shown = json!({
                "sha256": image["sha256"],
                "content_type": image["content_type"],
                "fit": image["fit"],
                "opacity": image["opacity"],
                "width": page["width"],
                "height": page["height"],
            });
            Some((text(page, "page_id").to_owned(), shown))
        })
        .collect()
}

fn unconverted(reason: &str) -> Option<&'static str> {
    match reason {
        "Its data is not shown because one of its filters could not be converted."
        | "Its data is not shown because a filter on its page could not be converted."
        | "Its data is not shown because a filter on the whole report could not be converted."
        | "visual filter has no exact query translation"
        | "page filter has no exact query translation"
        | "report filter has no exact query translation" => Some("unsupported_visual_filter"),
        "Its data is not shown because its original order could not be reproduced."
        | "source sort has no exact query translation" => Some("unsupported_sort"),
        "Its data is not shown because it uses fields or calculations that could not be converted."
        | "PBIX projections unavailable for this model" => Some("unsupported_fields"),
        _ => None,
    }
}

fn query_issues(plan: &Value, presentation: Option<&Value>) -> Vec<Value> {
    let mut causes = BTreeMap::new();
    for note in items(&plan["metadata"], "diagnostics") {
        let reason = text(note, "reason");
        if text(note, "kind") == "query"
            && (reason.contains("unambiguous entity") || reason.contains("active many-to-one path"))
        {
            causes.insert(text(note, "name"), "missing_relationship");
        }
    }
    for page in presentation.into_iter().flat_map(|doc| items(doc, "pages")) {
        for visual in items(page, "visuals") {
            if let Some(cause) =
                unconverted(text(&visual["properties"], "query_unavailable_reason"))
            {
                causes.insert(text(visual, "visual_id"), cause);
            }
        }
    }
    let mut issues = Vec::new();
    for visual in items(plan, "visuals") {
        if !visual["query"].is_null() {
            continue;
        }
        let name = text(visual, "name");
        let reason = causes.get(name).copied().or_else(|| {
            (visual["kind"] == "key_influencers"
                && text(&visual["data_roles"], "value").starts_with("measure:"))
            .then_some("measure_influencer_target")
        });
        if let Some(reason) = reason {
            issues.push(json!({"name":name,"reason":reason}));
        }
    }
    issues
}

pub fn viewer_plan(
    plan: Value,
    presentation: Option<&Value>,
    interaction: Option<&Value>,
    semantic: Option<&Value>,
) -> Value {
    let issues = query_issues(&plan, presentation);
    let Value::Object(mut entries) = plan else {
        return plan;
    };
    let is_secured = semantic.is_none_or(is_row_secured);
    if is_secured && let Some(metadata) = entries.get_mut("metadata") {
        drop_saved_filters(metadata);
    }
    let mut metadata = match entries.get("metadata") {
        None => Map::new(),
        Some(Value::Object(metadata)) => metadata.clone(),
        Some(_) => return Value::Object(entries),
    };
    let mut additions = Map::new();
    if !issues.is_empty() {
        additions.insert("query_issues".into(), Value::Array(issues));
    }
    if let Some(presentation) = presentation
        && presentation["metadata"]["origin"] == "power_bi"
        && !metadata.contains_key("origin")
    {
        additions.insert("origin".to_owned(), "power_bi".into());
        additions.insert("page_titles".to_owned(), page_titles(presentation).into());
    }
    if let Some(presentation) = presentation {
        if let Some(Value::Array(visuals)) = entries.get_mut("visuals") {
            add_looks(visuals, presentation);
        }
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
        let hidden: Vec<Value> = items(presentation, "pages")
            .iter()
            .filter(|page| page["is_hidden"] == true)
            .map(|page| page["page_id"].clone())
            .collect();
        if !hidden.is_empty() {
            additions.insert("hidden_pages".to_owned(), hidden.into());
        }
        let accents = visual_accents(presentation);
        if !accents.is_empty() {
            additions.insert("visual_accents".to_owned(), accents.into());
        }
        if presentation["metadata"]["pbi_backgrounds"] == true {
            additions.insert("pbi_backgrounds".to_owned(), true.into());
            if !metadata.contains_key("page_backgrounds") {
                additions.insert(
                    "page_backgrounds".to_owned(),
                    page_backgrounds(presentation).into(),
                );
            }
            let images = page_images(presentation);
            if !images.is_empty() {
                additions.insert("page_images".to_owned(), images.into());
            }
        }
    }
    let shown: BTreeSet<&str> = entries
        .get("visuals")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|visual| visual["name"].as_str())
        .collect();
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
            .map(|action| {
                if action["kind"] != "bookmark"
                    || action["parameters"].get("active_filters").is_none()
                {
                    navigation(action)
                } else if is_secured {
                    withheld_navigation(action)
                } else {
                    saved_navigation(action, page, interaction)
                }
            })
            .collect();
        let drills: Vec<Value> = items(page, "drills")
            .iter()
            .filter(|drill| truthy(&drill["drill_through_page_id"]))
            .map(|drill| project(drill, &DRILL_KEYS))
            .collect();
        let unlinked = unlinked_sources(page, &shown);
        if !navigations.is_empty() || !drills.is_empty() || !unlinked.is_empty() {
            let mut exposed = json!({
                "page_id": page["page_id"],
                "navigations": navigations,
                "drills": drills,
            });
            if !unlinked.is_empty() {
                exposed["cross_filters"] = unlinked.into();
            }
            pages.push(exposed);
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

fn unlinked_sources(page: &Value, shown: &BTreeSet<&str>) -> Vec<Value> {
    let rules = items(page, "cross_filters");
    let mut settled: BTreeSet<&str> = rules
        .iter()
        .filter(|rule| rule["behavior"].is_null() || rule["behavior"] == "filter")
        .map(|rule| text(rule, "source_visual_id"))
        .collect();
    rules
        .iter()
        .filter(|rule| rule["behavior"] == "none")
        .map(|rule| text(rule, "source_visual_id"))
        .filter(|id| settled.insert(*id))
        .filter(|id| {
            let scoped = json!([page["page_id"], id]).to_string();
            shown.contains(*id) || shown.contains(scoped.as_str())
        })
        .map(|id| json!({"source_visual_id": id, "behavior": "none"}))
        .collect()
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
    if parameters["resets_data"] == true {
        exposed["parameters"]["resets_data"] = json!(true);
        if let Some(names) = parameters.get("reset_visuals") {
            exposed["parameters"]["reset_visuals"] = names.clone();
        }
        if let Some(sorts) = parameters.get("active_sorts") {
            exposed["parameters"]["active_sorts"] = sorts.clone();
        }
    }
    exposed
}

fn withheld_navigation(action: &Value) -> Value {
    json!({
        "kind": "bookmark",
        "trigger_source_id": action["trigger_source_id"],
        "target_page_id": null,
        "withheld": "row_security",
    })
}

fn saved_navigation(action: &Value, page: &Value, interaction: &Value) -> Value {
    let mut exposed = navigation(action);
    let filters = &action["parameters"]["active_filters"];
    let opened = action["target_page_id"]
        .as_str()
        .or(page["page_id"].as_str());
    let published = items(interaction, "pages")
        .iter()
        .filter(|page| page["page_id"].as_str() == opened)
        .flat_map(|page| items(page, "filters"))
        .filter(|filter| {
            filter["is_interactive_slicer"] == true
                && !items(filter, "target_visual_ids").is_empty()
        });
    let owners: BTreeSet<&str> = published
        .flat_map(|filter| {
            let id = text(filter, "filter_id");
            let owner = id
                .rsplit_once("::")
                .filter(|(_, index)| index.bytes().all(|byte| byte.is_ascii_digit()))
                .map_or(id, |(owner, _)| owner);
            [id, owner]
        })
        .collect();
    let replaced: Vec<&str> = items(&action["parameters"], "active_filters")
        .iter()
        .filter(|filter| filter["is_interactive_slicer"] == true)
        .map(|filter| text(filter, "filter_id"))
        .filter(|id| owners.contains(id))
        .collect();
    exposed["parameters"]["active_filters"] = filters.clone();
    exposed["parameters"]["replaced"] = json!(replaced);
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

    pub async fn runtime_row(
        &self,
        tenant_id: &str,
        version_id: &str,
    ) -> ServiceResult<(VersionContent, RuntimePage)> {
        let row = self
            .database
            .tenant_row(tenant_id, RUNTIME_SQL, &[&tenant_id, &version_id])
            .await?
            .ok_or_else(|| ServiceError::not_found("Version", version_id))?;
        Ok((VersionContent::read(&row)?, RuntimePage::read(&row)?))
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
    ) -> ServiceResult<(Arc<VersionContent>, Arc<RuntimePage>)> {
        page_row(
            self,
            &self.runtime_pages,
            &self.runtime_content,
            tenant_id,
            version_id,
            page_id,
            known_revision,
        )
        .await
    }
}

#[async_trait]
impl PageReads for PostgresStore {
    async fn revision(&self, tenant_id: &str, version_id: &str) -> ServiceResult<Option<String>> {
        self.stored_revision(tenant_id, version_id).await
    }

    async fn page(
        &self,
        tenant_id: &str,
        version_id: &str,
        page: Option<&str>,
        whole: bool,
    ) -> ServiceResult<Option<FoundPage>> {
        let statement = if whole {
            RUNTIME_PAGE_SQL.as_str()
        } else {
            RUNTIME_SLICE_SQL.as_str()
        };
        Ok(self
            .database
            .tenant_row(tenant_id, statement, &[&tenant_id, &version_id, &page])
            .await?
            .map(|row| {
                Ok::<_, ServiceError>(FoundPage {
                    content: whole.then(|| VersionContent::read(&row)).transpose()?,
                    page: RuntimePage::read(&row)?,
                })
            })
            .transpose()?)
    }

    async fn content(&self, tenant_id: &str, version_id: &str) -> ServiceResult<VersionContent> {
        let row = self
            .database
            .tenant_row(tenant_id, RUNTIME_CONTENT_SQL, &[&tenant_id, &version_id])
            .await?
            .ok_or_else(|| ServiceError::not_found("Version", version_id))?;
        VersionContent::read(&row)
    }
}

impl PostgresStore {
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
    use std::sync::atomic::{AtomicUsize, Ordering};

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
    fn recomputed_results_need_the_same_page_and_day_and_every_visual() {
        let results = RecomputedResults::default();
        let day = NaiveDate::from_ymd_opt(2026, 3, 4).unwrap();
        let key = ResultsKey {
            tenant_id: "t",
            version_id: "v",
            revision: "1:(0,1)",
            as_of: day,
        };
        let complete = Arc::new(json!({"visuals": {"Sales": {"measure:total": [3, 1, 2]}}}));
        let failed = json!({"visuals": {
            "Sales": {"measure:total": 3},
            "Costs": {"status": "data_unavailable", "reason": "query_unavailable"},
        }});
        let plan = |query: Value| json!({"visuals": [{"name": "Sales", "query": {}}, {"name": "Costs", "query": query}]});
        let failed = Arc::new(failed);
        results.keep(key, Some("Costs"), &plan(json!({})), failed.clone());
        assert!(results.get(key, Some("Costs")).is_none());
        results.keep(key, Some("Unread"), &plan(Value::Null), failed.clone());
        assert_eq!(results.get(key, Some("Unread")), Some(failed));
        let plan = plan(json!({}));
        results.keep(key, Some("Sales"), &plan, complete.clone());
        assert_eq!(results.get(key, Some("Sales")), Some(complete.clone()));
        assert!(results.get(key, Some("Costs")).is_none());
        assert!(results.get(key, None).is_none());
        let next = ResultsKey {
            as_of: day.succ_opt().unwrap(),
            ..key
        };
        for other in [
            next,
            ResultsKey {
                tenant_id: "u",
                ..key
            },
            ResultsKey {
                version_id: "w",
                ..key
            },
            ResultsKey {
                revision: "2:(0,1)",
                ..key
            },
        ] {
            assert!(results.get(other, Some("Sales")).is_none());
        }
        results.keep(next, None, &plan, complete);
        assert!(results.get(key, Some("Sales")).is_none());
    }

    fn content(revision: &str) -> VersionContent {
        let mut version = version(None);
        version.runtime_revision = revision.to_owned();
        version.presentation_ir = Some(json!({"title": "Sales"}));
        VersionContent {
            version,
            render_plan: Some(json!({"visuals": []})),
        }
    }

    fn page(revision: &str, results: Value) -> RuntimePage {
        RuntimePage {
            revision: revision.to_owned(),
            runtime_results: Some(results),
            selected_page: None,
            credential_scan: None,
        }
    }

    #[test]
    fn a_shared_row_stays_intact_when_its_documents_are_delivered() {
        let content = Arc::new(content("1:(0,1)"));
        let row = Arc::new(page("1:(0,1)", json!({"visuals": {"a": 1}})));
        let shared = content.clone().into_documents(row.clone(), None);
        assert_eq!(
            shared.plan,
            json!({"visuals": [], "metadata": {"title": "Sales"}})
        );
        assert_eq!(shared.results, json!({"visuals": {"a": 1}}));
        assert_eq!(shared.credential_scan, Value::Null);
        assert_eq!(content.render_plan, Some(json!({"visuals": []})));
        assert_eq!(row.runtime_results, Some(json!({"visuals": {"a": 1}})));
        let refreshed = content
            .clone()
            .into_documents(row.clone(), Some(json!({"visuals": {}})));
        assert_eq!(refreshed.results, json!({"visuals": {}}));
        assert_eq!(content.into_documents(row, None), shared);
    }

    #[test]
    fn a_page_weighs_everything_it_keeps() {
        let light = page("1", json!({}));
        let mut heavy = light.clone();
        heavy.credential_scan = Some(json!("x".repeat(5000)));
        assert!(heavy.weight() >= light.weight() + 5000);
    }

    struct Pages {
        revision: &'static str,
        stored: &'static str,
        whole: AtomicUsize,
        slices: AtomicUsize,
        contents: AtomicUsize,
    }

    impl Pages {
        fn new(revision: &'static str, stored: &'static str) -> Self {
            Self {
                revision,
                stored,
                whole: AtomicUsize::new(0),
                slices: AtomicUsize::new(0),
                contents: AtomicUsize::new(0),
            }
        }

        fn reads(&self) -> (usize, usize, usize) {
            (
                self.whole.load(Ordering::SeqCst),
                self.slices.load(Ordering::SeqCst),
                self.contents.load(Ordering::SeqCst),
            )
        }
    }

    #[async_trait]
    impl PageReads for Pages {
        async fn revision(&self, _: &str, _: &str) -> ServiceResult<Option<String>> {
            Ok(Some(self.revision.to_owned()))
        }
        async fn page(
            &self,
            _: &str,
            _: &str,
            page: Option<&str>,
            whole: bool,
        ) -> ServiceResult<Option<FoundPage>> {
            if whole {
                self.whole.fetch_add(1, Ordering::SeqCst);
            } else {
                self.slices.fetch_add(1, Ordering::SeqCst);
            }
            Ok(Some(FoundPage {
                content: whole.then(|| content(self.revision)),
                page: RuntimePage {
                    revision: self.revision.to_owned(),
                    runtime_results: Some(json!({"page": page})),
                    selected_page: page.map(str::to_owned),
                    credential_scan: None,
                },
            }))
        }
        async fn content(&self, _: &str, _: &str) -> ServiceResult<VersionContent> {
            self.contents.fetch_add(1, Ordering::SeqCst);
            Ok(content(self.stored))
        }
    }

    #[tokio::test]
    async fn pages_of_a_revision_share_one_read_of_the_documents() -> ServiceResult<()> {
        let reads = Pages::new("1", "1");
        let (rows, contents) = (VersionCache::default(), VersionCache::default());
        let read = |t: &'static str, page: Option<&'static str>, known: &'static str| {
            page_row(&reads, &rows, &contents, t, "v", page, Some(known))
        };
        let mut first = None;
        for page in [None, Some("Sales"), Some("Costs")] {
            let (content, row) = read("t", page, "1").await?;
            assert_eq!(row.revision, "1");
            assert_eq!(row.runtime_results, Some(json!({"page": page})));
            assert!(
                first
                    .as_ref()
                    .is_none_or(|shared| Arc::ptr_eq(shared, &content))
            );
            first = Some(content);
        }
        let first = first.ok_or_else(|| ServiceError::internal("documents are missing"))?;
        assert_eq!(reads.reads(), (1, 2, 0));
        for page in [None, Some("Sales"), Some("Costs")] {
            let (content, _) = read("t", page, "1").await?;
            assert!(Arc::ptr_eq(&first, &content));
        }
        assert_eq!(reads.reads(), (1, 2, 0));
        let (foreign, _) = read("u", None, "1").await?;
        assert!(!Arc::ptr_eq(&first, &foreign));
        assert_eq!(foreign.version.runtime_revision, "1");
        assert_eq!(reads.reads(), (2, 2, 0));

        let moved = Pages::new("2", "2");
        let (second, row) =
            page_row(&moved, &rows, &contents, "t", "v", Some("Sales"), Some("2")).await?;
        assert_eq!(
            (
                row.revision.as_str(),
                second.version.runtime_revision.as_str()
            ),
            ("2", "2")
        );
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(moved.reads(), (1, 0, 0));
        let (shared, _) =
            page_row(&moved, &rows, &contents, "t", "v", Some("Costs"), Some("2")).await?;
        assert!(Arc::ptr_eq(&second, &shared));
        assert_eq!(moved.reads(), (1, 1, 0));

        let newer = Pages::new("3", "3");
        let (shared, row) = page_row(
            &newer,
            &rows,
            &contents,
            "t",
            "v",
            Some("Overview"),
            Some("2"),
        )
        .await?;
        assert_eq!(
            (
                row.revision.as_str(),
                shared.version.runtime_revision.as_str()
            ),
            ("3", "3")
        );
        assert!(!Arc::ptr_eq(&second, &shared));
        assert_eq!(newer.reads(), (0, 1, 1));
        let racing = Pages::new("4", "5");
        let error = page_row(
            &racing,
            &rows,
            &contents,
            "t",
            "v",
            Some("Sales"),
            Some("3"),
        )
        .await
        .unwrap_err();
        assert_eq!(
            (error.status, error.code.as_str()),
            (412, "RUNTIME_MATERIALIZATION_CHANGED")
        );
        assert_eq!(racing.reads(), (0, 1, 1));
        Ok(())
    }

    #[test]
    fn viewers_learn_what_could_not_be_converted() {
        for (reason, cause) in [
            (
                "Its data is not shown because one of its filters could not be converted.",
                Some("unsupported_visual_filter"),
            ),
            (
                "Its data is not shown because its original order could not be reproduced.",
                Some("unsupported_sort"),
            ),
            (
                "source sort has no exact query translation",
                Some("unsupported_sort"),
            ),
            (
                "Its data is not shown because it uses fields or calculations that could not be converted.",
                Some("unsupported_fields"),
            ),
            (
                "PBIX projections unavailable for this model",
                Some("unsupported_fields"),
            ),
            (
                "Its data is not shown because a filter on its page could not be converted.",
                Some("unsupported_visual_filter"),
            ),
            (
                "Its data is not shown because a filter on the whole report could not be converted.",
                Some("unsupported_visual_filter"),
            ),
            (
                "page filter has no exact query translation",
                Some("unsupported_visual_filter"),
            ),
            ("another private cause", None),
        ] {
            assert_eq!(unconverted(reason), cause, "{reason}");
        }
    }

    #[test]
    fn viewer_query_issues_use_only_known_causes_and_visible_names() {
        let plan = json!({"visuals":[{"name":"a"},{"name":"b","kind":"key_influencers","data_roles":{"value":"measure:Score"}},{"name":"c"},{"name":"d"}],"metadata":{"diagnostics":[{"kind":"query","name":"c","reason":"private field needs one active many-to-one path"},{"kind":"query","name":"d","reason":"unknown private cause"},{"kind":"query","name":"hidden","reason":"unambiguous entity"}]}});
        let presentation = json!({"pages":[{"visuals":[{"visual_id":"a","properties":{"query_unavailable_reason":"visual filter has no exact query translation"}}]}]});
        assert_eq!(
            viewer_plan(plan, Some(&presentation), None, None)["metadata"]["query_issues"],
            json!([{"name":"a","reason":"unsupported_visual_filter"},{"name":"b","reason":"measure_influencer_target"},{"name":"c","reason":"missing_relationship"}])
        );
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
                    {"kind": "clear_filters", "trigger_source_id": "w"},
                    {"kind": "apply_filters", "trigger_source_id": "u"},
                ],
                "drills": [
                    {"target_visual_id": "v", "drill_through_page_id": "q"},
                    {"target_visual_id": "w", "drill_through_page_id": null},
                ],
            },
            {"page_id": "z"},
        ]});
        assert_eq!(
            viewer_plan(plan.clone(), None, Some(&interaction), None).to_string(),
            concat!(
                r#"{"visuals":[],"metadata":{"t":1,"interaction_ir":{"pages":[{"page_id":"p","#,
                r#""navigations":[{"kind":"back","trigger_source_id":"v","target_page_id":null},"#,
                r#"{"kind":"clear_filters","trigger_source_id":"w","target_page_id":null},"#,
                r#"{"kind":"apply_filters","trigger_source_id":"u","target_page_id":null}],"#,
                r#""drills":[{"target_visual_id":"v","hierarchy_levels":null,"drill_through_page_id":"q","#,
                r#""allow_drill_down":null,"allow_drill_up":null}]}]}}}"#
            )
        );
        assert_eq!(viewer_plan(plan.clone(), None, None, None), plan);
        let exposed = json!({"metadata": {"interaction_ir": {}}});
        assert_eq!(
            viewer_plan(exposed.clone(), None, Some(&interaction), None),
            exposed
        );
        assert_eq!(
            viewer_plan(json!([]), None, Some(&interaction), None),
            json!([])
        );
    }

    #[test]
    fn viewer_plan_names_the_visuals_that_filter_nothing() {
        let rule = |source: &str, behavior: Value| json!({"id": "r", "source_visual_id": source, "target_visual_ids": ["t"], "behavior": behavior});
        let plan = json!({"visuals": [
            {"name": "off"}, {"name": "[\"p\",\"scoped\"]"}, {"name": "mixed"}, {"name": "default"}, {"name": "lit"},
        ]});
        let interaction = json!({"pages": [
            {"page_id": "p", "cross_filters": [
                rule("off", json!("none")),
                rule("off", json!("none")),
                rule("scoped", json!("none")),
                rule("mixed", json!("none")),
                rule("mixed", json!("filter")),
                rule("default", json!("none")),
                rule("default", Value::Null),
                rule("lit", json!("highlight")),
                rule("hidden", json!("none")),
            ]},
            {"page_id": "q", "cross_filters": [rule("mixed", json!("filter"))]},
        ]});
        assert_eq!(
            viewer_plan(plan, None, Some(&interaction), None)["metadata"],
            json!({"interaction_ir": {"pages": [{
                "page_id": "p", "navigations": [], "drills": [],
                "cross_filters": [
                    {"source_visual_id": "off", "behavior": "none"},
                    {"source_visual_id": "scoped", "behavior": "none"},
                ],
            }]}})
        );
    }

    #[test]
    fn viewer_plan_carries_the_visuals_a_bookmark_button_sets() {
        let interaction = json!({"pages": [{"page_id": "p", "navigations": [
            {"kind": "bookmark", "trigger_source_id": "a", "parameters": {"show": ["x"], "hide": [], "other": 1}},
            {"kind": "bookmark", "trigger_source_id": "b", "target_page_id": "q", "parameters": {}},
            {"kind": "back", "trigger_source_id": "c", "parameters": {"show": ["x"], "label": "L"}},
            {"kind": "bookmark", "trigger_source_id": "d", "parameters": {"label": "Sales", "show": ["x"], "other": 1}},
            {"kind": "bookmark", "trigger_source_id": "e", "parameters": {"label": ""}},
            {"kind": "bookmark", "trigger_source_id": "f", "parameters": {"resets_data": true, "other": 1}},
            {"kind": "bookmark", "trigger_source_id": "g", "parameters": {"show": ["x"], "hide": [], "resets_data": true, "reset_visuals": ["x"]}},
        ]}]});
        let viewed = viewer_plan(json!({"visuals": []}), None, Some(&interaction), None);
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
                {
                    "kind": "bookmark", "trigger_source_id": "f", "target_page_id": null,
                    "parameters": {"resets_data": true},
                },
                {
                    "kind": "bookmark", "trigger_source_id": "g", "target_page_id": null,
                    "parameters": {"show": ["x"], "hide": [], "resets_data": true, "reset_visuals": ["x"]},
                },
            ])
        );
    }

    fn saving_page() -> Value {
        json!({"pages": [
            {"page_id": "p", "navigations": [
                {"kind": "bookmark", "trigger_source_id": "a", "target_page_id": null, "parameters": {
                    "label": "Go", "resets_data": true, "reset_visuals": ["p::s"], "active_filters": [
                        {"filter_id": "p::s", "target_field": "Sales.Region", "operator": "in", "values": ["Sentinel"],
                         "scope": "page", "target_visual_ids": ["p::v"], "is_interactive_slicer": true},
                        {"filter_id": "bookmark:p::v:1", "target_field": "Sales.Year", "operator": "in", "values": ["Sentinel"],
                         "scope": "visual", "target_visual_ids": ["p::v"], "is_interactive_slicer": false},
                    ],
                }},
                {"kind": "bookmark", "trigger_source_id": "b", "target_page_id": null, "parameters": {"resets_data": true}},
                {"kind": "back", "trigger_source_id": "c", "parameters": {"active_filters": ["Sentinel"]}},
            ], "filters": [
                {"filter_id": "p::s::0", "target_visual_ids": ["p::v"], "is_interactive_slicer": true},
                {"filter_id": "p::t", "target_visual_ids": ["p::v"], "is_interactive_slicer": true},
            ]},
        ]})
    }

    #[test]
    fn viewer_plan_carries_the_values_a_bookmark_saved() {
        let interaction = saving_page();
        let semantic = json!({"rls_intents": []});
        let viewed = viewer_plan(
            json!({"visuals": []}),
            None,
            Some(&interaction),
            Some(&semantic),
        );
        let found = &viewed["metadata"]["interaction_ir"]["pages"][0]["navigations"];
        let saved = &interaction["pages"][0]["navigations"][0]["parameters"];
        assert_eq!(
            found[0]["parameters"]["active_filters"],
            saved["active_filters"]
        );
        assert_eq!(found[0]["parameters"]["replaced"], json!(["p::s"]));
        assert_eq!(found[0]["parameters"]["reset_visuals"], json!(["p::s"]));
        assert_eq!(found[1]["parameters"], json!({"resets_data": true}));
        assert!(found[2].get("parameters").is_none());
    }

    #[test]
    fn viewer_plan_carries_the_order_a_bookmark_saved() {
        let sorts = json!([{"visual_id": "p::v", "sort_by": [
            {"expression": {"kind": "measure_ref", "name": "Total"}, "direction": "desc"},
        ]}]);
        let action = |resets_data: bool| {
            json!({"kind": "bookmark", "trigger_source_id": "a", "target_page_id": null,
                "parameters": {"resets_data": resets_data, "active_sorts": sorts}})
        };
        let interaction =
            json!({"pages": [{"page_id": "p", "navigations": [action(true), action(false)]}]});
        for semantic in [
            json!({"rls_intents": []}),
            json!({"rls_intents": [{"name": "r"}]}),
        ] {
            let viewed = viewer_plan(
                json!({"visuals": []}),
                None,
                Some(&interaction),
                Some(&semantic),
            );
            let found = &viewed["metadata"]["interaction_ir"]["pages"][0]["navigations"];
            assert_eq!(
                found[0]["parameters"],
                json!({"resets_data": true, "active_sorts": sorts})
            );
            assert!(found[1].get("parameters").is_none());
        }
    }

    #[test]
    fn viewer_plan_of_a_secured_version_withholds_saved_values() {
        let interaction = saving_page();
        let exposed = json!({"visuals": [], "metadata": {"interaction_ir": interaction}});
        let secured = json!({"rls_intents": [{"name": "r"}]});
        for semantic in [Some(&secured), Some(&Value::Null), None] {
            let viewed = viewer_plan(json!({"visuals": []}), None, Some(&interaction), semantic);
            assert!(!viewed.to_string().contains("Sentinel"), "{viewed}");
            assert_eq!(
                viewed["metadata"]["interaction_ir"]["pages"][0]["navigations"],
                json!([
                    {"kind": "bookmark", "trigger_source_id": "a", "target_page_id": null, "withheld": "row_security"},
                    {"kind": "bookmark", "trigger_source_id": "b", "target_page_id": null, "parameters": {"resets_data": true}},
                    {"kind": "back", "trigger_source_id": "c", "target_page_id": null},
                ])
            );
            let kept = viewer_plan(exposed.clone(), None, None, semantic);
            assert!(!kept.to_string().contains("Sentinel"), "{kept}");
        }
        for semantic_model in [Some(secured), None] {
            let mut stored = content("1:a");
            stored.version.semantic_model = semantic_model;
            stored.version.interaction_ir = Some(interaction.clone());
            stored.render_plan = Some(exposed.clone());
            let documents = Arc::new(stored).into_documents(Arc::new(page("p", json!({}))), None);
            assert!(!documents.plan.to_string().contains("Sentinel"));
        }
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
            viewer_plan(json!({"visuals": []}), Some(&presentation), None, None)["metadata"],
            json!({
                "page_titles": {"resumen": "Resumen de Ventas"},
                "visual_accents": {"palette": "#7C3AED", "primary": "#ff0000"},
            })
        );
    }

    #[test]
    fn viewer_plan_carries_the_look_a_visual_declares() {
        let paragraphs = json!([{"align": "center", "runs": [{"text": "Sales", "bold": true}]}]);
        let presentation = json!({"pages": [{"page_id": "p", "name": "p", "visuals": [
            {
                "visual_id": "zone",
                "style": {"border_width_px": 1.5, "border_color": "#4E79A7", "color_palette": ["#2563EB"]},
                "properties": {
                    "paragraphs": paragraphs,
                    "display_style": {"font_family": "Arial", "underline": true, "bold": true, "color": "#59A14F"},
                },
            },
            {
                "visual_id": "chart",
                "style": {"border_width_px": 0.0, "border_color": "#E5E7EB", "color_palette": ["#1F77B4", "#FF7F0E"]},
                "properties": {
                    "series_colors": {"East": "#FF0000"},
                    "color_scale": {"min_color": "#000000", "max_color": "#FFFFFF"},
                    "axes": {"value": {"show": false, "reversed": true}},
                    "axis_ranges": {"y_axis": {"start": 700.0, "end": 1200.0}},
                    "shared_axis": ["y_axis", "y_axis_2"],
                    "line_type": "step_after",
                    "label_color": "#B4B4B4",
                    "reference_lines": [{"compute": "constant", "value": 5.0}],
                },
            },
            {
                "visual_id": "plain",
                "style": {"border_width_px": 0.0, "border_color": "#E5E7EB", "color_palette": ["#2563EB"]},
                "properties": {"display_style": {"bold": true, "font_size_pt": 18.0}},
            },
        ]}]});
        let plan = json!({"visuals": [{"name": "zone"}, {"name": "chart"}, {"name": "plain"}, {"name": "other"}]});
        assert_eq!(
            viewer_plan(plan, Some(&presentation), None, None)["visuals"],
            json!([
                {"name": "zone", "look": {
                    "paragraphs": paragraphs,
                    "font_family": "Arial",
                    "underline": true,
                    "color": "#59A14F",
                    "border": {"color": "#4E79A7", "width": 1.5},
                }},
                {"name": "chart", "look": {
                    "series_colors": {"East": "#FF0000"},
                    "color_scale": {"min_color": "#000000", "max_color": "#FFFFFF"},
                    "axes": {"value": {"show": false, "reversed": true}},
                    "axis_ranges": {"y_axis": {"start": 700.0, "end": 1200.0}},
                    "shared_axis": ["y_axis", "y_axis_2"],
                    "line_type": "step_after",
                    "label_color": "#B4B4B4",
                    "reference_lines": [{"compute": "constant", "value": 5.0}],
                    "color_palette": ["#1F77B4", "#FF7F0E"],
                }},
                {"name": "plain"},
                {"name": "other"},
            ])
        );
    }

    #[test]
    fn viewer_plan_names_the_hidden_pages() {
        let presentation = json!({"pages": [
            {"page_id": "a", "name": "a", "is_hidden": true},
            {"page_id": "b", "name": "b", "is_hidden": false},
            {"page_id": "c", "name": "c"},
        ]});
        assert_eq!(
            viewer_plan(json!({"visuals": []}), Some(&presentation), None, None)["metadata"],
            json!({"hidden_pages": ["a"]})
        );
    }

    #[test]
    fn viewer_plan_carries_the_dashboard_title() {
        let named = json!({"title": "Sales overview", "pages": []});
        assert_eq!(
            viewer_plan(json!({"visuals": []}), Some(&named), None, None)["metadata"],
            json!({"title": "Sales overview"})
        );
        let kept = json!({"visuals": [], "metadata": {"title": "Kept"}});
        assert_eq!(viewer_plan(kept.clone(), Some(&named), None, None), kept);
    }

    #[test]
    fn viewer_plan_carries_only_marked_page_backgrounds() {
        let mut presentation = json!({"pages": [
            {"page_id": "dark", "name": "dark", "theme": {"background_color": "#222431"}},
            {"page_id": "white", "name": "white", "theme": {"background_color": "#ffffff"}},
            {"page_id": "unsafe", "name": "unsafe", "theme": {"background_color": "url(x)"}},
        ]});
        for origin in ["power_bi", "tableau", "studio"] {
            presentation["metadata"] = json!({"origin":origin});
            let plan = json!({"visuals":[],"metadata":{"origin":origin}});
            assert_eq!(
                viewer_plan(plan.clone(), Some(&presentation), None, None),
                plan
            );
        }
        presentation["metadata"] = json!({"pbi_backgrounds":true});
        assert_eq!(
            viewer_plan(json!({"visuals": []}), Some(&presentation), None, None)["metadata"],
            json!({"pbi_backgrounds":true,"page_backgrounds": {"dark": "#222431", "white":"#ffffff"}})
        );
        let kept = json!({"visuals": [], "metadata": {"pbi_backgrounds":true,"page_backgrounds": {"dark": "#111111"}}});
        assert_eq!(
            viewer_plan(kept.clone(), Some(&presentation), None, None),
            kept
        );
    }

    #[test]
    fn viewer_plan_carries_stored_page_pictures() {
        let digest = "a".repeat(64);
        let picture = json!({"alt": "", "fit": "contain", "sha256": digest, "content_type": "image/png", "opacity": 0.5});
        let mut presentation = json!({"metadata": {"pbi_backgrounds": true}, "pages": [
            {"page_id": "sky", "name": "sky", "width": 1280.0, "height": 720.0, "properties": {"image": picture}},
            {"page_id": "unsafe", "name": "unsafe", "properties": {"image": {"sha256": "../a"}}},
            {"page_id": "plain", "name": "plain", "properties": {}},
        ]});
        let images = |presentation: &Value| {
            viewer_plan(json!({"visuals": []}), Some(presentation), None, None)["metadata"]["page_images"]
                .clone()
        };
        assert_eq!(
            images(&presentation),
            json!({"sky": {"sha256": digest, "content_type": "image/png", "fit": "contain", "opacity": 0.5, "width": 1280.0, "height": 720.0}})
        );
        presentation["metadata"] = json!({});
        assert_eq!(images(&presentation), Value::Null);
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
            viewer_plan(edited.clone(), Some(&presentation("power_bi")), None, None)["metadata"],
            json!({
                "derivation": "d", "origin": "power_bi",
                "page_titles": {"a1": "Sales overview", "b2": "Detail"},
            })
        );
        assert_eq!(
            viewer_plan(edited, Some(&presentation("tableau")), None, None)["metadata"],
            json!({
                "derivation": "d",
                "page_titles": {"a1": "Sales overview", "b2": "Detail"},
            })
        );
        let imported = json!({"metadata": {"origin": "power_bi", "page_titles": {"a1": "Kept"}}});
        assert_eq!(
            viewer_plan(
                imported.clone(),
                Some(&presentation("power_bi")),
                None,
                None
            ),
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

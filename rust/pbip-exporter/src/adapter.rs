use crate::model::{
    DataBinding, Dataset, Entity, ExportError, Expression, Field, FilterCondition,
    INTER_SCHEMA_VERSION, InteractionIR, MAX_ALLOWED_VALUES, MAX_BINDINGS_PER_VISUAL,
    MAX_CROSS_FILTERS, MAX_DATASETS, MAX_ENTITIES, MAX_EXPR_DEPTH, MAX_FIELDS_PER_ENTITY,
    MAX_FILTER_VALUES, MAX_FILTERS, MAX_METRICS, MAX_PAGES, MAX_PARAMETERS, MAX_RELATIONSHIPS,
    MAX_RLS_INTENTS, MAX_ROWS_PER_DATASET, MAX_TOTAL_ROWS, MAX_VISUALS_PER_PAGE,
    MODEL_SCHEMA_VERSION, Metric, PBIPFile, PBIPProject, PRES_SCHEMA_VERSION, PageInteractionSpec,
    PagePresentation, Parameter, ParsedNumber, PresentationIR, SemanticModel, VisualGeometry,
    VisualPresentation, canonical_json, casefold_str, check_opaque_scope, make_approx,
    parse_json_number, py_repr_str, py_repr_str_list, safe_stem, scalar_eq_python, sha256_hex,
    uuid5_namespace_url, validate_expression_tree, validate_json_value,
};
use crate::pbir::{
    ResolvedBinding, page_id, pbir_filter_container, render_page_json, render_pages_json,
    render_report_json, render_version_json, render_visual_json, visual_id,
};
use crate::tmdl::{render_model_tmdl, render_relationships_tmdl, render_table_tmdl};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const CASE_SURROGATE_MARKER: &str = "\u{200b}";

#[derive(Clone)]
enum CaseVal {
    Unsupported,
    Val(Value),
}

#[derive(Clone, Copy)]
struct RowView<'a> {
    column_index: &'a HashMap<&'a str, usize>,
    cells: &'a [Value],
}

impl<'a> RowView<'a> {
    fn get(&self, column: &str) -> Option<&'a Value> {
        self.cells.get(*self.column_index.get(column)?)
    }
}

fn case_expression_value(
    expression: &Expression,
    row: RowView<'_>,
    parameters: &HashMap<&str, &Value>,
    calculated: &HashMap<&str, &Expression>,
    entity: &str,
    active: &mut HashSet<String>,
    depth: usize,
) -> CaseVal {
    if depth > MAX_EXPR_DEPTH {
        return CaseVal::Unsupported;
    }
    match expression.kind.as_str() {
        "literal" => CaseVal::Val(expression.value.clone()),
        "field_ref" => {
            if !entity.is_empty() && !expression.entity.is_empty() && expression.entity != entity {
                return CaseVal::Unsupported;
            }
            if let Some(calc_expr) = calculated.get(expression.name.as_str()) {
                if active.contains(&expression.name) {
                    return CaseVal::Unsupported;
                }
                active.insert(expression.name.clone());
                let res = case_expression_value(
                    calc_expr,
                    row,
                    parameters,
                    calculated,
                    entity,
                    active,
                    depth + 1,
                );
                active.remove(&expression.name);
                return res;
            }
            match row.get(&expression.name) {
                Some(v) => CaseVal::Val(v.clone()),
                None => CaseVal::Unsupported,
            }
        }
        "parameter_ref" => match parameters.get(expression.name.as_str()) {
            Some(v) => CaseVal::Val((*v).clone()),
            None => CaseVal::Unsupported,
        },
        "func" if expression.name == "split" && expression.children.len() >= 3 => {
            let CaseVal::Val(Value::String(source)) = case_expression_value(
                &expression.children[0],
                row,
                parameters,
                calculated,
                entity,
                active,
                depth + 1,
            ) else {
                return CaseVal::Unsupported;
            };
            let CaseVal::Val(Value::String(delimiter)) = case_expression_value(
                &expression.children[1],
                row,
                parameters,
                calculated,
                entity,
                active,
                depth + 1,
            ) else {
                return CaseVal::Unsupported;
            };
            let index_val = case_expression_value(
                &expression.children[2],
                row,
                parameters,
                calculated,
                entity,
                active,
                depth + 1,
            );
            let index_res: Result<Option<i64>, ()> = match index_val {
                CaseVal::Val(Value::Number(ref n)) => match parse_json_number(n) {
                    Ok(ParsedNumber::Int(s)) => match s.parse::<i64>() {
                        Ok(i) => Ok(Some(i)),
                        Err(_) => Ok(None),
                    },
                    _ => Err(()),
                },
                CaseVal::Val(Value::Bool(b)) => Ok(Some(i64::from(b))),
                _ => Err(()),
            };
            let index_opt = match index_res {
                Ok(opt) => opt,
                Err(()) => return CaseVal::Unsupported,
            };
            if delimiter.is_empty() {
                return CaseVal::Unsupported;
            }
            let Some(index) = index_opt else {
                return CaseVal::Val(Value::Null);
            };
            if index == 0 {
                return CaseVal::Unsupported;
            }
            let parts: Vec<&str> = source.split(&delimiter).collect();
            let pos_i128 = if index > 0 {
                i128::from(index) - 1
            } else {
                i128::try_from(parts.len()).unwrap_or(i128::MAX) + i128::from(index)
            };
            if let Ok(pos) = usize::try_from(pos_i128)
                && pos < parts.len()
            {
                CaseVal::Val(Value::String(parts[pos].to_string()))
            } else {
                CaseVal::Val(Value::Null)
            }
        }
        "binary" if expression.children.len() == 2 => {
            let left = case_expression_value(
                &expression.children[0],
                row,
                parameters,
                calculated,
                entity,
                active,
                depth + 1,
            );
            let right = case_expression_value(
                &expression.children[1],
                row,
                parameters,
                calculated,
                entity,
                active,
                depth + 1,
            );
            let (CaseVal::Val(l), CaseVal::Val(r)) = (left, right) else {
                return CaseVal::Unsupported;
            };
            if matches!(expression.op.as_str(), "concat" | "add")
                && let (Value::String(ls), Value::String(rs)) = (&l, &r)
            {
                return CaseVal::Val(Value::String(format!("{ls}{rs}")));
            }
            if expression.op == "eq" {
                return CaseVal::Val(Value::Bool(scalar_eq_python(&l, &r)));
            }
            if expression.op == "ne" {
                return CaseVal::Val(Value::Bool(!scalar_eq_python(&l, &r)));
            }
            CaseVal::Unsupported
        }
        "conditional" if expression.children.len() == 3 => {
            let cond = case_expression_value(
                &expression.children[0],
                row,
                parameters,
                calculated,
                entity,
                active,
                depth + 1,
            );
            let CaseVal::Val(Value::Bool(flag)) = cond else {
                return CaseVal::Unsupported;
            };
            let branch = if flag {
                &expression.children[1]
            } else {
                &expression.children[2]
            };
            case_expression_value(
                branch,
                row,
                parameters,
                calculated,
                entity,
                active,
                depth + 1,
            )
        }
        _ => CaseVal::Unsupported,
    }
}

fn case_surrogate_values(values: &[Value]) -> Option<Vec<Value>> {
    let mut bucket_order: Vec<String> = Vec::new();
    let mut variants: HashMap<String, Vec<String>> = HashMap::new();
    let mut occupied: HashSet<String> = HashSet::new();

    for value in values {
        let Value::String(s) = value else {
            continue;
        };
        let folded = casefold_str(s);
        occupied.insert(folded.clone());
        let bucket = variants.entry(folded.clone()).or_insert_with(|| {
            bucket_order.push(folded);
            Vec::new()
        });
        if !bucket.contains(s) {
            bucket.push(s.clone());
        }
    }

    let mut has_collision = false;
    for folded in &bucket_order {
        if let Some(items) = variants.get(folded)
            && items.len() > 1
        {
            has_collision = true;
            break;
        }
    }
    if !has_collision {
        return None;
    }

    let mut replacements: HashMap<String, String> = HashMap::new();
    for folded in &bucket_order {
        let Some(items) = variants.get(folded) else {
            continue;
        };
        if items.len() <= 1 {
            continue;
        }
        replacements.insert(items[0].clone(), items[0].clone());
        let mut reserved: HashSet<String> = HashSet::new();
        reserved.insert(casefold_str(&items[0]));
        for item in &items[1..] {
            let mut repeat = 1usize;
            let (candidate, folded_candidate) = loop {
                let mut cand = item.clone();
                for _ in 0..repeat {
                    cand.push_str(CASE_SURROGATE_MARKER);
                }
                let fc = casefold_str(&cand);
                if !occupied.contains(&fc) && !reserved.contains(&fc) {
                    break (cand, fc);
                }
                repeat += 1;
            };
            replacements.insert(item.clone(), candidate);
            reserved.insert(folded_candidate);
        }
    }

    let mapped = values
        .iter()
        .map(|value| match value {
            Value::String(s) => {
                Value::String(replacements.get(s).cloned().unwrap_or_else(|| s.clone()))
            }
            other => other.clone(),
        })
        .collect();
    Some(mapped)
}

fn case_surrogate_name(entity: &str, field_name: &str) -> String {
    let payload = format!("{entity}\0{field_name}");
    let digest = sha256_hex(payload.as_bytes());
    format!("__bridge_case_{}", &digest[..12])
}

pub fn validate_inputs(
    origin: &str,
    relationship_strategy: &str,
    model: &SemanticModel,
    datasets: &HashMap<String, Dataset>,
    presentation: Option<&PresentationIR>,
    interaction: Option<&InteractionIR>,
) -> Result<(), ExportError> {
    if !matches!(origin, "tableau" | "power_bi" | "unknown") {
        return Err(ExportError::value_error(format!(
            "origin must be one of ['power_bi', 'tableau', 'unknown'], got {}",
            py_repr_str(origin)
        )));
    }
    if !matches!(relationship_strategy, "" | "materialized_federation") {
        return Err(ExportError::value_error(format!(
            "unsupported relationship strategy: {}",
            py_repr_str(relationship_strategy)
        )));
    }
    if model.schema_version != MODEL_SCHEMA_VERSION {
        return Err(ExportError::value_error(format!(
            "schema_version incompatible: expected {}, received {}",
            py_repr_str(MODEL_SCHEMA_VERSION),
            py_repr_str(&model.schema_version)
        )));
    }
    if model.name.is_empty() {
        return Err(ExportError::value_error("SemanticModel.name is required"));
    }
    if !relationship_strategy.is_empty() && !model.relationships.is_empty() {
        return Err(ExportError::value_error(
            "relationship strategy cannot coexist with canonical model relationships",
        ));
    }
    if model.entities.len() > MAX_ENTITIES {
        return Err(ExportError::bounds(
            "SemanticModel entities budget exceeded",
        ));
    }
    if model.relationships.len() > MAX_RELATIONSHIPS {
        return Err(ExportError::bounds(
            "SemanticModel relationships budget exceeded",
        ));
    }
    if model.metrics.len() > MAX_METRICS {
        return Err(ExportError::bounds("SemanticModel metrics budget exceeded"));
    }
    if model.parameters.len() > MAX_PARAMETERS {
        return Err(ExportError::bounds(
            "SemanticModel parameters budget exceeded",
        ));
    }
    if model.filters.len() > MAX_FILTERS {
        return Err(ExportError::bounds("SemanticModel filters budget exceeded"));
    }
    if model.rls_intents.len() > MAX_RLS_INTENTS {
        return Err(ExportError::bounds(
            "SemanticModel rls_intents budget exceeded",
        ));
    }
    if datasets.len() > MAX_DATASETS {
        return Err(ExportError::bounds("datasets budget exceeded"));
    }

    let mut entity_names = HashSet::new();
    for entity in &model.entities {
        if entity.name.is_empty() {
            return Err(ExportError::value_error("Entity.name is required"));
        }
        if !entity_names.insert(entity.name.as_str()) {
            return Err(ExportError::value_error(format!(
                "duplicate entity name: {}",
                py_repr_str(&entity.name)
            )));
        }
        if entity.fields.len() > MAX_FIELDS_PER_ENTITY {
            return Err(ExportError::bounds("Entity fields budget exceeded"));
        }
        let mut field_names = HashSet::new();
        for field in &entity.fields {
            if field.name.is_empty() {
                return Err(ExportError::value_error("Field.name is required"));
            }
            if !field_names.insert(field.name.as_str()) {
                return Err(ExportError::value_error(format!(
                    "duplicate field names in entity {}",
                    py_repr_str(&entity.name)
                )));
            }
            if let Some(ref expr) = field.expression {
                validate_expression_tree(expr)?;
                check_opaque_scope(expr, &format!("field {}.{}", entity.name, field.name), true)?;
            }
        }
    }

    let mut metric_names = HashSet::new();
    for metric in &model.metrics {
        if metric.name.is_empty() {
            return Err(ExportError::value_error("Metric.name is required"));
        }
        if !metric_names.insert(metric.name.as_str()) {
            return Err(ExportError::value_error(format!(
                "duplicate metric name: {}",
                py_repr_str(&metric.name)
            )));
        }
        validate_expression_tree(&metric.expression)?;
        check_opaque_scope(
            &metric.expression,
            &format!("metric {}", py_repr_str(&metric.name)),
            true,
        )?;
    }

    let mut val_visits = 0usize;
    let mut param_names = HashSet::new();
    for param in &model.parameters {
        if param.name.is_empty() {
            return Err(ExportError::value_error("Parameter.name is required"));
        }
        if !param_names.insert(param.name.as_str()) {
            return Err(ExportError::value_error(format!(
                "duplicate parameter name: {}",
                py_repr_str(&param.name)
            )));
        }
        if param.allowed_values.len() > MAX_ALLOWED_VALUES {
            return Err(ExportError::bounds(
                "Parameter allowed_values budget exceeded",
            ));
        }
        validate_json_value(&param.default_value, 0, &mut val_visits)?;
        for val in &param.allowed_values {
            validate_json_value(val, 0, &mut val_visits)?;
        }
        if let Some(ref expr) = param.expression {
            validate_expression_tree(expr)?;
            check_opaque_scope(
                expr,
                &format!("parameter {}", py_repr_str(&param.name)),
                false,
            )?;
        }
    }

    let mut filter_names = HashSet::new();
    for flt in &model.filters {
        if flt.name.is_empty() {
            return Err(ExportError::value_error("Filter.name is required"));
        }
        if !filter_names.insert(flt.name.as_str()) {
            return Err(ExportError::value_error(format!(
                "duplicate filter name: {}",
                py_repr_str(&flt.name)
            )));
        }
        if flt.values.len() > MAX_FILTER_VALUES {
            return Err(ExportError::bounds("Filter values budget exceeded"));
        }
        for val in &flt.values {
            validate_json_value(val, 0, &mut val_visits)?;
        }
        validate_expression_tree(&flt.target)?;
        check_opaque_scope(
            &flt.target,
            &format!("filter {}", py_repr_str(&flt.name)),
            false,
        )?;
    }

    for rls in &model.rls_intents {
        validate_expression_tree(&rls.expression)?;
    }

    let mut total_rows = 0usize;
    for dataset in datasets.values() {
        if dataset.name.is_empty() {
            return Err(ExportError::value_error("Dataset.name es obligatorio"));
        }
        if dataset.columns.len() > MAX_FIELDS_PER_ENTITY {
            return Err(ExportError::bounds("dataset columns budget exceeded"));
        }
        let col_set: HashSet<&str> = dataset.columns.iter().map(String::as_str).collect();
        if col_set.len() != dataset.columns.len() {
            return Err(ExportError::value_error(format!(
                "columnas duplicadas en dataset {}",
                py_repr_str(&dataset.name)
            )));
        }
        if dataset.rows.len() > MAX_ROWS_PER_DATASET {
            return Err(ExportError::bounds("dataset row budget exceeded"));
        }
        total_rows = total_rows.saturating_add(dataset.rows.len());
        if total_rows > MAX_TOTAL_ROWS {
            return Err(ExportError::bounds("total row budget exceeded"));
        }
        for (idx, row) in dataset.rows.iter().enumerate() {
            if row.len() != dataset.columns.len() {
                return Err(ExportError::value_error(format!(
                    "fila {idx} no coincide con las columnas de {}",
                    py_repr_str(&dataset.name)
                )));
            }
            for val in row {
                let mut cell_visits = 0usize;
                validate_json_value(val, 0, &mut cell_visits)?;
            }
        }
    }

    if let Some(pres) = presentation {
        if pres.schema_version != PRES_SCHEMA_VERSION {
            return Err(ExportError::value_error(format!(
                "Incompatible schema_version: expected {}, got {}",
                py_repr_str(PRES_SCHEMA_VERSION),
                py_repr_str(&pres.schema_version)
            )));
        }
        if pres.pages.len() > MAX_PAGES {
            return Err(ExportError::bounds("presentation page budget exceeded"));
        }
        let mut page_ids = HashSet::new();
        for page in &pres.pages {
            if page.page_id.is_empty() || page.name.is_empty() {
                return Err(ExportError::value_error("page_id and name are required"));
            }
            if !page.width.is_finite()
                || !page.height.is_finite()
                || page.width <= 0.0
                || page.height <= 0.0
                || page.width >= 9e18
                || page.height >= 9e18
            {
                return Err(ExportError::value_error(
                    "page width and height must be positive finite numbers",
                ));
            }
            if !page_ids.insert(page.page_id.as_str()) {
                return Err(ExportError::value_error(format!(
                    "Duplicate page_id detected: {}",
                    py_repr_str(&page.page_id)
                )));
            }
            if page.visuals.len() > MAX_VISUALS_PER_PAGE {
                return Err(ExportError::bounds("visuals per page budget exceeded"));
            }
            let mut visual_ids = HashSet::new();
            for visual in &page.visuals {
                if visual.visual_id.is_empty() {
                    return Err(ExportError::value_error(
                        "visual_id must be a non-empty string",
                    ));
                }
                if !visual_ids.insert(visual.visual_id.as_str()) {
                    return Err(ExportError::value_error(format!(
                        "Duplicate visual_id {} in page {}",
                        py_repr_str(&visual.visual_id),
                        py_repr_str(&page.page_id)
                    )));
                }
                if visual.bindings.len() > MAX_BINDINGS_PER_VISUAL {
                    return Err(ExportError::bounds("visual bindings budget exceeded"));
                }
                let geom = &visual.geometry;
                if !geom.x.is_finite()
                    || !geom.y.is_finite()
                    || !geom.width.is_finite()
                    || !geom.height.is_finite()
                    || geom.x.abs() >= 9e18
                    || geom.y.abs() >= 9e18
                    || geom.width.abs() >= 9e18
                    || geom.height.abs() >= 9e18
                {
                    return Err(ExportError::value_error("visual geometry must be finite"));
                }
            }
        }
    }

    if let Some(inter) = interaction {
        if inter.schema_version != INTER_SCHEMA_VERSION {
            return Err(ExportError::value_error(format!(
                "Incompatible schema_version: expected {}, got {}",
                py_repr_str(INTER_SCHEMA_VERSION),
                py_repr_str(&inter.schema_version)
            )));
        }
        if inter.pages.len() > MAX_PAGES {
            return Err(ExportError::bounds("interaction page budget exceeded"));
        }
        if inter.global_filters.len() > MAX_FILTERS {
            return Err(ExportError::bounds(
                "interaction global_filters budget exceeded",
            ));
        }
        for flt in &inter.global_filters {
            if flt.values.len() > MAX_FILTER_VALUES {
                return Err(ExportError::bounds("filter values budget exceeded"));
            }
            for val in &flt.values {
                validate_json_value(val, 0, &mut val_visits)?;
            }
        }
        let mut page_ids = HashSet::new();
        for page in &inter.pages {
            if page.page_id.is_empty() {
                return Err(ExportError::value_error(
                    "page_id must be a non-empty string",
                ));
            }
            if !page_ids.insert(page.page_id.as_str()) {
                return Err(ExportError::value_error(format!(
                    "Duplicate page_id detected: {}",
                    py_repr_str(&page.page_id)
                )));
            }
            if page.filters.len() > MAX_FILTERS {
                return Err(ExportError::bounds("page filters budget exceeded"));
            }
            if page.cross_filters.len() > MAX_CROSS_FILTERS {
                return Err(ExportError::bounds("page cross_filters budget exceeded"));
            }
            for flt in &page.filters {
                if flt.values.len() > MAX_FILTER_VALUES {
                    return Err(ExportError::bounds("filter values budget exceeded"));
                }
                for val in &flt.values {
                    validate_json_value(val, 0, &mut val_visits)?;
                }
            }
        }
    }

    Ok(())
}

pub fn build_project(
    origin: &str,
    display_name_opt: Option<&str>,
    relationship_strategy: &str,
    model: &SemanticModel,
    datasets_input: HashMap<String, Dataset>,
    presentation: Option<&PresentationIR>,
    interaction: Option<&InteractionIR>,
) -> Result<PBIPProject, ExportError> {
    validate_inputs(
        origin,
        relationship_strategy,
        model,
        &datasets_input,
        presentation,
        interaction,
    )?;

    let (exported, omitted) = without_blended_metrics(model);
    let (dest_model, dest_datasets, case_surrogates, case_notes) =
        prepare_case_sensitive_surrogates(&exported, datasets_input, presentation);

    let mut approximations = case_notes;
    approximations.extend(omitted);
    let display_name = match display_name_opt {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => dest_model.name.clone(),
    };
    let stem = safe_stem(&display_name);
    let report_folder = format!("{stem}.Report");
    let model_folder = format!("{stem}.SemanticModel");

    let mut files = Vec::new();
    files.extend(build_semantic_model(
        &model_folder,
        &dest_model,
        &dest_datasets,
        &display_name,
        relationship_strategy,
        &mut approximations,
    )?);
    files.extend(build_report(
        &report_folder,
        &dest_model,
        &display_name,
        presentation,
        interaction,
        &case_surrogates,
        &mut approximations,
    )?);
    files.push(pbip_entry(&stem, &report_folder, &mut approximations)?);

    PBIPProject::new(
        display_name,
        origin.to_string(),
        dest_model.name,
        files,
        approximations,
    )
}

fn reads_blend(expression: &Expression, omitted: &HashSet<&str>) -> bool {
    (expression.kind == "modify" && expression.name == "blend")
        || (expression.kind == "measure_ref" && omitted.contains(expression.name.as_str()))
        || expression
            .children
            .iter()
            .any(|child| reads_blend(child, omitted))
}

fn without_blended_metrics(
    model: &SemanticModel,
) -> (Cow<'_, SemanticModel>, Vec<BTreeMap<String, String>>) {
    let mut omitted: HashSet<&str> = HashSet::new();
    loop {
        let known = omitted.len();
        for metric in &model.metrics {
            if !omitted.contains(metric.name.as_str()) && reads_blend(&metric.expression, &omitted)
            {
                omitted.insert(&metric.name);
            }
        }
        if omitted.len() == known {
            break;
        }
    }
    if omitted.is_empty() {
        return (Cow::Borrowed(model), Vec::new());
    }
    let mut exported = model.clone();
    exported
        .metrics
        .retain(|metric| !omitted.contains(metric.name.as_str()));
    let findings = model
        .metrics
        .iter()
        .filter(|metric| omitted.contains(metric.name.as_str()))
        .map(|metric| {
            make_approx(
                "blended_measure",
                &metric.name,
                "measure blends two data sources and has no exact DAX translation; not emitted",
            )
        })
        .collect();
    (Cow::Owned(exported), findings)
}

type SurrogateMap = HashMap<(String, String), String>;
type SurrogateResult = (
    SemanticModel,
    HashMap<String, Dataset>,
    SurrogateMap,
    Vec<BTreeMap<String, String>>,
);

fn prepare_case_sensitive_surrogates(
    model: &SemanticModel,
    mut datasets: HashMap<String, Dataset>,
    presentation: Option<&PresentationIR>,
) -> SurrogateResult {
    let Some(pres) = presentation else {
        return (model.clone(), datasets, HashMap::new(), Vec::new());
    };
    let mut bound_fields: HashSet<&str> = HashSet::new();
    for page in &pres.pages {
        for visual in &page.visuals {
            for binding in &visual.bindings {
                bound_fields.insert(binding.field_name.as_str());
            }
        }
    }
    let mut parameter_defaults: HashMap<&str, &Value> = HashMap::new();
    for param in &model.parameters {
        parameter_defaults.insert(param.name.as_str(), &param.default_value);
    }

    let mut surrogate_map: HashMap<(String, String), String> = HashMap::new();
    let mut notes: Vec<BTreeMap<String, String>> = Vec::new();
    let mut entities: Vec<Entity> = Vec::with_capacity(model.entities.len());

    for entity in &model.entities {
        let Some(dataset) = datasets.get_mut(&entity.name) else {
            entities.push(entity.clone());
            continue;
        };
        let rows = &mut dataset.rows;
        let columns = &mut dataset.columns;
        let mut fields = entity.fields.clone();
        let mut calculated: HashMap<&str, &Expression> = HashMap::new();
        for f in &entity.fields {
            if let Some(ref expr) = f.expression {
                calculated.insert(f.name.as_str(), expr);
            }
        }
        let mut changed = false;
        for model_field in &entity.fields {
            if !bound_fields.contains(model_field.name.as_str())
                || model_field.data_type != "string"
            {
                continue;
            }
            let column_index: HashMap<&str, usize> = columns
                .iter()
                .enumerate()
                .map(|(index, column)| (column.as_str(), index))
                .collect();
            let values: Vec<Value> = if let Some(ref expr) = model_field.expression {
                let mut evaluated = Vec::with_capacity(rows.len());
                let mut ok = true;
                for row in rows.iter() {
                    let mut active = HashSet::new();
                    match case_expression_value(
                        expr,
                        RowView {
                            column_index: &column_index,
                            cells: row,
                        },
                        &parameter_defaults,
                        &calculated,
                        &entity.name,
                        &mut active,
                        0,
                    ) {
                        CaseVal::Val(v) => evaluated.push(v),
                        CaseVal::Unsupported => {
                            ok = false;
                            break;
                        }
                    }
                }
                if !ok {
                    continue;
                }
                evaluated
            } else {
                let Some(&index) = column_index.get(model_field.name.as_str()) else {
                    continue;
                };
                rows.iter()
                    .map(|row| row.get(index).cloned().unwrap_or(Value::Null))
                    .collect()
            };

            let Some(surrogate_values) = case_surrogate_values(&values) else {
                continue;
            };
            let helper = case_surrogate_name(&entity.name, &model_field.name);
            if columns.iter().any(|c| c == &helper) {
                continue;
            }
            for (row, val) in rows.iter_mut().zip(surrogate_values) {
                row.push(val);
            }
            columns.push(helper.clone());
            fields.push(Field {
                name: helper.clone(),
                data_type: "string".to_string(),
                is_key: false,
                nullable: true,
                hidden: true,
                description: format!("case_sensitive_surrogate_for:{}", model_field.name),
                source_column: helper.clone(),
                expression: None,
            });
            surrogate_map.insert(
                (entity.name.clone(), model_field.name.clone()),
                helper.clone(),
            );
            notes.push(make_approx(
                "case_sensitive_surrogate",
                &format!("{}.{}", entity.name, model_field.name),
                format!(
                    "case-insensitive Power BI grouping for {} uses hidden {}; original field remains unchanged",
                    py_repr_str(&model_field.name),
                    py_repr_str(&helper)
                ),
            ));
            changed = true;
        }
        if changed {
            dataset.name.clone_from(&entity.name);
            let mut next_entity = entity.clone();
            next_entity.fields = fields;
            entities.push(next_entity);
        } else {
            entities.push(entity.clone());
        }
    }

    if surrogate_map.is_empty() {
        return (model.clone(), datasets, HashMap::new(), notes);
    }
    let mut updated_model = model.clone();
    updated_model.entities = entities;
    (updated_model, datasets, surrogate_map, notes)
}

fn measure_home(model: &SemanticModel) -> (String, bool) {
    if let Some(first) = model.entities.first() {
        let default = first.name.as_str();
        let collision = model.metrics.iter().any(|metric| {
            let target_entity = if metric.entity.is_empty() {
                default
            } else {
                metric.entity.as_str()
            };
            model
                .entities
                .iter()
                .filter(|e| e.name == target_entity)
                .any(|e| e.fields.iter().any(|f| f.name == metric.name))
        });
        if !collision {
            return (default.to_string(), false);
        }
    }
    let occupied: HashSet<&str> = model.entities.iter().map(|e| e.name.as_str()).collect();
    let mut candidate = "_measures".to_string();
    let mut suffix = 2usize;
    while occupied.contains(candidate.as_str()) {
        candidate = format!("_measures_{suffix}");
        suffix += 1;
    }
    (candidate, true)
}

fn metric_home(metric: &Metric, model: &SemanticModel, safe_home: &str) -> String {
    let default = model
        .entities
        .first()
        .map(|e| e.name.as_str())
        .unwrap_or(safe_home);
    let requested = if metric.entity.is_empty() {
        default
    } else {
        metric.entity.as_str()
    };
    let in_fields = model
        .entities
        .iter()
        .filter(|e| e.name == requested)
        .any(|e| e.fields.iter().any(|f| f.name == metric.name));
    if in_fields {
        safe_home.to_string()
    } else {
        requested.to_string()
    }
}

fn measure_home_placeholder(name: &str) -> Entity {
    Entity {
        name: name.to_string(),
        fields: vec![Field {
            name: "__bridge_anchor".to_string(),
            data_type: "integer".to_string(),
            is_key: true,
            nullable: true,
            hidden: false,
            description: String::new(),
            source_column: String::new(),
            expression: None,
        }],
        grain: None,
        description: String::new(),
        hidden: true,
    }
}

fn json_file(relative_path: String, data: &Value) -> Result<PBIPFile, ExportError> {
    PBIPFile::new(relative_path, canonical_json(data)?, "pbir_json")
}

fn platform_file(
    folder: &str,
    item_type: &str,
    display_name: &str,
) -> Result<PBIPFile, ExportError> {
    let manifest = json!({
        "$schema": "https://developer.microsoft.com/json-schemas/fabric/gitIntegration/platformProperties/2.0.0/schema.json",
        "metadata": { "type": item_type, "displayName": display_name },
        "config": {
            "version": "2.0",
            "logicalId": uuid5_namespace_url(&format!("bi-bridge:{folder}")),
        },
    });
    PBIPFile::new(
        format!("{folder}/.platform"),
        canonical_json(&manifest)?,
        "platform",
    )
}

fn pbip_entry(
    stem: &str,
    report_folder: &str,
    approximations: &mut Vec<BTreeMap<String, String>>,
) -> Result<PBIPFile, ExportError> {
    approximations.push(make_approx(
        "pbip_entry",
        stem,
        "manifiesto PBIP Desktop 1.0 con artefacto Report",
    ));
    let entry = json!({
        "$schema": "https://developer.microsoft.com/json-schemas/fabric/pbip/pbipProperties/1.0.0/schema.json",
        "version": "1.0",
        "artifacts": [{ "report": { "path": report_folder } }],
        "settings": { "enableAutoRecovery": true },
    });
    PBIPFile::new(
        format!("{stem}.pbip"),
        canonical_json(&entry)?,
        "pbip_entry",
    )
}

fn table_stems<'a>(names: &[&'a str]) -> HashMap<&'a str, String> {
    let reserved: HashSet<String> = names
        .iter()
        .map(|name| safe_stem(name).to_ascii_lowercase())
        .collect();
    let mut used: HashSet<String> = HashSet::new();
    let mut suffixes: HashMap<String, usize> = HashMap::new();
    let mut stems: HashMap<&str, String> = HashMap::new();
    for &name in names {
        if stems.contains_key(name) {
            continue;
        }
        let stem = safe_stem(name);
        let folded = stem.to_ascii_lowercase();
        let mut chosen = stem.clone();
        if !used.insert(folded.clone()) {
            let suffix = suffixes.entry(folded).or_insert(2);
            loop {
                chosen = format!("{stem}_{suffix}");
                *suffix += 1;
                let key = chosen.to_ascii_lowercase();
                if !reserved.contains(&key) && used.insert(key) {
                    break;
                }
            }
        }
        stems.insert(name, chosen);
    }
    stems
}

fn build_semantic_model(
    model_folder: &str,
    model: &SemanticModel,
    datasets: &HashMap<String, Dataset>,
    display_name: &str,
    relationship_strategy: &str,
    approximations: &mut Vec<BTreeMap<String, String>>,
) -> Result<Vec<PBIPFile>, ExportError> {
    let mut files = Vec::new();
    let (m_home, synthesized) = measure_home(model);
    if synthesized {
        approximations.push(make_approx(
            "measure_home",
            &model.name,
            format!(
                "medidas con conflicto columna/medida (o sin entidad) alojadas en tabla sintética {}",
                py_repr_str(&m_home)
            ),
        ));
    } else {
        approximations.push(make_approx(
            "measure_home",
            &model.name,
            format!(
                "medidas sin tabla anfitriona neutrales; asignadas a {}",
                py_repr_str(&m_home)
            ),
        ));
    }

    let mut extra_table_names = Vec::new();
    if synthesized {
        extra_table_names.push(m_home.clone());
    }
    for param in &model.parameters {
        extra_table_names.push(format!("_Parameter_{}", param.name));
    }

    let (model_tmdl, model_notes) =
        render_model_tmdl(model, &extra_table_names, relationship_strategy)?;
    let (relationships_tmdl, rel_notes) = render_relationships_tmdl(model);
    for note in model_notes.into_iter().chain(rel_notes) {
        approximations.push(make_approx("tmdl_relationship", &model.name, note));
    }
    files.push(PBIPFile::new(
        format!("{model_folder}/definition/model.tmdl"),
        model_tmdl,
        "tmdl",
    )?);
    if !relationships_tmdl.is_empty() {
        files.push(PBIPFile::new(
            format!("{model_folder}/definition/relationships.tmdl"),
            relationships_tmdl,
            "tmdl",
        )?);
    }

    let mut param_tables: HashMap<String, (Entity, Dataset, &Parameter)> = HashMap::new();
    for param in &model.parameters {
        let table_name = format!("_Parameter_{}", param.name);
        let raw_values: Vec<Value> = if !param.allowed_values.is_empty() {
            param.allowed_values.clone()
        } else if let Value::Array(items) = &param.default_value {
            items.clone()
        } else {
            vec![param.default_value.clone()]
        };
        let values: Vec<Value> = raw_values.into_iter().filter(|v| !v.is_null()).collect();
        let data_type = if matches!(param.data_type.as_str(), "unknown" | "variant") {
            "string".to_string()
        } else {
            param.data_type.clone()
        };
        let rows: Vec<Vec<Value>> = values.into_iter().map(|value| vec![value]).collect();
        let ent = Entity {
            name: table_name.clone(),
            fields: vec![Field {
                name: "Value".to_string(),
                data_type,
                is_key: false,
                nullable: true,
                hidden: false,
                description: String::new(),
                source_column: String::new(),
                expression: None,
            }],
            grain: None,
            description: String::new(),
            hidden: false,
        };
        let ds = Dataset {
            name: table_name.clone(),
            columns: vec!["Value".to_string()],
            rows,
        };
        param_tables.insert(table_name, (ent, ds, param));
    }

    let mut tables: Vec<Entity> = model.entities.clone();
    if synthesized {
        tables.push(measure_home_placeholder(&m_home));
    }
    for param in &model.parameters {
        let table_name = format!("_Parameter_{}", param.name);
        if let Some((ent, _, _)) = param_tables.get(&table_name) {
            tables.push(ent.clone());
        }
    }

    let anchor_dataset = Dataset {
        name: m_home.clone(),
        columns: vec!["__bridge_anchor".to_string()],
        rows: vec![vec![Value::Number(1.into())]],
    };

    let table_names: Vec<&str> = tables.iter().map(|table| table.name.as_str()).collect();
    let stems = table_stems(&table_names);
    for entity in &tables {
        let owns: Vec<&Metric> = model
            .metrics
            .iter()
            .filter(|m| metric_home(m, model, &m_home) == entity.name)
            .collect();
        let param_entry = param_tables.get(&entity.name);
        let dataset_ref: &Dataset = if let Some((_, ds, _)) = param_entry {
            ds
        } else if synthesized && entity.name == m_home {
            &anchor_dataset
        } else {
            datasets.get(&entity.name).ok_or_else(|| {
                ExportError::value_error(format!(
                    "dataset materializado ausente para {}",
                    py_repr_str(&entity.name)
                ))
            })?
        };
        let owns_parameters: Vec<&Parameter> = if entity.name == m_home {
            model.parameters.iter().filter(|p| !p.is_set).collect()
        } else {
            Vec::new()
        };
        let (table_tmdl, table_notes) = render_table_tmdl(
            entity,
            dataset_ref,
            &owns,
            &owns_parameters,
            param_entry.map(|(_, _, p)| *p),
        )?;
        for note in table_notes {
            approximations.push(make_approx("tmdl_table", &entity.name, note));
        }
        let stem = &stems[entity.name.as_str()];
        files.push(PBIPFile::new(
            format!("{model_folder}/definition/tables/{stem}.tmdl"),
            table_tmdl,
            "tmdl",
        )?);
    }

    files.push(platform_file(model_folder, "SemanticModel", display_name)?);
    files.push(json_file(
        format!("{model_folder}/definition.pbism"),
        &json!({
            "$schema": "https://developer.microsoft.com/json-schemas/fabric/item/semanticModel/definitionProperties/1.0.0/schema.json",
            "version": "4.2",
            "settings": {},
        }),
    )?);
    Ok(files)
}

fn derive_default_presentation(model: &SemanticModel) -> PresentationIR {
    let mut visuals = Vec::new();
    let mut x = 0.0_f64;
    let mut y = 0.0_f64;
    let mut col = 0usize;
    let (step_x, step_y, max_cols) = (420.0_f64, 320.0_f64, 3usize);

    for metric in &model.metrics {
        if metric.hidden {
            continue;
        }
        visuals.push(VisualPresentation {
            visual_id: format!("card_{}", metric.name),
            intent: "kpi_card".to_string(),
            title: metric.name.clone(),
            subtitle: String::new(),
            geometry: VisualGeometry {
                x,
                y,
                width: 400.0,
                height: 300.0,
                z_index: 0,
            },
            bindings: vec![DataBinding {
                binding_id: format!("card_{}_value", metric.name),
                field_name: metric.name.clone(),
                role: "value".to_string(),
                aggregation: None,
                format_string: None,
                display_name: None,
                sort_order: None,
            }],
            is_visible: true,
        });
        col += 1;
        x += step_x;
        if col >= max_cols {
            col = 0;
            x = 0.0;
            y += step_y;
        }
    }

    for entity in &model.entities {
        if entity.hidden {
            continue;
        }
        let shown: Vec<&Field> = entity.fields.iter().filter(|f| !f.hidden).collect();
        if shown.is_empty() {
            continue;
        }
        let bindings = shown
            .into_iter()
            .map(|f| DataBinding {
                binding_id: format!("{}_{}", entity.name, f.name),
                field_name: f.name.clone(),
                role: "value".to_string(),
                aggregation: None,
                format_string: None,
                display_name: None,
                sort_order: None,
            })
            .collect();
        visuals.push(VisualPresentation {
            visual_id: format!("table_{}", entity.name),
            intent: "table".to_string(),
            title: entity.name.clone(),
            subtitle: String::new(),
            geometry: VisualGeometry {
                x,
                y,
                width: 400.0,
                height: 300.0,
                z_index: 0,
            },
            bindings,
            is_visible: true,
        });
        col += 1;
        x += step_x;
        if col >= max_cols {
            col = 0;
            x = 0.0;
            y += step_y;
        }
    }

    PresentationIR {
        schema_version: PRES_SCHEMA_VERSION.to_string(),
        doc_id: format!("bridge_default_{}", model.name),
        title: model.name.clone(),
        pages: vec![PagePresentation {
            page_id: "overview".to_string(),
            name: "Overview".to_string(),
            display_name: "Overview".to_string(),
            is_hidden: false,
            width: 1280.0,
            height: 720.0,
            visuals,
        }],
        metadata: Value::Null,
    }
}

fn page_interaction<'a>(
    interaction: Option<&'a InteractionIR>,
    page_id_val: &str,
) -> Option<&'a PageInteractionSpec> {
    interaction?.pages.iter().find(|p| p.page_id == page_id_val)
}

fn resolve_bindings(
    bindings: &[DataBinding],
    model: &SemanticModel,
    case_surrogates: &HashMap<(String, String), String>,
) -> (Vec<ResolvedBinding>, Vec<String>) {
    let metrics: HashMap<&str, &Metric> =
        model.metrics.iter().map(|m| (m.name.as_str(), m)).collect();
    let parameters: HashSet<&str> = model.parameters.iter().map(|p| p.name.as_str()).collect();
    let mut resolved = Vec::new();
    let mut notes = Vec::new();
    let (m_home, _) = measure_home(model);

    for binding in bindings {
        let mut field_name = binding.field_name.clone();
        let role = binding.role.clone();
        if let Some(metric) = metrics.get(field_name.as_str()) {
            resolved.push(ResolvedBinding {
                role,
                kind: "measure".to_string(),
                table: metric_home(metric, model, &m_home),
                name: field_name.clone(),
                display_name: binding
                    .display_name
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(field_name),
                aggregation: binding.aggregation.clone(),
            });
            continue;
        }
        if parameters.contains(field_name.as_str()) {
            if role == "color" {
                notes.push(format!(
                    "parámetro {} omitido como categoría de color PBIR",
                    py_repr_str(&field_name)
                ));
                continue;
            }
            resolved.push(ResolvedBinding {
                role,
                kind: "column".to_string(),
                table: format!("_Parameter_{field_name}"),
                name: "Value".to_string(),
                display_name: binding
                    .display_name
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(field_name),
                aggregation: None,
            });
            continue;
        }
        let owners: Vec<(&str, &Field)> = model
            .entities
            .iter()
            .filter_map(|e| {
                e.fields
                    .iter()
                    .find(|f| f.name == field_name)
                    .map(|f| (e.name.as_str(), f))
            })
            .collect();
        if !owners.is_empty() {
            let (table, source_field) = owners[0];
            if role == "color" && source_field.data_type == "boolean" {
                notes.push(format!(
                    "campo booleano {} omitido como categoría de color PBIR",
                    py_repr_str(&field_name)
                ));
                continue;
            }
            if let Some(surrogate) = case_surrogates.get(&(table.to_string(), field_name.clone())) {
                notes.push(format!(
                    "campo {} usa surrogate case-sensitive oculto {} en PBIR",
                    py_repr_str(&field_name),
                    py_repr_str(surrogate)
                ));
                field_name = surrogate.clone();
            }
            if owners.len() > 1 {
                notes.push(format!(
                    "campo {} presente en {} tablas; resuelto a {}",
                    py_repr_str(&field_name),
                    owners.len(),
                    py_repr_str(table)
                ));
            }
            resolved.push(ResolvedBinding {
                role,
                kind: "column".to_string(),
                table: table.to_string(),
                name: field_name.clone(),
                display_name: binding
                    .display_name
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(field_name),
                aggregation: binding.aggregation.clone(),
            });
        } else {
            notes.push(format!(
                "binding {} no resuelto contra el modelo",
                py_repr_str(&field_name)
            ));
            resolved.push(ResolvedBinding {
                role,
                kind: "unresolved".to_string(),
                table: String::new(),
                name: field_name.clone(),
                display_name: binding
                    .display_name
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(field_name),
                aggregation: binding.aggregation.clone(),
            });
        }
    }
    (resolved, notes)
}

fn filter_approximation(
    approximations: &mut Vec<BTreeMap<String, String>>,
    source: &str,
    detail: impl Into<String>,
) {
    let src = if source.is_empty() {
        "unnamed_filter"
    } else {
        source
    };
    approximations.push(make_approx("filter", src, detail));
}

fn semantic_filter_target(
    model: &SemanticModel,
    target: &Expression,
) -> Option<(String, String, String)> {
    if target.kind == "measure_ref" {
        let metric = model.metrics.iter().find(|m| m.name == target.name)?;
        let (m_home, _) = measure_home(model);
        return Some((
            "measure".to_string(),
            metric_home(metric, model, &m_home),
            metric.name.clone(),
        ));
    }
    if target.kind != "field_ref" {
        return None;
    }
    if !target.entity.is_empty()
        && let Some(entity) = model.entities.iter().find(|e| e.name == target.entity)
        && entity.fields.iter().any(|f| f.name == target.name)
    {
        return Some((
            "column".to_string(),
            entity.name.clone(),
            target.name.clone(),
        ));
    }
    let owners: Vec<&str> = model
        .entities
        .iter()
        .filter(|e| e.fields.iter().any(|f| f.name == target.name))
        .map(|e| e.name.as_str())
        .collect();
    if owners.len() != 1 {
        return None;
    }
    Some((
        "column".to_string(),
        owners[0].to_string(),
        target.name.clone(),
    ))
}

fn interaction_filter_target(
    model: &SemanticModel,
    target_field: &str,
) -> Option<(String, String, String)> {
    if let Some((prefix, suffix)) = target_field.split_once('.')
        && let Some(entity) = model.entities.iter().find(|e| e.name == prefix)
        && entity.fields.iter().any(|f| f.name == suffix)
    {
        return Some((
            "column".to_string(),
            entity.name.clone(),
            suffix.to_string(),
        ));
    }
    let owners: Vec<&str> = model
        .entities
        .iter()
        .filter(|e| e.fields.iter().any(|f| f.name == target_field))
        .map(|e| e.name.as_str())
        .collect();
    let metrics: Vec<&Metric> = model
        .metrics
        .iter()
        .filter(|m| m.name == target_field)
        .collect();
    let parameters: Vec<&Parameter> = model
        .parameters
        .iter()
        .filter(|p| p.name == target_field)
        .collect();
    let candidates = owners.len() + metrics.len() + parameters.len();
    if candidates != 1 {
        return None;
    }
    if let Some(&owner) = owners.first() {
        return Some((
            "column".to_string(),
            owner.to_string(),
            target_field.to_string(),
        ));
    }
    if let Some(&metric) = metrics.first() {
        let (m_home, _) = measure_home(model);
        return Some((
            "measure".to_string(),
            metric_home(metric, model, &m_home),
            metric.name.clone(),
        ));
    }
    let param = parameters.first()?;
    Some((
        "column".to_string(),
        format!("_Parameter_{}", param.name),
        "Value".to_string(),
    ))
}

fn native_filter(
    stable_key: &str,
    display_name: &str,
    target: Option<(String, String, String)>,
    operator: &str,
    values: &[Value],
    approximations: &mut Vec<BTreeMap<String, String>>,
) -> Option<Value> {
    let source = if display_name.is_empty() {
        stable_key
    } else {
        display_name
    };
    let Some((kind, entity, property_name)) = target else {
        filter_approximation(
            approximations,
            source,
            "target field/measure is missing or ambiguous; filter not emitted to PBIR",
        );
        return None;
    };
    match pbir_filter_container(
        stable_key,
        display_name,
        &kind,
        &entity,
        &property_name,
        operator,
        values,
    ) {
        Ok((Some(container), _)) => Some(container),
        Ok((None, reason)) => {
            let msg = reason.unwrap_or_else(|| "no verified PBIR mapping".to_string());
            filter_approximation(
                approximations,
                source,
                format!("{msg}; retained only in canonical IR"),
            );
            None
        }
        Err(err) => {
            filter_approximation(
                approximations,
                source,
                format!("invalid PBIR filter literal: {}", err.message),
            );
            None
        }
    }
}

fn semantic_scope_tokens(applies_to: &[String]) -> Vec<&str> {
    let tokens: Vec<&str> = applies_to
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() {
        vec!["report"]
    } else {
        tokens
    }
}

fn page_scope_matches(token: &str, page: &PagePresentation, page_index: usize) -> bool {
    let lowered = casefold_str(token);
    let pid_cf = casefold_str(&page.page_id);
    let pname_cf = casefold_str(&page.name);
    let dname_cf = casefold_str(&page.display_name);
    let idx_str = page_index.to_string();
    let candidate = if let Some(rest) = lowered.strip_prefix("page:") {
        rest.trim()
    } else {
        lowered.as_str()
    };
    candidate == pid_cf || candidate == pname_cf || candidate == dname_cf || candidate == idx_str
}

fn visual_scope_matches(token: &str, visual_id_value: &str) -> bool {
    let lowered = casefold_str(token);
    if let Some(rest) = lowered.strip_prefix("visual:") {
        rest.trim() == casefold_str(visual_id_value)
    } else {
        false
    }
}

fn calculated_field_expression<'a>(
    model: &'a SemanticModel,
    entity: &str,
    field_name: &str,
) -> Option<(String, &'a Expression)> {
    if !entity.is_empty() {
        return model
            .entities
            .iter()
            .find(|candidate| candidate.name == entity)
            .and_then(|found| found.fields.iter().find(|field| field.name == field_name))
            .and_then(|field| {
                field
                    .expression
                    .as_ref()
                    .map(|expression| (entity.to_owned(), expression))
            });
    }
    for candidate in &model.entities {
        if let Some(field) = candidate
            .fields
            .iter()
            .find(|field| field.name == field_name)
        {
            return field
                .expression
                .as_ref()
                .map(|expression| (candidate.name.clone(), expression));
        }
    }
    None
}

fn expression_uses_fixed(
    expr: &Expression,
    model: &SemanticModel,
    seen_metrics: &mut HashSet<String>,
    seen_fields: &mut HashSet<(String, String)>,
) -> bool {
    if expr.kind == "lod" && expr.name == "fixed" {
        return true;
    }
    if expr.kind == "measure_ref"
        && let Some(metric) = model.metrics.iter().find(|metric| metric.name == expr.name)
        && seen_metrics.insert(metric.name.clone())
    {
        let found = expression_uses_fixed(&metric.expression, model, seen_metrics, seen_fields);
        seen_metrics.remove(&metric.name);
        if found {
            return true;
        }
    }
    if expr.kind == "field_ref"
        && let Some((owner, expression)) =
            calculated_field_expression(model, &expr.entity, &expr.name)
        && seen_fields.insert((owner.clone(), expr.name.clone()))
    {
        let found = expression_uses_fixed(expression, model, seen_metrics, seen_fields);
        seen_fields.remove(&(owner, expr.name.clone()));
        if found {
            return true;
        }
    }
    expr.children
        .iter()
        .any(|child| expression_uses_fixed(child, model, seen_metrics, seen_fields))
}

fn visual_uses_fixed(visual: &VisualPresentation, model: &SemanticModel) -> bool {
    let mut seen_metrics = HashSet::new();
    let mut seen_fields = HashSet::new();
    for binding in &visual.bindings {
        if let Some(metric) = model
            .metrics
            .iter()
            .find(|metric| metric.name == binding.field_name)
        {
            seen_metrics.insert(metric.name.clone());
            let found = expression_uses_fixed(
                &metric.expression,
                model,
                &mut seen_metrics,
                &mut seen_fields,
            );
            seen_metrics.remove(&metric.name);
            if found {
                return true;
            }
            continue;
        }
        let target = binding
            .field_name
            .split_once('.')
            .and_then(|(entity, field)| calculated_field_expression(model, entity, field))
            .or_else(|| calculated_field_expression(model, "", &binding.field_name));
        if let Some((owner, expression)) = target {
            let key = (owner, binding.field_name.clone());
            seen_fields.insert(key.clone());
            let found =
                expression_uses_fixed(expression, model, &mut seen_metrics, &mut seen_fields);
            seen_fields.remove(&key);
            if found {
                return true;
            }
        }
    }
    false
}

fn visual_has_context_filter(
    model: &SemanticModel,
    page: &PagePresentation,
    page_index: usize,
    visual: &VisualPresentation,
) -> bool {
    model.filters.iter().filter(|flt| flt.context).any(|flt| {
        semantic_scope_tokens(&flt.applies_to)
            .into_iter()
            .any(|scope| {
                matches!(casefold_str(scope).as_str(), "report" | "workbook")
                    || page_scope_matches(scope, page, page_index)
                    || visual_scope_matches(scope, &visual.visual_id)
            })
    })
}

fn report_filters(
    model: &SemanticModel,
    presentation: &PresentationIR,
    interaction: Option<&InteractionIR>,
    approximations: &mut Vec<BTreeMap<String, String>>,
) -> Vec<Value> {
    let mut items = Vec::new();
    for flt in &model.filters {
        let scopes = semantic_scope_tokens(&flt.applies_to);
        if scopes
            .iter()
            .any(|s| matches!(casefold_str(s).as_str(), "report" | "workbook"))
            && let Some(native) = native_filter(
                &format!("semantic:{}:report", flt.name),
                &flt.name,
                semantic_filter_target(model, &flt.target),
                &flt.operator,
                &flt.values,
                approximations,
            )
        {
            items.push(native);
        }
        for scope in scopes {
            let lowered = casefold_str(scope);
            if matches!(lowered.as_str(), "report" | "workbook")
                || lowered.starts_with("page:")
                || lowered.starts_with("visual:")
            {
                continue;
            }
            if presentation
                .pages
                .iter()
                .enumerate()
                .any(|(idx, page)| page_scope_matches(scope, page, idx + 1))
            {
                continue;
            }
            filter_approximation(
                approximations,
                &flt.name,
                format!(
                    "unknown applies_to scope {}; filter not widened to report scope",
                    py_repr_str(scope)
                ),
            );
        }
    }

    if let Some(inter) = interaction {
        let mut report_conditions: Vec<&FilterCondition> = inter.global_filters.iter().collect();
        for page in &inter.pages {
            for condition in &page.filters {
                if condition.scope == "workbook" {
                    report_conditions.push(condition);
                }
            }
        }
        for condition in report_conditions {
            let display = if condition.name.is_empty() {
                condition.filter_id.as_str()
            } else {
                condition.name.as_str()
            };
            if let Some(native) = native_filter(
                &format!("interaction:{}:report", condition.filter_id),
                display,
                interaction_filter_target(model, &condition.target_field),
                &condition.operator,
                &condition.values,
                approximations,
            ) {
                items.push(native);
            }
        }
    }
    items
}

fn page_filters(
    model: &SemanticModel,
    page: &PagePresentation,
    page_index: usize,
    page_inter: Option<&PageInteractionSpec>,
    approximations: &mut Vec<BTreeMap<String, String>>,
) -> Vec<Value> {
    let mut items = Vec::new();
    for flt in &model.filters {
        let scopes = semantic_scope_tokens(&flt.applies_to);
        if !scopes
            .iter()
            .any(|s| page_scope_matches(s, page, page_index))
        {
            continue;
        }
        if let Some(native) = native_filter(
            &format!("semantic:{}:page:{}", flt.name, page.page_id),
            &flt.name,
            semantic_filter_target(model, &flt.target),
            &flt.operator,
            &flt.values,
            approximations,
        ) {
            items.push(native);
        }
    }
    let Some(inter) = page_inter else {
        return items;
    };
    for condition in &inter.filters {
        if condition.scope != "page" || !condition.target_visual_ids.is_empty() {
            continue;
        }
        let display = if condition.name.is_empty() {
            condition.filter_id.as_str()
        } else {
            condition.name.as_str()
        };
        if let Some(native) = native_filter(
            &format!("interaction:{}:page:{}", condition.filter_id, page.page_id),
            display,
            interaction_filter_target(model, &condition.target_field),
            &condition.operator,
            &condition.values,
            approximations,
        ) {
            items.push(native);
        }
    }
    items
}

fn visual_filters(
    model: &SemanticModel,
    visual: &VisualPresentation,
    page_inter: Option<&PageInteractionSpec>,
    approximations: &mut Vec<BTreeMap<String, String>>,
) -> Vec<Value> {
    let mut items = Vec::new();
    for flt in &model.filters {
        let scopes = semantic_scope_tokens(&flt.applies_to);
        if !scopes
            .iter()
            .any(|s| visual_scope_matches(s, &visual.visual_id))
        {
            continue;
        }
        if let Some(native) = native_filter(
            &format!("semantic:{}:visual:{}", flt.name, visual.visual_id),
            &flt.name,
            semantic_filter_target(model, &flt.target),
            &flt.operator,
            &flt.values,
            approximations,
        ) {
            items.push(native);
        }
    }
    let Some(inter) = page_inter else {
        return items;
    };
    for condition in &inter.filters {
        let target_ids: HashSet<&str> = condition
            .target_visual_ids
            .iter()
            .map(String::as_str)
            .collect();
        if condition.is_interactive_slicer {
            if visual.visual_id != condition.filter_id || condition.values.is_empty() {
                continue;
            }
        } else {
            let applies = target_ids.contains(visual.visual_id.as_str())
                || (condition.scope == "visual" && target_ids.is_empty());
            if !applies {
                continue;
            }
            if condition.scope == "visual" && target_ids.is_empty() {
                let source = if condition.name.is_empty() {
                    condition.filter_id.as_str()
                } else {
                    condition.name.as_str()
                };
                filter_approximation(
                    approximations,
                    source,
                    "visual-scoped filter has no target_visual_ids; filter not widened to every visual",
                );
                continue;
            }
        }
        let display = if condition.name.is_empty() {
            condition.filter_id.as_str()
        } else {
            condition.name.as_str()
        };
        if let Some(mut native) = native_filter(
            &format!(
                "interaction:{}:visual:{}",
                condition.filter_id, visual.visual_id
            ),
            display,
            interaction_filter_target(model, &condition.target_field),
            &condition.operator,
            &condition.values,
            approximations,
        ) {
            if condition.is_interactive_slicer {
                native["selection"] = Value::Bool(true);
            }
            items.push(native);
        }
    }
    items
}

fn visual_interactions(
    page: &PagePresentation,
    page_inter: Option<&PageInteractionSpec>,
    approximations: &mut Vec<BTreeMap<String, String>>,
) -> Vec<BTreeMap<String, String>> {
    let Some(inter) = page_inter else {
        return Vec::new();
    };
    let known: BTreeSet<&str> = page.visuals.iter().map(|v| v.visual_id.as_str()).collect();
    let mut entries: Vec<BTreeMap<String, String>> = Vec::new();
    let mut seen: HashSet<(String, String, String)> = HashSet::new();

    for rule in &inter.cross_filters {
        let pbir_type = match rule.behavior.as_str() {
            "filter" => Some("DataFilter"),
            "highlight" => Some("HighlightFilter"),
            "none" => Some("NoFilter"),
            _ => None,
        };
        if !known.contains(rule.source_visual_id.as_str()) || pbir_type.is_none() {
            approximations.push(make_approx(
                "interaction_cross_filter",
                &rule.rule_id,
                "source visual missing or interaction behavior unsupported; not emitted",
            ));
            continue;
        }
        let ptype = pbir_type.unwrap_or_default().to_string();
        if rule.target_visual_ids.is_empty() {
            approximations.push(make_approx(
                "interaction_cross_filter",
                &rule.rule_id,
                "no target visuals declared; default PBIR interaction remains in effect",
            ));
            continue;
        }
        let source = visual_id(&page.name, &rule.source_visual_id);
        for target_visual_id in &rule.target_visual_ids {
            if !known.contains(target_visual_id.as_str()) {
                approximations.push(make_approx(
                    "interaction_cross_filter",
                    &rule.rule_id,
                    format!(
                        "target visual {} missing; edge not emitted",
                        py_repr_str(target_visual_id)
                    ),
                ));
                continue;
            }
            let target = visual_id(&page.name, target_visual_id);
            let mut edges = vec![(source.clone(), target.clone(), ptype.clone())];
            if rule.bidirectional {
                edges.push((target, source.clone(), ptype.clone()));
            }
            for edge in edges {
                if seen.insert(edge.clone()) {
                    let mut m = BTreeMap::new();
                    m.insert("source".to_string(), edge.0);
                    m.insert("target".to_string(), edge.1);
                    m.insert("type".to_string(), edge.2);
                    entries.push(m);
                }
            }
        }
    }

    let mut occupied_pairs: HashSet<(String, String)> = entries
        .iter()
        .map(|e| (e["source"].clone(), e["target"].clone()))
        .collect();
    for condition in &inter.filters {
        if !condition.is_interactive_slicer || condition.target_visual_ids.is_empty() {
            continue;
        }
        if !known.contains(condition.filter_id.as_str()) {
            approximations.push(make_approx(
                "interaction_slicer",
                &condition.filter_id,
                "interactive slicer source visual missing; target edges not emitted",
            ));
            continue;
        }
        let requested: BTreeSet<&str> = condition
            .target_visual_ids
            .iter()
            .map(String::as_str)
            .collect();
        let missing: Vec<String> = requested
            .iter()
            .filter(|id| !known.contains(**id))
            .map(|id| (*id).to_string())
            .collect();
        if !missing.is_empty() {
            approximations.push(make_approx(
                "interaction_slicer",
                &condition.filter_id,
                format!("target visual(s) missing: {}", py_repr_str_list(&missing)),
            ));
        }
        let source = visual_id(&page.name, &condition.filter_id);
        for target_visual_id in &known {
            if *target_visual_id == condition.filter_id.as_str() {
                continue;
            }
            let target = visual_id(&page.name, target_visual_id);
            let pair = (source.clone(), target.clone());
            if !occupied_pairs.insert(pair) {
                continue;
            }
            let interaction_type = if requested.contains(*target_visual_id) {
                "DataFilter"
            } else {
                "NoFilter"
            };
            let mut m = BTreeMap::new();
            m.insert("source".to_string(), source.clone());
            m.insert("target".to_string(), target);
            m.insert("type".to_string(), interaction_type.to_string());
            entries.push(m);
        }
    }
    entries
}

fn record_unemitted_interactions(
    page: &PagePresentation,
    page_inter: Option<&PageInteractionSpec>,
    approximations: &mut Vec<BTreeMap<String, String>>,
) {
    let Some(inter) = page_inter else {
        return;
    };
    let categories = [
        ("selection", inter.selections.len()),
        ("drill", inter.drills.len()),
        ("tooltip", inter.tooltips.len()),
        ("navigation", inter.navigations.len()),
    ];
    for (kind, count) in categories {
        if count == 0 {
            continue;
        }
        approximations.push(make_approx(
            &format!("interaction_{kind}"),
            &page.page_id,
            format!(
                "{count} {kind} interaction(s) retained in canonical InteractionIR; no verified PBIR emission in this slice"
            ),
        ));
    }
}

fn build_report(
    report_folder: &str,
    model: &SemanticModel,
    display_name: &str,
    presentation_opt: Option<&PresentationIR>,
    interaction: Option<&InteractionIR>,
    case_surrogates: &HashMap<(String, String), String>,
    approximations: &mut Vec<BTreeMap<String, String>>,
) -> Result<Vec<PBIPFile>, ExportError> {
    let mut files = Vec::new();
    let definition = format!("{report_folder}/definition");

    let derived;
    let presentation = match presentation_opt {
        Some(pres) => pres,
        None => {
            derived = derive_default_presentation(model);
            approximations.push(make_approx(
                "presentation",
                &model.name,
                "sin PresentationIR: layout por defecto derivado del modelo",
            ));
            &derived
        }
    };

    let rep_filters = report_filters(model, presentation, interaction, approximations);
    files.push(json_file(
        format!("{definition}/version.json"),
        &render_version_json(),
    )?);
    files.push(json_file(
        format!("{definition}/report.json"),
        &render_report_json(&rep_filters),
    )?);

    let mut page_ids = Vec::with_capacity(presentation.pages.len());
    for (idx, page) in presentation.pages.iter().enumerate() {
        let page_index = idx + 1;
        let pid = page_id(&page.name);
        page_ids.push(pid.clone());
        let page_dir = format!("{definition}/pages/{pid}");
        let page_inter = page_interaction(interaction, &page.page_id);
        let p_filters = page_filters(model, page, page_index, page_inter, approximations);
        let vis_inter = visual_interactions(page, page_inter, approximations);
        record_unemitted_interactions(page, page_inter, approximations);
        files.push(json_file(
            format!("{page_dir}/page.json"),
            &render_page_json(page, &pid, &p_filters, &vis_inter)?,
        )?);

        for visual in &page.visuals {
            let (resolved, bind_notes) = resolve_bindings(&visual.bindings, model, case_surrogates);
            for note in bind_notes {
                approximations.push(make_approx("binding", &visual.visual_id, note));
            }
            let v_filters = visual_filters(model, visual, page_inter, approximations);
            if visual_has_context_filter(model, page, page_index, visual)
                && visual_uses_fixed(visual, model)
            {
                approximations.push(make_approx(
                    "context_filter",
                    &visual.visual_id,
                    "context filter exported as a regular PBIR filter; FIXED totals can differ from Tableau",
                ));
            }
            let (visual_doc, vis_notes) = render_visual_json(page, visual, &resolved, &v_filters)?;
            for note in vis_notes {
                approximations.push(make_approx("visual", &visual.visual_id, note));
            }
            let vid = visual_id(&page.name, &visual.visual_id);
            files.push(json_file(
                format!("{page_dir}/visuals/{vid}/visual.json"),
                &visual_doc,
            )?);
        }
    }

    files.push(json_file(
        format!("{definition}/pages/pages.json"),
        &render_pages_json(&page_ids),
    )?);
    files.push(json_file(
        format!("{report_folder}/definition.pbir"),
        &json!({
            "$schema": "https://developer.microsoft.com/json-schemas/fabric/item/report/definitionProperties/2.0.0/schema.json",
            "version": "4.0",
            "datasetReference": {
                "byPath": { "path": format!("../{}.SemanticModel", safe_stem(display_name)) }
            },
        }),
    )?);
    files.push(platform_file(report_folder, "Report", display_name)?);
    Ok(files)
}

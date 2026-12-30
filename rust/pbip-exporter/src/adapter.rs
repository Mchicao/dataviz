use crate::axis_start::{write_axis_starts, write_scaled_formats};
use crate::blanks::mark_never_blank;
use crate::bookmarks::{SavedPage, bookmark_documents};
use crate::colors::{LOST_SCALE, has_measure_colors, write_measure_colors};
use crate::dax::{Fidelity, expression_to_dax};
use crate::formatting::{Fields, write_formatting};
use crate::inline_text::{LOST_TEXT, has_ranked_text, loses_ranked_text, place_ranked_text};
use crate::kept_rows::{has_visual_filters, write_kept_rows};
use crate::model::{
    DataBinding, Dataset, Entity, ExportError, ExportRequest, Expression, Field, FilterCondition,
    INTER_SCHEMA_VERSION, InteractionIR, MAX_ALLOWED_VALUES, MAX_BINDINGS_PER_VISUAL,
    MAX_CROSS_FILTERS, MAX_DATASETS, MAX_ENTITIES, MAX_EXPR_DEPTH, MAX_FIELDS_PER_ENTITY,
    MAX_FILTER_VALUES, MAX_FILTERS, MAX_METRICS, MAX_PAGES, MAX_PARAMETERS, MAX_RELATIONSHIPS,
    MAX_RLS_INTENTS, MAX_ROWS_PER_DATASET, MAX_TOTAL_ROWS, MAX_VISUALS_PER_PAGE,
    MODEL_SCHEMA_VERSION, Metric, PBIPFile, PBIPProject, PRES_SCHEMA_VERSION, PageInteractionSpec,
    PagePresentation, Parameter, ParsedNumber, PresentationIR, SemanticModel, VisualGeometry,
    VisualPresentation, canonical_json, casefold_str, check_opaque_scope, make_approx,
    parse_json_number, py_repr_str, py_repr_str_list, scalar_eq_python, sha256_hex,
    uuid5_namespace_url, validate_expression_tree, validate_json_value,
};
use crate::months::name_months;
use crate::page_details::{
    Actions, add_page_picture, empty_visuals, tab_orders, without_actions_of, without_visuals,
};
use crate::panels::{
    follow_panels, has_lines, has_panels, is_from_tableau, name_sources, place_lines, split_panels,
};
use crate::pbir::{
    CELL_TEXT, CUSTOM_THEME_NAME, DEFAULT_SCALE, FilterTarget, ResolvedBinding, aggregate_function,
    has_shaded_cells, hide_totals, image_resource, is_unreadable, loses_labels, lost_looks,
    lost_measure_color, moved_middle, page_id, pbir_filter_container, picture_resource,
    ranking_filter, render_custom_theme_json, render_page_json, render_pages_json,
    render_report_json_with_theme, render_version_json, render_visual_json, role_family, visual_id,
    write_totals,
};
use crate::references::KnownNames;
use crate::row_values::{bind_aggregates, with_row_values};
use crate::rows::{Row, Rows, TableFiles, case_surrogates, write_error};
use crate::sheets::{has_table_calculations, write_table_calculations};
use crate::small_rows::{has_row_values, move_row_values, write_small_rows};
use crate::sorting::{
    bind_sort_columns, declares_sorts, has_hidden_sorts, loses_sort, write_hidden_sorts,
};
use crate::tmdl::{render_model_tmdl, render_relationships_tmdl, write_table_tmdl};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write;

const INVALID_MEASURE: &str = "ERROR(\"pbix_invalid_measure:";
const MISSING_MEASURE: &str = "This visual was not exported because DataVIZ cannot read its main measure, for example when it uses a calculation group. Add the measure again in Power BI.";

fn safe_stem(name: &str) -> String {
    let mut stem = crate::model::safe_stem(name);
    stem.truncate(80);
    let lower = stem.to_ascii_lowercase();
    if matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
        || matches!(
            lower.as_bytes(),
            [b'c', b'o', b'm', b'1'..=b'9'] | [b'l', b'p', b't', b'1'..=b'9']
        )
    {
        stem.push('_');
    }
    stem
}

#[derive(Clone)]
enum CaseVal {
    Unsupported,
    Val(Value),
}

#[derive(Clone, Copy)]
struct RowView<'a> {
    column_index: &'a HashMap<&'a str, usize>,
    cells: Row<'a>,
}

impl<'a> RowView<'a> {
    fn get(&self, column: &str) -> Option<&'a Value> {
        self.cells.get(*self.column_index.get(column)?)
    }
}

fn joined_truth(op: &str, left: &Value, right: &Value) -> CaseVal {
    let truth = |value: &Value| match value {
        Value::Null => Some(None),
        Value::Bool(flag) => Some(Some(*flag)),
        _ => None,
    };
    let (Some(left), Some(right)) = (truth(left), truth(right)) else {
        return CaseVal::Unsupported;
    };
    let decisive = op == "or";
    if left == Some(decisive) || right == Some(decisive) {
        CaseVal::Val(Value::Bool(decisive))
    } else if left.is_none() || right.is_none() {
        CaseVal::Val(Value::Null)
    } else {
        CaseVal::Val(Value::Bool(!decisive))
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
            if matches!(expression.op.as_str(), "and" | "or") {
                return joined_truth(&expression.op, &l, &r);
            }
            CaseVal::Unsupported
        }
        "unary" if expression.op == "not" && expression.children.len() == 1 => {
            match case_expression_value(
                &expression.children[0],
                row,
                parameters,
                calculated,
                entity,
                active,
                depth + 1,
            ) {
                CaseVal::Val(Value::Null) => CaseVal::Val(Value::Bool(true)),
                CaseVal::Val(Value::Bool(flag)) => CaseVal::Val(Value::Bool(!flag)),
                _ => CaseVal::Unsupported,
            }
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
            let flag = match cond {
                CaseVal::Val(Value::Bool(flag)) => flag,
                CaseVal::Val(Value::Null) => false,
                _ => return CaseVal::Unsupported,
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
        let Rows::Held(rows) = &dataset.rows else {
            continue;
        };
        for (idx, row) in rows.iter().enumerate() {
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
    request: ExportRequest,
    tables: Option<&mut dyn TableFiles>,
) -> Result<PBIPProject, ExportError> {
    let model = request
        .model
        .as_ref()
        .ok_or_else(|| ExportError::invalid("missing model for build_project"))?;
    let relationship_strategy = request.relationship_strategy.as_str();
    let mut datasets_input = request.datasets;
    let presentation = request.presentation.as_ref();
    let interaction = request.interaction.as_ref();
    validate_inputs(
        &request.origin,
        relationship_strategy,
        model,
        &datasets_input,
        presentation,
        interaction,
    )?;

    let by_row = with_row_values(model)?;
    let anchored = with_measure_tables(&by_row, &mut datasets_input);
    let (blendless, omitted) = without_blended_metrics(&anchored);
    let (written, unwritten) = without_unwritten_formulas(&blendless);
    let (exported, missing) = without_missing_columns(&written, &datasets_input);
    let (exported, broken) = without_broken_references(exported);
    let (mut dest_model, dest_datasets, case_surrogates, case_notes) =
        prepare_case_sensitive_surrogates(&exported, datasets_input, presentation);
    let mut view = presentation.map(Cow::Borrowed);
    if let Some(view) = &mut view
        && has_lines(view)
    {
        place_lines(view.to_mut());
    }
    if let Some(view) = &mut view
        && view
            .pages
            .iter()
            .flat_map(|p| &p.visuals)
            .flat_map(|v| &v.bindings)
            .any(|b| b.aggregation.as_deref() == Some("year"))
    {
        bind_years(&mut dest_model, view.to_mut())?;
    }
    if let Some(view) = &mut view
        && view
            .pages
            .iter()
            .flat_map(|page| &page.visuals)
            .flat_map(|visual| &visual.bindings)
            .any(|binding| binding.aggregation.is_some())
    {
        bind_aggregates(&mut dest_model, view.to_mut(), &case_surrogates);
    }
    let mut approximations = case_notes;
    if let Some(view) = &mut view
        && declares_sorts(view)
    {
        approximations.extend(bind_sort_columns(
            &mut dest_model,
            &dest_datasets,
            view.to_mut(),
            &case_surrogates,
        ));
    }
    let mut interaction = interaction.map(Cow::Borrowed);
    let invalid = invalid_measures(model);
    if let Some(view) = &mut view {
        if !invalid.is_empty() {
            without_lost_values(view, &invalid, model);
        }
        let (empty, lost) = empty_visuals(view, interaction.as_deref());
        if !empty.is_empty() {
            without_visuals(view.to_mut(), &empty);
            if let Some(interaction) = &mut interaction {
                without_actions_of(interaction.to_mut(), &empty);
            }
        }
        approximations.extend(lost);
    }
    mark_never_blank(&mut dest_model);
    if let Some(view) = &mut view
        && is_from_tableau(view)
    {
        name_months(&mut dest_model, view.to_mut());
        if has_row_values(view) {
            move_row_values(view.to_mut());
        }
    }
    if has_table_calculations(&dest_model) {
        write_table_calculations(
            &mut dest_model,
            view.as_mut().map(Cow::to_mut),
            interaction.as_deref(),
            &case_surrogates,
            &dest_datasets,
        );
        if let (Some(view), Some(interaction)) = (&mut view, &mut interaction)
            && has_visual_filters(interaction)
        {
            write_kept_rows(
                &mut dest_model,
                view.to_mut(),
                interaction.to_mut(),
                &case_surrogates,
                &dest_datasets,
            );
        }
    }
    let mut splits = Vec::new();
    if let Some(view) = &mut view
        && has_panels(view, &dest_model)
    {
        splits = split_panels(view.to_mut(), &mut dest_model);
        if let Some(interaction) = &mut interaction {
            follow_panels(interaction.to_mut(), &splits);
        }
    }
    if let Some(view) = &mut view
        && is_from_tableau(view)
    {
        write_small_rows(view.to_mut(), &dest_model, &dest_datasets);
        write_axis_starts(view.to_mut(), &dest_model, &dest_datasets);
        write_scaled_formats(view.to_mut(), &mut dest_model);
    }
    let interaction = interaction.as_deref();
    if let Some(view) = &mut view
        && has_hidden_sorts(view)
    {
        write_hidden_sorts(&mut dest_model, view.to_mut(), &case_surrogates);
    }
    if let Some(presentation) = view.as_deref() {
        bind_window_axes(&mut dest_model, presentation, &case_surrogates);
    }
    if let Some(view) = &mut view
        && has_measure_colors(&dest_model, view, &case_surrogates, &dest_datasets)
    {
        write_measure_colors(
            &mut dest_model,
            view.to_mut(),
            &case_surrogates,
            &dest_datasets,
        );
    }
    if let Some(view) = &mut view
        && has_ranked_text(view)
    {
        place_ranked_text(&dest_model, view.to_mut(), &case_surrogates);
    }
    let presentation = view.as_deref();

    approximations.extend(omitted);
    approximations.extend(unwritten);
    approximations.extend(missing);
    approximations.extend(broken);
    let display_name = match request.display_name {
        Some(name) if !name.is_empty() => name,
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
        tables,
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
    name_sources(&mut approximations, &splits);

    PBIPProject::new(
        display_name,
        request.origin,
        dest_model.name,
        files,
        approximations,
    )
}

pub(crate) fn measures_read<'a>(expression: &'a Expression, out: &mut Vec<&'a str>) {
    if expression.kind == "measure_ref" {
        out.push(&expression.name);
    }
    for child in &expression.children {
        measures_read(child, out);
    }
}

fn bind_years(model: &mut SemanticModel, view: &mut PresentationIR) -> Result<(), ExportError> {
    for binding in view
        .pages
        .iter_mut()
        .flat_map(|p| &mut p.visuals)
        .flat_map(|v| &mut v.bindings)
    {
        if binding.aggregation.as_deref() != Some("year") {
            continue;
        }
        let source = &binding.field_name;
        let qualified = qualified_field(model, source);
        let mut owners = model
            .entities
            .iter()
            .filter_map(|e| e.fields.iter().find(|f| &f.name == source).map(|f| (e, f)));
        let Some((entity, field)) =
            qualified.or_else(|| owners.next().filter(|_| owners.next().is_none()))
        else {
            continue;
        };
        if !matches!(field.data_type.as_str(), "date" | "datetime" | "timestamp") {
            continue;
        }
        let table = entity.name.clone();
        let mut year = format!("{} (year)", field.name);
        let existing = entity.fields.iter().find(|candidate| candidate.data_type == "integer" && candidate.expression.as_ref().is_some_and(|expr| {
            expr.kind == "func" && expr.name == "year" && matches!(expr.children.as_slice(), [child] if child.kind == "field_ref" && child.name == field.name && (child.entity.is_empty() || child.entity == table))
        }));
        if let Some(found) = existing {
            year.clone_from(&found.name);
        } else {
            while entity
                .fields
                .iter()
                .any(|f| casefold_str(&f.name) == casefold_str(&year))
                || model
                    .metrics
                    .iter()
                    .any(|m| casefold_str(&m.name) == casefold_str(&year))
            {
                year.push('_');
            }
            let column: Field = serde_json::from_value(json!({
                "name":year,"data_type":"integer","expression":{"kind":"func","name":"year","children":[
                    {"kind":"field_ref","name":field.name,"data_type":field.data_type}
                ]}
            })).map_err(|e| ExportError::invalid(e.to_string()))?;
            if let Some(owner) = model.entities.iter_mut().find(|e| e.name == table) {
                owner.fields.push(column);
            }
        }
        binding.field_name = format!("{table}.{year}");
        binding.aggregation = None;
        binding.format_string = Some("0".into());
        binding.sort_order.get_or_insert_with(|| "asc".into());
    }
    Ok(())
}

pub(crate) fn contains_window(expr: &Expression) -> bool {
    expr.kind == "window" || expr.children.iter().any(contains_window)
}

fn bind_window_axes(
    model: &mut SemanticModel,
    presentation: &PresentationIR,
    surrogates: &HashMap<(String, String), String>,
) {
    let mut axes = HashMap::new();
    let windows: HashSet<_> = model
        .metrics
        .iter()
        .filter(|m| contains_window(&m.expression))
        .map(|m| m.name.as_str())
        .collect();
    if windows.is_empty() {
        return;
    }
    let reads: HashMap<&str, Vec<&str>> = model
        .metrics
        .iter()
        .map(|metric| {
            let mut read = Vec::new();
            measures_read(&metric.expression, &mut read);
            (metric.name.as_str(), read)
        })
        .collect();
    let metrics: HashMap<_, _> = model
        .metrics
        .iter()
        .map(|m| (m.name.as_str(), m.entity.as_str()))
        .collect();
    for visual in presentation.pages.iter().flat_map(|p| &p.visuals) {
        let mut pending: Vec<&str> = visual
            .bindings
            .iter()
            .map(|b| b.field_name.as_str())
            .collect();
        let mut reached = HashSet::new();
        while let Some(name) = pending.pop() {
            if reached.insert(name) {
                pending.extend(reads.get(name).into_iter().flatten().copied());
            }
        }
        if reached.is_disjoint(&windows)
            || visual.properties["query_unavailable_reason"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        {
            continue;
        }
        let mut columns = Vec::new();
        let mut table = String::new();
        let mut rows = false;
        let mut cols = false;
        let valid = visual.bindings.iter().all(|binding| {
            let name = binding.field_name.as_str();
            if let Some(op) = binding.aggregation.as_deref().filter(|s| !s.is_empty()) {
                return aggregate_function(op).is_some();
            }
            if metrics.contains_key(name) {
                return true;
            }
            let mut owners = model
                .entities
                .iter()
                .filter_map(|e| e.fields.iter().find(|f| f.name == name).map(|f| (e, f)));
            let Some((entity, field)) = qualified_field(model, name)
                .or_else(|| owners.next().filter(|_| owners.next().is_none()))
            else {
                return false;
            };
            if !table.is_empty() && table != entity.name {
                return false;
            }
            table.clone_from(&entity.name);
            rows |= matches!(binding.role.as_str(), "row" | "y_axis");
            cols |= matches!(binding.role.as_str(), "column" | "x_axis");
            let column_name = surrogates
                .get(&(table.clone(), field.name.clone()))
                .unwrap_or(&field.name);
            let column = format!(
                "{}{}",
                crate::dax::quote_table(&table),
                crate::dax::bracket_column(column_name)
            );
            if !columns.contains(&column) {
                columns.push(column);
            }
            true
        });
        let axis = columns.join(", ");
        for &name in reached.intersection(&windows) {
            let Some(owner) = metrics.get(name) else {
                continue;
            };
            let current = if valid && !(rows && cols) && *owner == table {
                axis.as_str()
            } else {
                ""
            };
            let previous = axes
                .entry(name.to_owned())
                .or_insert_with(|| current.to_owned());
            if previous.as_str() != current {
                previous.clear();
            }
        }
    }
    for metric in &mut model.metrics {
        if let Some(axis) = axes.remove(metric.name.as_str()) {
            metric.window_axis = axis;
        }
    }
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

fn reads_missing(
    expression: &Expression,
    default_entity: &str,
    missing: &HashSet<(&str, &str)>,
) -> bool {
    let owner = match expression.entity.as_str() {
        "" => default_entity,
        entity => entity,
    };
    let is_missing = match expression.kind.as_str() {
        "field_ref" => missing.contains(&(owner, expression.name.as_str())),
        "lookup_map" => missing.contains(&(default_entity, expression.name.as_str())),
        "set_membership" if expression.value.is_array() => {
            missing.contains(&(default_entity, expression.entity.as_str()))
        }
        "window" => expression.value["order_fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|field| missing.contains(&(owner, field))),
        _ => false,
    };
    is_missing
        || expression
            .children
            .iter()
            .any(|child| reads_missing(child, default_entity, missing))
}

fn blank_formula(name: &str) -> (Expression, BTreeMap<String, String>) {
    let blank = Expression {
        kind: "literal".to_string(),
        value: Value::Null,
        data_type: "unknown".to_string(),
        name: String::new(),
        entity: String::new(),
        op: String::new(),
        distinct: false,
        children: Vec::new(),
    };
    let note = make_approx(
        "formula_blank",
        name,
        "exported with a blank in its formula",
    );
    (blank, note)
}

fn is_invalid_measure(formula: &Expression) -> bool {
    formula.kind == "opaque"
        && formula
            .value
            .as_str()
            .is_some_and(|dax| dax.trim_start().starts_with(INVALID_MEASURE))
}

fn invalid_measures(model: &SemanticModel) -> HashSet<String> {
    let invalid = model
        .metrics
        .iter()
        .filter(|metric| is_invalid_measure(&metric.expression));
    invalid.map(|metric| metric.name.clone()).collect()
}

fn loses_its_value(
    visual: &VisualPresentation,
    invalid: &HashSet<String>,
    model: &SemanticModel,
) -> bool {
    let mut values = visual
        .bindings
        .iter()
        .filter(|binding| {
            !matches!(
                role_family(&binding.role),
                "target_metric" | "comparison_metric" | "min" | "max" | "tooltip"
            )
        })
        .filter(|binding| {
            binding.aggregation.is_some()
                || model
                    .metrics
                    .iter()
                    .any(|metric| metric.name == binding.field_name)
        })
        .peekable();
    !matches!(
        visual.intent.as_str(),
        "table" | "matrix" | "pivot_matrix" | "slicer" | "slicer_filter"
    ) && values.peek().is_some()
        && values.all(|binding| invalid.contains(&binding.field_name))
}

fn without_lost_values(
    view: &mut Cow<'_, PresentationIR>,
    invalid: &HashSet<String>,
    model: &SemanticModel,
) {
    let mut lost = Vec::new();
    for (place, page) in view.pages.iter().enumerate() {
        for (index, visual) in page.visuals.iter().enumerate() {
            if !is_unreadable(visual) && loses_its_value(visual, invalid, model) {
                lost.push((place, index));
            }
        }
    }
    for (place, index) in lost {
        let properties = &mut view.to_mut().pages[place].visuals[index].properties;
        properties["query_unavailable_reason"] = json!(MISSING_MEASURE);
    }
}

fn without_unwritten_formulas(
    model: &SemanticModel,
) -> (Cow<'_, SemanticModel>, Vec<BTreeMap<String, String>>) {
    let is_refused = |formula: &Expression, entity: &str| {
        is_invalid_measure(formula)
            || expression_to_dax(formula, entity).is_err_and(|error| error.is_value_error)
    };
    let mut exported = Cow::Borrowed(model);
    let mut notes = Vec::new();
    for (place, entity) in model.entities.iter().enumerate() {
        for (index, field) in entity.fields.iter().enumerate() {
            let formula = field.expression.as_ref();
            if formula.is_some_and(|formula| is_refused(formula, &entity.name)) {
                let (blank, note) = blank_formula(&field.name);
                exported.to_mut().entities[place].fields[index].expression = Some(blank);
                notes.push(note);
            }
        }
    }
    for (index, metric) in model.metrics.iter().enumerate() {
        if is_refused(&metric.expression, &metric.entity) {
            let (blank, note) = blank_formula(&metric.name);
            exported.to_mut().metrics[index].expression = blank;
            notes.push(note);
        }
    }
    (exported, notes)
}

fn with_measure_tables<'a>(
    model: &'a SemanticModel,
    datasets: &mut HashMap<String, Dataset>,
) -> Cow<'a, SemanticModel> {
    let mut exported = Cow::Borrowed(model);
    for (place, entity) in model.entities.iter().enumerate() {
        if !entity.fields.is_empty() || datasets.contains_key(&entity.name) {
            continue;
        }
        let mut fields = measure_home_placeholder(&entity.name).fields;
        for field in &mut fields {
            field.hidden = true;
        }
        datasets.insert(
            entity.name.clone(),
            Dataset::new(
                entity.name.clone(),
                fields.iter().map(|field| field.name.clone()).collect(),
                Rows::Held(Vec::new()),
            ),
        );
        exported.to_mut().entities[place].fields = fields;
    }
    exported
}

fn without_missing_columns<'a>(
    model: &'a SemanticModel,
    datasets: &HashMap<String, Dataset>,
) -> (Cow<'a, SemanticModel>, Vec<BTreeMap<String, String>>) {
    let mut missing: HashSet<(&str, &str)> = HashSet::new();
    let mut notes = Vec::new();
    for entity in &model.entities {
        let Some(dataset) = datasets.get(&entity.name) else {
            continue;
        };
        let present: HashSet<&str> = dataset.columns.iter().map(String::as_str).collect();
        for field in &entity.fields {
            if field.expression.is_none() && !present.contains(field.name.as_str()) {
                missing.insert((entity.name.as_str(), field.name.as_str()));
                notes.push(make_approx(
                    "tmdl_table",
                    &entity.name,
                    format!(
                        "physical field {}.{} omitted: not present in materialized dataset",
                        entity.name, field.name
                    ),
                ));
            }
        }
    }
    if missing.is_empty() {
        return (Cow::Borrowed(model), notes);
    }
    let mut exported = model.clone();
    for entity in &mut exported.entities {
        entity
            .fields
            .retain(|field| !missing.contains(&(entity.name.as_str(), field.name.as_str())));
        for field in &mut entity.fields {
            let formula = field.expression.as_ref();
            if formula.is_some_and(|formula| reads_missing(formula, &entity.name, &missing)) {
                let (blank, note) = blank_formula(&field.name);
                field.expression = Some(blank);
                notes.push(note);
            }
        }
    }
    let home = model
        .entities
        .first()
        .map_or("", |entity| entity.name.as_str());
    for metric in &mut exported.metrics {
        let entity = match metric.entity.as_str() {
            "" => home,
            entity => entity,
        };
        if reads_missing(&metric.expression, entity, &missing) {
            let (blank, note) = blank_formula(&metric.name);
            metric.expression = blank;
            notes.push(note);
        }
    }
    exported.relationships.retain(|relationship| {
        let is_missing = |entity: &str, fields: &[String]| {
            fields
                .iter()
                .any(|field| missing.contains(&(entity, field.as_str())))
        };
        let is_kept = !is_missing(&relationship.from_entity, &relationship.from_fields)
            && !is_missing(&relationship.to_entity, &relationship.to_fields);
        if !is_kept {
            notes.push(make_approx(
                "relationship",
                &format!("{} - {}", relationship.from_entity, relationship.to_entity),
                format!(
                    "relación {} usa una columna sin datos: no emitida",
                    py_repr_str(&relationship.name)
                ),
            ));
        }
        is_kept
    });
    exported.filters.retain(|filter| {
        let is_kept = !reads_missing(&filter.target, "", &missing);
        if !is_kept {
            filter_approximation(
                &mut notes,
                &filter.name,
                "target field has no data; filter not emitted to PBIR",
            );
        }
        is_kept
    });
    (Cow::Owned(exported), notes)
}

fn without_broken_references(
    model: Cow<'_, SemanticModel>,
) -> (Cow<'_, SemanticModel>, Vec<BTreeMap<String, String>>) {
    let known = KnownNames::of(&model);
    let is_broken = |formula: &Expression, table: &str| {
        formula.kind == "opaque"
            && formula
                .value
                .as_str()
                .is_some_and(|dax| !known.resolve(dax, table))
    };
    let mut fields = Vec::new();
    for (place, entity) in model.entities.iter().enumerate() {
        for (index, field) in entity.fields.iter().enumerate() {
            let formula = field.expression.as_ref();
            if formula.is_some_and(|formula| is_broken(formula, &entity.name)) {
                fields.push((place, index));
            }
        }
    }
    let metrics = model.metrics.iter().enumerate();
    let metrics: Vec<usize> = metrics
        .filter(|(_, metric)| is_broken(&metric.expression, ""))
        .map(|(place, _)| place)
        .collect();
    let mut exported = model;
    let mut notes = Vec::new();
    for (place, index) in fields {
        let field = &mut exported.to_mut().entities[place].fields[index];
        let (blank, note) = blank_formula(&field.name);
        field.expression = Some(blank);
        notes.push(note);
    }
    for place in metrics {
        let metric = &mut exported.to_mut().metrics[place];
        let (blank, note) = blank_formula(&metric.name);
        metric.expression = blank;
        notes.push(note);
    }
    (exported, notes)
}

pub(crate) type SurrogateMap = HashMap<(String, String), String>;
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
        let mut fields = entity.fields.clone();
        let mut calculated: HashMap<&str, &Expression> = HashMap::new();
        for f in &entity.fields {
            if let Some(ref expr) = f.expression {
                calculated.insert(f.name.as_str(), expr);
            }
        }
        let mut changed = false;
        for model_field in &entity.fields {
            if model_field.data_type != "string"
                || !(bound_fields.contains(model_field.name.as_str())
                    || bound_fields
                        .contains(format!("{}.{}", entity.name, model_field.name).as_str()))
            {
                continue;
            }
            let column_index: HashMap<&str, usize> = dataset
                .columns
                .iter()
                .enumerate()
                .map(|(index, column)| (column.as_str(), index))
                .collect();
            let found = match &model_field.expression {
                Some(expression) => case_surrogates(&|each| {
                    let mut is_read = true;
                    dataset
                        .each_row(None, |cells| {
                            let value = case_expression_value(
                                expression,
                                RowView {
                                    column_index: &column_index,
                                    cells,
                                },
                                &parameter_defaults,
                                &calculated,
                                &entity.name,
                                &mut HashSet::new(),
                                0,
                            );
                            match value {
                                CaseVal::Val(value) => each(&value),
                                CaseVal::Unsupported => is_read = false,
                            }
                            is_read
                        })
                        .ok()?;
                    is_read.then_some(())
                }),
                None => column_index
                    .get(model_field.name.as_str())
                    .and_then(|&index| {
                        case_surrogates(&|each| {
                            dataset
                                .each_row(Some(&[index]), |row| {
                                    each(row.get(index).unwrap_or(&Value::Null));
                                    true
                                })
                                .ok()
                        })
                    }),
            };
            let Some(derived) = found else {
                continue;
            };
            let helper = case_surrogate_name(&entity.name, &model_field.name);
            if dataset.columns.contains(&helper) {
                continue;
            }
            dataset.add_derived(helper.clone(), derived);
            fields.push(Field {
                name: helper.clone(),
                data_type: "string".to_string(),
                is_key: false,
                nullable: true,
                hidden: true,
                description: format!("case_sensitive_surrogate_for:{}", model_field.name),
                source_column: helper.clone(),
                expression: None,
                sort_by_column: String::new(),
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

pub(crate) fn measure_home(model: &SemanticModel) -> (String, bool) {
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

pub(crate) fn metric_home(metric: &Metric, model: &SemanticModel, safe_home: &str) -> String {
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
            sort_by_column: String::new(),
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
    mut tables: Option<&mut dyn TableFiles>,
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
    for relationship in &model.relationships {
        if relationship.from_fields.len() != 1 || relationship.to_fields.len() != 1 {
            approximations.push(make_approx(
                "relationship",
                &format!("{} - {}", relationship.from_entity, relationship.to_entity),
                "Power BI relationships join one column on each side",
            ));
        }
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
        let rows = Rows::Held(values.into_iter().map(|value| vec![value]).collect());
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
                sort_by_column: String::new(),
            }],
            grain: None,
            description: String::new(),
            hidden: false,
        };
        let ds = Dataset::new(table_name.clone(), vec!["Value".to_string()], rows);
        param_tables.insert(table_name, (ent, ds, param));
    }

    let mut entities: Vec<Entity> = model.entities.clone();
    if synthesized {
        entities.push(measure_home_placeholder(&m_home));
    }
    for param in &model.parameters {
        let table_name = format!("_Parameter_{}", param.name);
        if let Some((ent, _, _)) = param_tables.get(&table_name) {
            entities.push(ent.clone());
        }
    }

    let anchor_dataset = Dataset::new(
        m_home.clone(),
        vec!["__bridge_anchor".to_string()],
        Rows::Held(vec![vec![Value::Number(1.into())]]),
    );

    let table_names: Vec<&str> = entities.iter().map(|table| table.name.as_str()).collect();
    let stems = table_stems(&table_names);
    for entity in &entities {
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
        let stem = &stems[entity.name.as_str()];
        let mut file = PBIPFile::new(
            format!("{model_folder}/definition/tables/{stem}.tmdl"),
            "",
            "tmdl",
        )?;
        let mut content = Vec::new();
        let out: &mut dyn Write = match &mut tables {
            Some(tables) => tables
                .create(&file.relative_path)
                .map_err(|error| write_error(&error))?,
            None => &mut content,
        };
        let table = write_table_tmdl(
            entity,
            dataset_ref,
            &owns,
            &owns_parameters,
            param_entry.map(|(_, _, p)| *p),
            out,
        )?;
        if tables.is_none() {
            file.content = String::from_utf8(content)
                .map_err(|error| ExportError::invalid(error.to_string()))?;
            files.push(file);
        }
        for note in table.notes {
            approximations.push(make_approx("tmdl_table", &entity.name, note));
        }
        for (name, fidelity) in &table.inexact {
            let (category, detail) = if *fidelity == Fidelity::Blank {
                ("formula_blank", "exported with a blank in its formula")
            } else {
                (
                    "formula_approximate",
                    "exported with an approximate formula",
                )
            };
            approximations.push(make_approx(category, name, detail));
        }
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
                layout_mode: String::new(),
                padding: Vec::new(),
            },
            bindings: vec![DataBinding {
                binding_id: format!("card_{}_value", metric.name),
                field_name: metric.name.clone(),
                role: "value".to_string(),
                aggregation: None,
                format_string: None,
                display_name: None,
                sort_order: None,
                position: 0,
            }],
            style: Value::Null,
            is_visible: true,
            accessibility: Value::Null,
            properties: Value::Null,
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
                position: 0,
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
                layout_mode: String::new(),
                padding: Vec::new(),
            },
            bindings,
            style: Value::Null,
            is_visible: true,
            accessibility: Value::Null,
            properties: Value::Null,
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
            theme: Value::Null,
            properties: Value::Null,
        }],
        theme: Value::Null,
        metadata: Value::Null,
    }
}

fn page_interaction<'a>(
    interaction: Option<&'a InteractionIR>,
    page_id_val: &str,
) -> Option<&'a PageInteractionSpec> {
    interaction?.pages.iter().find(|p| p.page_id == page_id_val)
}

pub(crate) fn qualified_field<'a>(
    model: &'a SemanticModel,
    name: &str,
) -> Option<(&'a Entity, &'a Field)> {
    model.entities.iter().find_map(|entity| {
        let field_name = name.strip_prefix(entity.name.as_str())?.strip_prefix('.')?;
        let field = entity
            .fields
            .iter()
            .find(|field| field.name == field_name)?;
        Some((entity, field))
    })
}

fn aggregates_with(expression: &Expression, function: &str) -> bool {
    expression.kind == "agg" && expression.name == function
}

fn aggregated_column(
    model: &SemanticModel,
    metric: &Metric,
    function: &str,
) -> Option<(&'static str, String, String)> {
    aggregate_function(function)?;
    let [field] = metric.expression.children.as_slice() else {
        return None;
    };
    if metric.expression.kind != "agg" || field.kind != "field_ref" {
        return None;
    }
    let mut field = field.clone();
    if field.entity.is_empty() {
        field.entity.clone_from(&metric.entity);
    }
    let (_, table, name) = semantic_filter_target(model, &field)?;
    Some(("aggregation", table, name))
}

fn is_numeric(data_type: &str, function: &str) -> bool {
    function.starts_with("count") || matches!(data_type, "integer" | "decimal")
}

fn lost_aggregation(function: &str, field: &str) -> String {
    format!(
        "{} aggregation of {} has no PBIR equivalent; exported without it",
        py_repr_str(function),
        py_repr_str(field)
    )
}

pub(crate) fn resolve_bindings(
    bindings: &[DataBinding],
    model: &SemanticModel,
    case_surrogates: &HashMap<(String, String), String>,
) -> (Vec<ResolvedBinding>, Vec<(&'static str, String)>) {
    let metrics: HashMap<&str, &Metric> =
        model.metrics.iter().map(|m| (m.name.as_str(), m)).collect();
    let parameters: HashSet<&str> = model.parameters.iter().map(|p| p.name.as_str()).collect();
    let mut resolved = Vec::new();
    let mut notes = Vec::new();
    let (m_home, _) = measure_home(model);

    for binding in bindings {
        let mut field_name = binding.field_name.clone();
        let role = binding.role.clone();
        let aggregation = binding
            .aggregation
            .as_deref()
            .filter(|name| !name.is_empty());
        if let Some(metric) = metrics.get(field_name.as_str()) {
            let (kind, table, name) = match aggregation {
                Some(function) if !aggregates_with(&metric.expression, function) => {
                    aggregated_column(model, metric, function).unwrap_or_else(|| {
                        notes.push(("aggregation", lost_aggregation(function, &field_name)));
                        (
                            "measure",
                            metric_home(metric, model, &m_home),
                            field_name.clone(),
                        )
                    })
                }
                _ => (
                    "measure",
                    metric_home(metric, model, &m_home),
                    field_name.clone(),
                ),
            };
            let function = match (kind, metric.expression.kind.as_str()) {
                ("measure", "agg") => metric.expression.name.as_str(),
                ("measure", _) => "",
                _ => aggregation.unwrap_or_default(),
            };
            resolved.push(ResolvedBinding {
                role,
                kind: kind.to_string(),
                table,
                name,
                display_name: binding
                    .display_name
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(field_name),
                aggregation: binding.aggregation.clone(),
                sort_order: binding.sort_order.clone(),
                position: binding.position,
                format_string: binding.format_string.clone(),
                is_numeric: is_numeric(&metric.data_type, function),
                is_flag: false,
            });
            continue;
        }
        if parameters.contains(field_name.as_str()) {
            if role == "color" {
                notes.push((
                    "color",
                    format!(
                        "parámetro {} omitido como categoría de color PBIR",
                        py_repr_str(&field_name)
                    ),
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
                sort_order: binding.sort_order.clone(),
                position: binding.position,
                format_string: binding.format_string.clone(),
                is_numeric: false,
                is_flag: false,
            });
            continue;
        }
        let owners: Vec<(&str, &Field)> = match qualified_field(model, &field_name) {
            Some((entity, field)) => vec![(entity.name.as_str(), field)],
            None => model
                .entities
                .iter()
                .filter_map(|e| {
                    e.fields
                        .iter()
                        .find(|f| f.name == field_name)
                        .map(|f| (e.name.as_str(), f))
                })
                .collect(),
        };
        if !owners.is_empty() {
            let (table, source_field) = owners[0];
            field_name.clone_from(&source_field.name);
            let shown_name = field_name.clone();
            if let Some(surrogate) = case_surrogates.get(&(table.to_string(), field_name.clone())) {
                notes.push((
                    "binding",
                    format!(
                        "campo {} usa surrogate case-sensitive oculto {} en PBIR",
                        py_repr_str(&field_name),
                        py_repr_str(surrogate)
                    ),
                ));
                field_name = surrogate.clone();
            }
            if owners.len() > 1 {
                notes.push((
                    "binding",
                    format!(
                        "campo {} presente en {} tablas; resuelto a {}",
                        py_repr_str(&field_name),
                        owners.len(),
                        py_repr_str(table)
                    ),
                ));
            }
            let is_aggregated = aggregation.is_some_and(|name| aggregate_function(name).is_some());
            if let Some(function) = aggregation.filter(|_| !is_aggregated) {
                notes.push(("aggregation", lost_aggregation(function, &shown_name)));
            }
            let keeps_format = aggregation.is_none() || is_aggregated;
            resolved.push(ResolvedBinding {
                role,
                kind: if is_aggregated {
                    "aggregation"
                } else {
                    "column"
                }
                .to_string(),
                table: table.to_string(),
                name: field_name,
                display_name: binding
                    .display_name
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(shown_name),
                aggregation: binding.aggregation.clone(),
                sort_order: binding.sort_order.clone(),
                position: binding.position,
                format_string: binding.format_string.clone().filter(|_| keeps_format),
                is_numeric: is_numeric(&source_field.data_type, aggregation.unwrap_or_default()),
                is_flag: aggregation.is_none() && source_field.data_type == "boolean",
            });
        } else {
            notes.push((
                "missing_field",
                format!(
                    "binding {} no resuelto contra el modelo",
                    py_repr_str(&field_name)
                ),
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
                sort_order: binding.sort_order.clone(),
                position: binding.position,
                format_string: binding.format_string.clone(),
                is_numeric: false,
                is_flag: false,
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

pub(crate) fn interaction_filter_target(
    model: &SemanticModel,
    target_field: &str,
) -> Option<(String, String, String)> {
    if let Some((entity, field)) = qualified_field(model, target_field) {
        return Some((
            "column".to_string(),
            entity.name.clone(),
            field.name.clone(),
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

fn holds_moments(model: &SemanticModel, kind: &str, table: &str, column: &str) -> bool {
    let data_type = model
        .entities
        .iter()
        .find(|entity| entity.name == table)
        .and_then(|entity| entity.fields.iter().find(|field| field.name == column))
        .map(|field| field.data_type.as_str())
        .or_else(|| {
            let name = table.strip_prefix("_Parameter_")?;
            let parameter = model.parameters.iter().find(|p| p.name == name)?;
            Some(parameter.data_type.as_str())
        });
    matches!(kind, "column" | "min" | "max")
        && matches!(data_type, Some("date" | "datetime" | "time"))
}

fn native_filter(
    model: &SemanticModel,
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
    let Some((kind, entity, property)) = target else {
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
        &FilterTarget {
            kind: &kind,
            entity: &entity,
            property: &property,
            is_moment: holds_moments(model, &kind, &entity, &property),
        },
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

pub(crate) fn value_filter_target(
    model: &SemanticModel,
    target_field: &str,
) -> Option<(String, String, String)> {
    if let Some(name) = target_field.strip_prefix("measure:") {
        let metric = model.metrics.iter().find(|metric| {
            name.strip_prefix(metric.entity.as_str())
                .and_then(|rest| rest.strip_prefix('.'))
                == Some(metric.name.as_str())
        })?;
        let (home, _) = measure_home(model);
        return Some((
            "measure".to_string(),
            metric_home(metric, model, &home),
            metric.name.clone(),
        ));
    }
    let (function, field) = dataviz_render_plan::aggregate_filter(target_field)?;
    let (_, entity, column) =
        interaction_filter_target(model, field).filter(|(kind, _, _)| kind == "column")?;
    Some((function.to_string(), entity, column))
}

fn ranking_condition(
    stable_key: &str,
    display_name: &str,
    model: &SemanticModel,
    condition: &FilterCondition,
) -> Option<Value> {
    if condition.operator != "top_n" {
        return None;
    }
    let (count, _) = dataviz_render_plan::ranking_args(&condition.scope, &condition.values)?;
    let (kind, owner, ranked) = value_filter_target(model, condition.values[1].as_str()?)?;
    let (_, entity, column) = interaction_filter_target(model, &condition.target_field)
        .filter(|(kind, _, _)| kind == "column")?;
    Some(ranking_filter(
        stable_key,
        display_name,
        [&entity, &column],
        count,
        [&kind, &owner, &ranked],
    ))
}

const TABLE_CALCULATION_FILTER: &str =
    "a filter on a table calculation would change the rows that the calculation reads; not emitted";

pub(crate) fn condition_filter(
    stable_key: &str,
    model: &SemanticModel,
    condition: &FilterCondition,
    approximations: &mut Vec<BTreeMap<String, String>>,
) -> Option<Value> {
    let display_name = if condition.name.is_empty() {
        condition.filter_id.as_str()
    } else {
        condition.name.as_str()
    };
    if let Some(ranking) = ranking_condition(stable_key, display_name, model, condition) {
        return Some(ranking);
    }
    let target = Some(condition)
        .filter(|condition| condition.scope == "visual")
        .and_then(|condition| value_filter_target(model, &condition.target_field))
        .or_else(|| interaction_filter_target(model, &condition.target_field));
    let is_calculated_in_table = |(kind, _, name): &(String, String, String)| {
        let mut metrics = model.metrics.iter();
        kind == "measure" && metrics.any(|metric| metric.name == *name && metric.written.is_some())
    };
    if target.as_ref().is_some_and(is_calculated_in_table) {
        let filtered = condition.target_visual_ids.first();
        let source = filtered.map_or(display_name, String::as_str);
        filter_approximation(approximations, source, TABLE_CALCULATION_FILTER);
        return None;
    }
    native_filter(
        model,
        stable_key,
        display_name,
        target,
        &condition.operator,
        &condition.values,
        approximations,
    )
}

pub(crate) fn is_selection_of(condition: &FilterCondition, visual_id: &str) -> bool {
    condition.is_interactive_slicer
        && condition
            .filter_id
            .strip_prefix(visual_id)
            .is_some_and(|rest| {
                rest.is_empty()
                    || rest.strip_prefix("::").is_some_and(|part| {
                        !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                    })
            })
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

pub(crate) fn visual_scope_matches(token: &str, visual_id_value: &str) -> bool {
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

#[derive(Clone, Hash, PartialEq, Eq)]
enum Calculation {
    Metric(String),
    Field(String, String),
}

struct FixedScan<'a> {
    model: &'a SemanticModel,
    found: HashMap<Calculation, bool>,
    cyclic: HashSet<Calculation>,
    reading: HashSet<Calculation>,
}

impl<'a> FixedScan<'a> {
    fn new(model: &'a SemanticModel) -> Self {
        Self {
            model,
            found: HashMap::new(),
            cyclic: HashSet::new(),
            reading: HashSet::new(),
        }
    }

    fn metric(&self, name: &str) -> Option<&'a Expression> {
        self.model
            .metrics
            .iter()
            .find(|metric| metric.name == name)
            .map(|metric| &metric.expression)
    }

    fn uses(&mut self, calculation: Calculation) -> Option<bool> {
        if !self.reading.insert(calculation.clone()) {
            self.cyclic.insert(calculation);
            return None;
        }
        if self.cyclic.contains(&calculation) {
            self.reading.remove(&calculation);
            return None;
        }
        let cached = self.found.get(&calculation).copied();
        let found = match cached {
            Some(found) => Some(found),
            None => {
                let expression = match &calculation {
                    Calculation::Metric(name) => self.metric(name),
                    Calculation::Field(owner, name) => {
                        calculated_field_expression(self.model, owner, name).map(|(_, found)| found)
                    }
                };
                let found = match expression {
                    Some(expression) => self.walk(expression),
                    None => Some(false),
                };
                match found {
                    Some(found) => {
                        self.found.insert(calculation.clone(), found);
                    }
                    None => {
                        self.cyclic.insert(calculation.clone());
                    }
                }
                found
            }
        };
        self.reading.remove(&calculation);
        found
    }

    fn walk(&mut self, expr: &Expression) -> Option<bool> {
        let model = self.model;
        if expr.kind == "lod" && expr.name == "fixed" {
            return Some(true);
        }
        let mut cyclic = false;
        if expr.kind == "measure_ref" && self.metric(&expr.name).is_some() {
            match self.uses(Calculation::Metric(expr.name.clone())) {
                Some(true) => return Some(true),
                None => cyclic = true,
                Some(false) => {}
            }
        }
        if expr.kind == "field_ref"
            && let Some((owner, _)) = calculated_field_expression(model, &expr.entity, &expr.name)
        {
            match self.uses(Calculation::Field(owner, expr.name.clone())) {
                Some(true) => return Some(true),
                None => cyclic = true,
                Some(false) => {}
            }
        }
        for child in &expr.children {
            match self.walk(child) {
                Some(true) => return Some(true),
                None => cyclic = true,
                Some(false) => {}
            }
        }
        if cyclic { None } else { Some(false) }
    }

    fn visual(&mut self, visual: &VisualPresentation) -> bool {
        let model = self.model;
        let mut cyclic = false;
        for binding in &visual.bindings {
            let uses = if self.metric(&binding.field_name).is_some() {
                self.uses(Calculation::Metric(binding.field_name.clone()))
            } else {
                let target = qualified_field(model, &binding.field_name)
                    .map(|(entity, field)| (entity.name.clone(), field.name.as_str()))
                    .or_else(|| {
                        calculated_field_expression(model, "", &binding.field_name)
                            .map(|(owner, _)| (owner, binding.field_name.as_str()))
                    });
                match target {
                    Some((owner, field)) => self.uses(Calculation::Field(owner, field.to_owned())),
                    None => Some(false),
                }
            };
            match uses {
                Some(true) => return true,
                None => cyclic = true,
                Some(false) => {}
            }
        }
        cyclic
    }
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
                model,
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
            if let Some(native) = condition_filter(
                &format!("interaction:{}:report", condition.filter_id),
                model,
                condition,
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
            model,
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
        if let Some(native) = condition_filter(
            &format!("interaction:{}:page:{}", condition.filter_id, page.page_id),
            model,
            condition,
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
            model,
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
            let is_chosen = !condition.values.is_empty()
                || matches!(condition.operator.as_str(), "is_null" | "is_not_null");
            if !is_chosen || !is_selection_of(condition, &visual.visual_id) {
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
        if let Some(mut native) = condition_filter(
            &format!(
                "interaction:{}:visual:{}",
                condition.filter_id, visual.visual_id
            ),
            model,
            condition,
            approximations,
        ) {
            if condition.is_interactive_slicer {
                let same_field = items
                    .iter_mut()
                    .find(|item| item["selection"] == true && item["field"] == native["field"])
                    .and_then(|item| item["filter"]["Where"].as_array_mut());
                if let Some(clauses) = same_field {
                    clauses.push(native["filter"]["Where"][0].clone());
                    continue;
                }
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
                &rule.source_visual_id,
                "source visual missing or interaction behavior unsupported; not emitted",
            ));
            continue;
        }
        let ptype = pbir_type.unwrap_or_default().to_string();
        if rule.target_visual_ids.is_empty() {
            approximations.push(make_approx(
                "interaction_cross_filter",
                &rule.source_visual_id,
                "no target visuals declared; default PBIR interaction remains in effect",
            ));
            continue;
        }
        let source = visual_id(&page.name, &rule.source_visual_id);
        for target_visual_id in &rule.target_visual_ids {
            if !known.contains(target_visual_id.as_str()) {
                approximations.push(make_approx(
                    "interaction_cross_filter",
                    &rule.source_visual_id,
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
        let Some(slicer) = known
            .iter()
            .copied()
            .find(|visual_id| is_selection_of(condition, visual_id))
        else {
            approximations.push(make_approx(
                "interaction_slicer",
                &condition.filter_id,
                "interactive slicer source visual missing; target edges not emitted",
            ));
            continue;
        };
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
        let source = visual_id(&page.name, slicer);
        for target_visual_id in &known {
            if *target_visual_id == slicer {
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

    let images: BTreeSet<String> = presentation
        .pages
        .iter()
        .flat_map(|page| &page.visuals)
        .filter_map(image_resource)
        .chain(
            presentation
                .pages
                .iter()
                .filter_map(|page| picture_resource(&page.properties["image"])),
        )
        .collect();
    let rep_filters = report_filters(model, presentation, interaction, approximations);
    let custom_theme = render_custom_theme_json(&presentation.theme);
    files.push(json_file(
        format!("{definition}/version.json"),
        &render_version_json(),
    )?);
    let report_doc = render_report_json_with_theme(&rep_filters, &images, custom_theme.is_some());
    files.push(json_file(format!("{definition}/report.json"), &report_doc)?);
    if let Some(theme_doc) = custom_theme {
        files.push(json_file(
            format!("{report_folder}/StaticResources/RegisteredResources/{CUSTOM_THEME_NAME}"),
            &theme_doc,
        )?);
    }

    let fields = Fields {
        model,
        measure_home: measure_home(model).0,
        case_surrogates,
    };
    let mut fixed = FixedScan::new(model);
    let mut saved = Vec::new();
    let mut bookmarks = Vec::new();
    for (idx, page) in presentation.pages.iter().enumerate() {
        let page_index = idx + 1;
        let pid = page_id(&page.name);
        let page_dir = format!("{definition}/pages/{pid}");
        let page_inter = page_interaction(interaction, &page.page_id);
        let p_filters = page_filters(model, page, page_index, page_inter, approximations);
        let vis_inter = visual_interactions(page, page_inter, approximations);
        record_unemitted_interactions(page, page_inter, approximations);
        let mut page_doc = render_page_json(page, &pid, &p_filters, &vis_inter)?;
        add_page_picture(&mut page_doc, page);
        files.push(json_file(format!("{page_dir}/page.json"), &page_doc)?);

        let mut actions = Actions::new(page_inter, page, &presentation.pages, model);
        let mut saved_page = SavedPage::new(&page_doc);
        for (visual, tab_order) in page.visuals.iter().zip(tab_orders(&page.visuals)) {
            let (resolved, bind_notes) = resolve_bindings(&visual.bindings, model, case_surrogates);
            for (category, note) in bind_notes {
                approximations.push(make_approx(category, &visual.visual_id, note));
            }
            let mut v_filters = visual_filters(model, visual, page_inter, approximations);
            if matches!(visual.intent.as_str(), "slicer" | "slicer_filter")
                && let [binding] = visual.bindings.as_slice()
                && let Some(parameter) = model
                    .parameters
                    .iter()
                    .find(|p| !p.is_set && p.name == binding.field_name)
                && let [target] = resolved.as_slice()
                && target.kind == "column"
            {
                if let Some(selection) = v_filters.iter_mut().find(|f| f["selection"] == true) {
                    selection["parameter"] = json!(true);
                } else if !parameter.default_value.is_null()
                    && !parameter.default_value.is_array()
                    && let Some(mut selection) = native_filter(
                        model,
                        &visual.visual_id,
                        &parameter.name,
                        Some((
                            target.kind.clone(),
                            target.table.clone(),
                            target.name.clone(),
                        )),
                        "eq",
                        std::slice::from_ref(&parameter.default_value),
                        approximations,
                    )
                {
                    selection["selection"] = json!(true);
                    selection["parameter"] = json!(true);
                    v_filters.push(selection);
                }
            }
            if visual_has_context_filter(model, page, page_index, visual) && fixed.visual(visual) {
                approximations.push(make_approx(
                    "context_filter",
                    &visual.visual_id,
                    "context filter exported as a regular PBIR filter; FIXED totals can differ from Tableau",
                ));
            }
            let (mut visual_doc, vis_notes) =
                render_visual_json(page, visual, &resolved, &v_filters)?;
            visual_doc["position"]["tabOrder"] = tab_order.into();
            let moved = moved_middle(&visual_doc);
            let is_shaded = has_shaded_cells(&visual_doc);
            let unavailable = is_unreadable(visual);
            if !unavailable {
                if presentation.metadata["origin"] != "power_bi" {
                    hide_totals(&mut visual_doc);
                } else {
                    write_totals(&mut visual_doc, visual);
                }
                actions.export(&mut visual_doc, visual);
                for category in write_formatting(&mut visual_doc, visual, &fields) {
                    approximations.push(make_approx(
                        category,
                        &visual.visual_id,
                        "this formatting names a field or a visual type that the exported visual does not have; not emitted",
                    ));
                }
            }
            let visual_type = visual_doc["visual"]["visualType"].as_str().unwrap_or("");
            for note in vis_notes {
                if !matches!(visual_type, "actionButton" | "bookmarkNavigator") {
                    approximations.push(make_approx(
                        if unavailable { "unreadable" } else { "visual" },
                        &visual.visual_id,
                        note,
                    ));
                }
            }
            if loses_labels(visual_type, &resolved) {
                approximations.push(make_approx(
                    "label",
                    &visual.visual_id,
                    "data labels show another field in the source; exported as a tooltip",
                ));
            }
            if !unavailable && loses_sort(&visual_doc, visual) {
                approximations.push(make_approx(
                    "hidden_sort",
                    &visual.visual_id,
                    "sorted by a value that the exported visual does not show; exported without it",
                ));
            }
            if !unavailable {
                for (category, reason) in lost_looks(&visual_doc, visual) {
                    approximations.push(make_approx(category, &visual.visual_id, reason));
                }
            }
            if let Some(reason) = lost_measure_color(&visual_doc, &resolved)
                .or(moved)
                .or_else(|| {
                    visual.properties[LOST_SCALE]
                        .is_string()
                        .then_some(DEFAULT_SCALE)
                })
            {
                approximations.push(make_approx("measure_color", &visual.visual_id, reason));
            }
            if !unavailable && loses_ranked_text(visual, &resolved) {
                approximations.push(make_approx("inline_text", &visual.visual_id, LOST_TEXT));
            }
            if is_shaded {
                approximations.push(make_approx("cell_text", &visual.visual_id, CELL_TEXT));
            }
            if visual_type == "slicer" && !resolved.iter().any(|binding| binding.kind == "column") {
                approximations.push(make_approx(
                    "interaction_slicer",
                    &visual.visual_id,
                    "a Power BI slicer needs a column; this one shows a measure",
                ));
            }
            let vid = visual_id(&page.name, &visual.visual_id);
            saved_page.add(&visual.visual_id, &vid, &visual_doc);
            files.push(json_file(
                format!("{page_dir}/visuals/{vid}/visual.json"),
                &visual_doc,
            )?);
        }
        for category in actions.unexported() {
            approximations.push(make_approx(
                category,
                &page.page_id,
                "this action has no equivalent on the exported visual; not emitted",
            ));
        }
        bookmarks.append(&mut actions.bookmarks);
        saved.push(saved_page);
    }
    for (name, document) in bookmark_documents(&bookmarks, &presentation.pages, &saved, &report_doc)
    {
        files.push(json_file(
            format!("{definition}/bookmarks/{name}"),
            &document,
        )?);
    }

    files.push(json_file(
        format!("{definition}/pages/pages.json"),
        &render_pages_json(&presentation.pages),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn model(metrics: Value) -> SemanticModel {
        serde_json::from_value(json!({
            "schema_version": MODEL_SCHEMA_VERSION,
            "name": "Model",
            "metrics": metrics,
        }))
        .unwrap()
    }

    fn visual(bindings: &[&str]) -> VisualPresentation {
        serde_json::from_value(json!({
            "visual_id": "v",
            "intent": "table",
            "geometry": {},
            "bindings": bindings
                .iter()
                .map(|name| json!({"binding_id": name, "field_name": name, "role": "value"}))
                .collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    #[test]
    fn chained_calculations_are_read_once_when_looking_for_fixed_totals() {
        let mut metrics = vec![
            json!({"name": "C0", "expression": {"kind": "agg", "name": "sum", "children": [
            {"kind": "field_ref", "entity": "Sales", "name": "Amount"}]}}),
        ];
        for level in 1..=34u32 {
            metrics.push(json!({"name": format!("C{level}"), "expression": {"kind": "binary", "op": "add", "children": [
                {"kind": "measure_ref", "name": format!("C{}", level - 1)},
                {"kind": "measure_ref", "name": format!("C{}", level - 1)}]}}));
        }
        metrics.push(json!({"name": "Fixed", "expression": {"kind": "lod", "name": "fixed"}}));
        let model = model(json!(metrics));
        let mut scan = FixedScan::new(&model);
        assert!(!scan.visual(&visual(&["C34", "Missing.Sales"])));
        assert!(!scan.visual(&visual(&["Total"])));
        assert!(scan.visual(&visual(&["Total", "Fixed"])));
    }

    #[test]
    fn fixed_totals_are_found_in_tables_with_dots_in_their_name() {
        let mut model = model(json!([]));
        model.entities = serde_json::from_value(json!([
            {"name": "sales.north", "fields": [
                {"name": "Fixed", "data_type": "decimal", "expression": {"kind": "lod", "name": "fixed"}},
                {"name": "Plain", "data_type": "decimal"}]},
        ]))
        .unwrap();
        let mut scan = FixedScan::new(&model);
        assert!(scan.visual(&visual(&["sales.north.Fixed"])));
        assert!(!scan.visual(&visual(&["sales.north.Plain"])));
    }

    #[test]
    fn circular_calculations_are_reported_as_fixed_totals() {
        let model = model(json!([
            {"name": "A", "expression": {"kind": "measure_ref", "name": "B"}},
            {"name": "B", "expression": {"kind": "binary", "op": "add", "children": [
                {"kind": "measure_ref", "name": "A"},
                {"kind": "field_ref", "entity": "Sales", "name": "Amount"}]}},
            {"name": "Total", "expression": {"kind": "agg", "name": "sum", "children": []}},
        ]));
        let mut scan = FixedScan::new(&model);
        assert!(scan.visual(&visual(&["A"])));
        assert!(scan.visual(&visual(&["A", "Total"])));
        assert!(!scan.visual(&visual(&["Total"])));
    }
}

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

pub use dataviz_expected_sheets::normalizar;
use regex::Regex;
use serde_json::{Value, json};

static TMDL_OBJECT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^\s*(?:column|measure)\s+(?:'((?:[^']|'')+)'|"([^"]+)"|([^\s=]+))"#)
        .expect("valid tmdl regex")
});

pub struct FilterOccurrenceInput {
    pub worksheet: String,
    pub field: String,
    pub class_name: String,
}

pub struct SourceInventoryInput {
    pub sha256: String,
    pub worksheet_count: usize,
    pub worksheet_names: Vec<String>,
    pub dashboard_count: usize,
    pub dashboard_names: Vec<String>,
    pub expected_page_count: usize,
    pub expected_page_names: Vec<String>,
    pub calculation_count: usize,
    pub calculation_names: Vec<String>,
    pub calculation_kinds: BTreeMap<String, usize>,
    pub parameter_count: usize,
    pub parameter_names: Vec<String>,
    pub filter_occurrence_count: usize,
    pub filter_occurrences: Vec<FilterOccurrenceInput>,
}

pub struct TextFileInput {
    pub name: String,
    pub readable: bool,
    pub content: String,
}

pub struct PageInput {
    pub folder: String,
    pub page_json_readable: bool,
    pub page_json_content: String,
    pub visuals_dir_exists: bool,
    pub visuals: Vec<TextFileInput>,
}

pub struct ReportCandidateInput {
    pub key: String,
    pub pages_dir_exists: bool,
    pub pages: Vec<PageInput>,
}

pub struct ManifestInput {
    pub readable: bool,
    pub content: String,
}

pub struct AnalyzeCaseInput {
    pub source_file: String,
    pub migration_run: String,
    pub source: SourceInventoryInput,
    pub pbip_files: Vec<TextFileInput>,
    pub resolved_pbip_dirs: BTreeMap<String, String>,
    pub root_report_folders: Vec<String>,
    pub report_candidates: Vec<ReportCandidateInput>,
    pub tmdl_files: Vec<TextFileInput>,
    pub manifest: ManifestInput,
}

pub struct PageTargetOutput {
    pub name: String,
    pub visual_count: usize,
    pub visual_types: Vec<String>,
}

pub struct CalculationStatusOutput {
    pub name: String,
    pub status: Value,
    pub reason: Value,
}

pub struct TargetInventoryOutput {
    pub page_count: usize,
    pub page_names: Vec<String>,
    pub pages: Vec<PageTargetOutput>,
    pub pages_without_visuals: Vec<String>,
    pub visual_count: usize,
    pub visual_types: BTreeMap<String, usize>,
    pub slicer_count: usize,
    pub filter_contract_entry_count: usize,
    pub semantic_object_names: Vec<String>,
    pub calculation_statuses: Vec<CalculationStatusOutput>,
}

pub struct ComparisonOutput {
    pub matched_expected_pages: Vec<String>,
    pub missing_expected_pages: Vec<String>,
    pub extra_target_pages: Vec<String>,
    pub represented_calculations: Vec<String>,
    pub unsupported_calculations: Vec<String>,
    pub unrepresented_calculations: Vec<String>,
    pub parameter_status_traceable: Vec<String>,
}

pub struct OmissionItem {
    pub category: String,
    pub source_item: String,
    pub reason: String,
    pub evidence: String,
}

pub struct RenderCaseInput {
    pub source_file: String,
    pub worksheet_count: usize,
    pub dashboard_count: usize,
    pub expected_page_count: usize,
    pub calculation_count: usize,
    pub parameter_count: usize,
    pub filter_occurrence_count: usize,
    pub visual_count: usize,
    pub slicer_count: usize,
    pub filter_contract_entry_count: usize,
    pub matched_expected_page_count: usize,
    pub represented_calculation_count: usize,
    pub unsupported_calculation_count: usize,
    pub unrepresented_calculation_count: usize,
    pub parameter_status_traceable_count: usize,
    pub omissions: Vec<OmissionItem>,
}

fn resolve_report_candidate(
    input: &AnalyzeCaseInput,
) -> Result<&ReportCandidateInput, &'static str> {
    let mut by_key: HashMap<&str, &ReportCandidateInput> =
        HashMap::with_capacity(input.report_candidates.len());
    for candidate in &input.report_candidates {
        by_key.insert(candidate.key.as_str(), candidate);
    }

    let mut pbip_sorted: Vec<&TextFileInput> = input.pbip_files.iter().collect();
    pbip_sorted.sort_by(|a, b| a.name.cmp(&b.name));

    for pbip in pbip_sorted {
        if !pbip.readable {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(&pbip.content) else {
            continue;
        };
        let Some(artifacts) = parsed.get("artifacts").and_then(Value::as_array) else {
            continue;
        };
        for artifact in artifacts {
            let Some(report_path) = artifact
                .as_object()
                .and_then(|obj| obj.get("report"))
                .and_then(Value::as_object)
                .and_then(|rep| rep.get("path"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            if report_path.is_empty() {
                continue;
            }
            if let Some(key) = input.resolved_pbip_dirs.get(report_path)
                && let Some(candidate) = by_key.get(key.as_str())
            {
                return Ok(candidate);
            }
        }
    }

    if input.root_report_folders.len() == 1
        && let Some(candidate) = by_key.get(input.root_report_folders[0].as_str())
    {
        return Ok(candidate);
    }

    Err("unresolved_report_folder")
}

fn target_semantic_object_names(tmdl_files: &[TextFileInput]) -> Vec<String> {
    let mut names = BTreeSet::new();
    for file in tmdl_files {
        if !file.readable {
            continue;
        }
        let normalized = file.content.replace("\r\n", "\n").replace('\r', "\n");
        for caps in TMDL_OBJECT_RE.captures_iter(&normalized) {
            let name = if let Some(single) = caps.get(1) {
                single.as_str().replace("''", "'")
            } else if let Some(other) = caps.get(2).or_else(|| caps.get(3)) {
                other.as_str().to_owned()
            } else {
                continue;
            };
            if !name.is_empty() {
                names.insert(name);
            }
        }
    }
    names.into_iter().collect()
}

fn parse_manifest(manifest: &ManifestInput) -> Vec<CalculationStatusOutput> {
    if !manifest.readable {
        return Vec::new();
    }
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&manifest.content) else {
        return Vec::new();
    };
    let mut statuses = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            continue;
        };
        let status = match obj.get("status") {
            None => Value::String("unknown".to_owned()),
            Some(val) => val.clone(),
        };
        let reason = match obj.get("reason") {
            None => Value::String(String::new()),
            Some(val) => val.clone(),
        };
        statuses.push(CalculationStatusOutput {
            name: name.to_owned(),
            status,
            reason,
        });
    }
    statuses
}

fn aggregate_target_inventory(
    input: &AnalyzeCaseInput,
) -> Result<TargetInventoryOutput, &'static str> {
    let candidate = resolve_report_candidate(input)?;
    if !candidate.pages_dir_exists {
        return Err("missing_pages_dir");
    }

    let mut pages_sorted: Vec<&PageInput> = candidate.pages.iter().collect();
    pages_sorted.sort_by(|a, b| a.folder.cmp(&b.folder));

    let mut pages = Vec::new();
    let mut visual_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut filter_entries = 0usize;

    for page_entry in pages_sorted {
        if !page_entry.page_json_readable {
            continue;
        }
        let Ok(page_val) = serde_json::from_str::<Value>(&page_entry.page_json_content) else {
            continue;
        };
        let Some(page_obj) = page_val.as_object() else {
            continue;
        };
        let page_name = match page_obj.get("displayName") {
            None => page_entry.folder.clone(),
            Some(Value::String(s)) => s.clone(),
            Some(_) => return Err("bad_page_display_name"),
        };

        let mut page_visuals = Vec::new();
        if page_entry.visuals_dir_exists {
            let mut visuals_sorted: Vec<&TextFileInput> = page_entry.visuals.iter().collect();
            visuals_sorted.sort_by(|a, b| a.name.cmp(&b.name));

            for visual_entry in visuals_sorted {
                if !visual_entry.readable {
                    continue;
                }
                let Ok(visual_val) = serde_json::from_str::<Value>(&visual_entry.content) else {
                    continue;
                };
                let Some(visual_obj) = visual_val.as_object() else {
                    continue;
                };
                let Some(visual_type) = visual_obj
                    .get("visual")
                    .and_then(Value::as_object)
                    .and_then(|v| v.get("visualType"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                if visual_type.is_empty() {
                    continue;
                }
                page_visuals.push(visual_type.to_owned());
                *visual_types.entry(visual_type.to_owned()).or_insert(0) += 1;
                if let Some(filters) = visual_obj
                    .get("filterConfig")
                    .and_then(Value::as_object)
                    .and_then(|fc| fc.get("filters"))
                    .and_then(Value::as_array)
                {
                    filter_entries += filters.len();
                }
            }
        }

        pages.push(PageTargetOutput {
            name: page_name,
            visual_count: page_visuals.len(),
            visual_types: page_visuals,
        });
    }

    let page_names: Vec<String> = pages.iter().map(|p| p.name.clone()).collect();
    let pages_without_visuals: Vec<String> = pages
        .iter()
        .filter(|p| p.visual_count == 0)
        .map(|p| p.name.clone())
        .collect();
    let visual_count: usize = visual_types.values().sum();
    let slicer_count = visual_types.get("slicer").copied().unwrap_or(0);
    let semantic_object_names = target_semantic_object_names(&input.tmdl_files);
    let calculation_statuses = parse_manifest(&input.manifest);

    Ok(TargetInventoryOutput {
        page_count: pages.len(),
        page_names,
        pages,
        pages_without_visuals,
        visual_count,
        visual_types,
        slicer_count,
        filter_contract_entry_count: filter_entries,
        semantic_object_names,
        calculation_statuses,
    })
}

fn index_calculation_statuses<'a>(
    statuses: &'a [CalculationStatusOutput],
) -> HashMap<&'a str, &'a CalculationStatusOutput> {
    let mut indexed: HashMap<&'a str, &'a CalculationStatusOutput> = HashMap::new();
    for item in statuses {
        indexed.insert(item.name.as_str(), item);
    }
    indexed
}

fn match_pages_preserving_multiplicity(
    expected_names: &[String],
    actual_names: &[String],
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut expected_groups: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for name in expected_names {
        expected_groups
            .entry(normalizar(name))
            .or_default()
            .push(name.as_str());
    }
    let mut actual_groups: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for name in actual_names {
        actual_groups
            .entry(normalizar(name))
            .or_default()
            .push(name.as_str());
    }

    let mut all_keys: BTreeSet<&str> = BTreeSet::new();
    for key in expected_groups.keys() {
        all_keys.insert(key.as_str());
    }
    for key in actual_groups.keys() {
        all_keys.insert(key.as_str());
    }

    let mut matched_expected_pages = Vec::new();
    let mut missing_expected_pages = Vec::new();
    let mut extra_target_pages = Vec::new();

    for key in all_keys {
        let mut exp_list = expected_groups.get(key).cloned().unwrap_or_default();
        let mut act_list = actual_groups.get(key).cloned().unwrap_or_default();
        exp_list.sort();
        act_list.sort();

        let mut ei = 0usize;
        let mut ai = 0usize;
        let mut rem_exp = Vec::new();
        let mut rem_act = Vec::new();
        while ei < exp_list.len() && ai < act_list.len() {
            match exp_list[ei].cmp(act_list[ai]) {
                std::cmp::Ordering::Equal => {
                    matched_expected_pages.push(exp_list[ei].to_owned());
                    ei += 1;
                    ai += 1;
                }
                std::cmp::Ordering::Less => {
                    rem_exp.push(exp_list[ei]);
                    ei += 1;
                }
                std::cmp::Ordering::Greater => {
                    rem_act.push(act_list[ai]);
                    ai += 1;
                }
            }
        }
        rem_exp.extend_from_slice(&exp_list[ei..]);
        rem_act.extend_from_slice(&act_list[ai..]);

        let paired = rem_exp.len().min(rem_act.len());
        for &name in &rem_exp[..paired] {
            matched_expected_pages.push(name.to_owned());
        }
        for &name in &rem_exp[paired..] {
            missing_expected_pages.push(name.to_owned());
        }
        for &name in &rem_act[paired..] {
            extra_target_pages.push(name.to_owned());
        }
    }

    matched_expected_pages.sort();
    missing_expected_pages.sort();
    extra_target_pages.sort();
    (
        matched_expected_pages,
        missing_expected_pages,
        extra_target_pages,
    )
}

fn compare(
    source: &SourceInventoryInput,
    target: &TargetInventoryOutput,
    statuses: &HashMap<&str, &CalculationStatusOutput>,
) -> ComparisonOutput {
    let target_objects: HashSet<&str> = target
        .semantic_object_names
        .iter()
        .map(String::as_str)
        .collect();
    let mut source_calculations: Vec<&str> = source
        .calculation_names
        .iter()
        .map(String::as_str)
        .collect();
    source_calculations.sort_unstable();

    let mut unsupported = Vec::new();
    let mut represented = Vec::new();
    let mut unrepresented = Vec::new();

    for (index, &name) in source_calculations.iter().enumerate() {
        if index > 0 && source_calculations[index - 1] == name {
            unrepresented.push(name.to_owned());
            continue;
        }
        let status_str = statuses.get(name).and_then(|item| item.status.as_str());
        if status_str == Some("unsupported") {
            unsupported.push(name.to_owned());
        } else if target_objects.contains(name) || status_str == Some("supported") {
            represented.push(name.to_owned());
        } else {
            unrepresented.push(name.to_owned());
        }
    }

    let (matched_expected_pages, missing_expected_pages, extra_target_pages) =
        match_pages_preserving_multiplicity(&source.expected_page_names, &target.page_names);

    let mut parameter_status_traceable: Vec<String> = source
        .parameter_names
        .iter()
        .filter(|name| statuses.contains_key(name.as_str()))
        .cloned()
        .collect();
    parameter_status_traceable.sort();

    ComparisonOutput {
        matched_expected_pages,
        missing_expected_pages,
        extra_target_pages,
        represented_calculations: represented,
        unsupported_calculations: unsupported,
        unrepresented_calculations: unrepresented,
        parameter_status_traceable,
    }
}

fn format_reason_value(value: &Value) -> String {
    match value {
        Value::Null => "Marcado unsupported".to_owned(),
        Value::String(s) if s.is_empty() => "Marcado unsupported".to_owned(),
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        other => other.to_string(),
    }
}

fn format_status_value(value: &Value) -> String {
    match value {
        Value::String(s) if s.is_empty() => "vacío".to_owned(),
        Value::String(s) => s.clone(),
        Value::Null => "null".to_owned(),
        Value::Bool(true) => "true".to_owned(),
        Value::Bool(false) => "false".to_owned(),
        other => other.to_string(),
    }
}

fn omissions(
    source: &SourceInventoryInput,
    target: &TargetInventoryOutput,
    comparison: &ComparisonOutput,
    statuses: &HashMap<&str, &CalculationStatusOutput>,
) -> Vec<OmissionItem> {
    let mut result = Vec::new();
    for name in &comparison.unsupported_calculations {
        let reason = statuses
            .get(name.as_str())
            .map(|item| format_reason_value(&item.reason))
            .unwrap_or_else(|| "Marcado unsupported".to_owned());
        result.push(OmissionItem {
            category: "calculation".to_owned(),
            source_item: name.clone(),
            reason,
            evidence: "PythonMeasures/measures.manifest.json".to_owned(),
        });
    }
    let claimed: HashSet<_> = comparison
        .represented_calculations
        .iter()
        .chain(&comparison.unsupported_calculations)
        .collect();
    for name in &comparison.unrepresented_calculations {
        let reason = match statuses.get(name.as_str()) {
            _ if claimed.contains(name) => {
                "Nombre de cálculo ambiguo: la evidencia no distingue los orígenes de datos"
                    .to_owned()
            }
            Some(item) => format!(
                "No tiene objeto TMDL y el manifiesto de cálculos reporta estado no representado ({})",
                format_status_value(&item.status)
            ),
            None => "No tiene objeto TMDL ni estado en el manifiesto de cálculos".to_owned(),
        };
        result.push(OmissionItem {
            category: "calculation".to_owned(),
            source_item: name.clone(),
            reason,
            evidence: "SemanticModel/definition/tables + PythonMeasures/measures.manifest.json"
                .to_owned(),
        });
    }
    for name in &comparison.missing_expected_pages {
        result.push(OmissionItem {
            category: "page".to_owned(),
            source_item: name.clone(),
            reason: "No existe una página PBIR con el mismo nombre normalizado".to_owned(),
            evidence: "Report/definition/pages".to_owned(),
        });
    }

    let expected_normalized: HashSet<String> = source
        .expected_page_names
        .iter()
        .map(|name| normalizar(name))
        .collect();
    for name in &target.pages_without_visuals {
        if expected_normalized.contains(&normalizar(name)) {
            result.push(OmissionItem {
                category: "page_content".to_owned(),
                source_item: name.clone(),
                reason: "La página PBIR existe pero no contiene visuales inventariables".to_owned(),
                evidence: "Report/definition/pages/*/visuals".to_owned(),
            });
        }
    }
    result
}

pub fn analyze_gate0_case(input: &AnalyzeCaseInput) -> Result<Value, &'static str> {
    let target = aggregate_target_inventory(input)?;
    let statuses = index_calculation_statuses(&target.calculation_statuses);
    let comparison = compare(&input.source, &target, &statuses);
    let omission_list = omissions(&input.source, &target, &comparison, &statuses);

    let filter_occurrences: Vec<Value> = input
        .source
        .filter_occurrences
        .iter()
        .map(|occ| {
            json!({
                "worksheet": occ.worksheet,
                "field": occ.field,
                "class": occ.class_name,
            })
        })
        .collect();

    let source_value = json!({
        "sha256": input.source.sha256,
        "worksheetCount": input.source.worksheet_count,
        "worksheetNames": input.source.worksheet_names,
        "dashboardCount": input.source.dashboard_count,
        "dashboardNames": input.source.dashboard_names,
        "expectedPageCount": input.source.expected_page_count,
        "expectedPageNames": input.source.expected_page_names,
        "calculationCount": input.source.calculation_count,
        "calculationNames": input.source.calculation_names,
        "calculationKinds": input.source.calculation_kinds,
        "parameterCount": input.source.parameter_count,
        "parameterNames": input.source.parameter_names,
        "filterOccurrenceCount": input.source.filter_occurrence_count,
        "filterOccurrences": filter_occurrences,
    });

    let pages_value: Vec<Value> = target
        .pages
        .iter()
        .map(|page| {
            json!({
                "name": page.name,
                "visualCount": page.visual_count,
                "visualTypes": page.visual_types,
            })
        })
        .collect();

    let calculation_statuses_value: Vec<Value> = target
        .calculation_statuses
        .iter()
        .map(|item| {
            json!({
                "name": item.name,
                "status": item.status,
                "reason": item.reason,
            })
        })
        .collect();

    let target_value = json!({
        "pageCount": target.page_count,
        "pageNames": target.page_names,
        "pages": pages_value,
        "pagesWithoutVisuals": target.pages_without_visuals,
        "visualCount": target.visual_count,
        "visualTypes": target.visual_types,
        "slicerCount": target.slicer_count,
        "filterContractEntryCount": target.filter_contract_entry_count,
        "semanticObjectNames": target.semantic_object_names,
        "calculationStatuses": calculation_statuses_value,
    });

    let comparison_value = json!({
        "matchedExpectedPages": comparison.matched_expected_pages,
        "missingExpectedPages": comparison.missing_expected_pages,
        "extraTargetPages": comparison.extra_target_pages,
        "representedCalculations": comparison.represented_calculations,
        "unsupportedCalculations": comparison.unsupported_calculations,
        "unrepresentedCalculations": comparison.unrepresented_calculations,
        "parameterStatusTraceable": comparison.parameter_status_traceable,
    });

    let omissions_value: Vec<Value> = omission_list
        .iter()
        .map(|item| {
            json!({
                "category": item.category,
                "sourceItem": item.source_item,
                "reason": item.reason,
                "evidence": item.evidence,
            })
        })
        .collect();

    Ok(json!({
        "sourceFile": input.source_file,
        "migrationRun": input.migration_run,
        "source": source_value,
        "target": target_value,
        "comparison": comparison_value,
        "omissions": omissions_value,
        "assurance": {
            "structuralCoverage": "inventoried",
            "numericFidelity": "not_evaluated_by_this_report",
            "semanticFidelity": "not_evaluated_by_this_report",
            "visualFidelity": "not_evaluated",
            "interactionFidelity": "not_evaluated",
        },
    }))
}

fn markdown_cell(value: &str) -> String {
    value.replace('|', "\\|").replace('\n', " ")
}

pub fn render_gate0_markdown(cases: &[RenderCaseInput]) -> String {
    let mut lines: Vec<String> = vec![
        "# Matriz reproducible de cobertura Gate 0".to_owned(),
        String::new(),
        "Este reporte inventaría contratos Tableau y PBIR de forma estática. No evalúa fidelidad visual, resultados DAX ni interacciones; esas capas requieren sus oracles y Power BI Desktop normal.".to_owned(),
        String::new(),
        "| Fuente | Worksheets | Dashboards | Páginas | Visuales | Cálculos representados | Unsupported | Sin representación | Parámetros con estado | Slicers | Filtros src/contratos PBIR |".to_owned(),
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|".to_owned(),
    ];

    for case in cases {
        let cells = [
            markdown_cell(&case.source_file),
            case.worksheet_count.to_string(),
            case.dashboard_count.to_string(),
            format!(
                "{}/{}",
                case.matched_expected_page_count, case.expected_page_count
            ),
            case.visual_count.to_string(),
            format!(
                "{}/{}",
                case.represented_calculation_count, case.calculation_count
            ),
            case.unsupported_calculation_count.to_string(),
            case.unrepresented_calculation_count.to_string(),
            format!(
                "{}/{}",
                case.parameter_status_traceable_count, case.parameter_count
            ),
            case.slicer_count.to_string(),
            format!(
                "{}/{}",
                case.filter_occurrence_count, case.filter_contract_entry_count
            ),
        ];
        lines.push(format!("| {} |", cells.join(" | ")));
    }

    lines.push(String::new());
    lines.push("## Brechas explícitas".to_owned());
    lines.push(String::new());

    for case in cases {
        lines.push(format!("### `{}`", markdown_cell(&case.source_file)));
        lines.push(String::new());
        if case.omissions.is_empty() {
            lines.push("- Sin omisiones explícitas en los artefactos inventariados.".to_owned());
        }
        for omission in &case.omissions {
            lines.push(format!(
                "- `{}` — `{}`: {} (evidencia: `{}`).",
                markdown_cell(&omission.category),
                markdown_cell(&omission.source_item),
                markdown_cell(&omission.reason),
                markdown_cell(&omission.evidence),
            ));
        }
        lines.push(String::new());
    }

    lines.push("## Reproducción".to_owned());
    lines.push(String::new());
    lines.push(
        "Repita `--case` para cada par fuente/salida y escriba ambos formatos en la misma ejecución:"
            .to_owned(),
    );
    lines.push(String::new());
    lines.push("```powershell".to_owned());
    lines.push("# COV-DOC-01: regenera la evidencia humana y machine-readable.".to_owned());
    lines.push(
        "dataviz-tools gate0-coverage --case \"SOURCE.twbx=MIGRATION_ROOT\" --json-output output/validation/gate0_coverage.json --markdown-output output/validation/gate0_coverage_matrix.md"
            .to_owned(),
    );
    lines.push("```".to_owned());
    lines.push(String::new());
    lines.push("## Lectura correcta".to_owned());
    lines.push(String::new());
    lines.push(
        "- Una página coincidente prueba trazabilidad nominal, no equivalencia del lienzo."
            .to_owned(),
    );
    lines.push(
        "- `filterContractEntryCount` cuenta contratos PBIR presentes; no prueba el estado de selección ni el resultado filtrado."
            .to_owned(),
    );
    lines.push(
        "- Un cálculo `supported` o una medida TMDL sólo prueba representación; su resultado debe validarse mediante un oracle semántico."
            .to_owned(),
    );

    let mut joined = lines.join("\n");
    while joined.ends_with([' ', '\t', '\n', '\r']) {
        joined.pop();
    }
    joined.push('\n');
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_case(
        expected_pages: Vec<&str>,
        target_pages: Vec<&str>,
        calc_names: Vec<&str>,
        tmdl_content: &str,
        manifest_content: &str,
    ) -> AnalyzeCaseInput {
        let pages: Vec<PageInput> = target_pages
            .into_iter()
            .enumerate()
            .map(|(idx, display)| PageInput {
                folder: format!("p{idx}"),
                page_json_readable: true,
                page_json_content: json!({ "displayName": display }).to_string(),
                visuals_dir_exists: true,
                visuals: vec![TextFileInput {
                    name: "v1".to_owned(),
                    readable: true,
                    content: r#"{"visual":{"visualType":"barChart"}}"#.to_owned(),
                }],
            })
            .collect();
        AnalyzeCaseInput {
            source_file: "case.twb".to_owned(),
            migration_run: "run".to_owned(),
            source: SourceInventoryInput {
                sha256: "abc".to_owned(),
                worksheet_count: expected_pages.len(),
                worksheet_names: expected_pages.iter().map(|s| (*s).to_owned()).collect(),
                dashboard_count: 0,
                dashboard_names: Vec::new(),
                expected_page_count: expected_pages.len(),
                expected_page_names: expected_pages.iter().map(|s| (*s).to_owned()).collect(),
                calculation_count: calc_names.len(),
                calculation_names: calc_names.iter().map(|s| (*s).to_owned()).collect(),
                calculation_kinds: BTreeMap::new(),
                parameter_count: 0,
                parameter_names: Vec::new(),
                filter_occurrence_count: 0,
                filter_occurrences: Vec::new(),
            },
            pbip_files: Vec::new(),
            resolved_pbip_dirs: BTreeMap::new(),
            root_report_folders: vec!["Case.Report".to_owned()],
            report_candidates: vec![ReportCandidateInput {
                key: "Case.Report".to_owned(),
                pages_dir_exists: true,
                pages,
            }],
            tmdl_files: vec![TextFileInput {
                name: "Sales.tmdl".to_owned(),
                readable: true,
                content: tmdl_content.to_owned(),
            }],
            manifest: ManifestInput {
                readable: true,
                content: manifest_content.to_owned(),
            },
        }
    }

    #[test]
    fn same_named_calculations_cannot_share_target_evidence() {
        let input = sample_case(
            vec!["Main"],
            vec!["Main"],
            vec!["Calculation_1", "Calculation_1"],
            "table Sales\n\tmeasure Calculation_1 = 1\n",
            r#"[{"name":"Calculation_1","status":"supported"}]"#,
        );
        let report = analyze_gate0_case(&input).unwrap();
        assert_eq!(
            report["comparison"]["representedCalculations"],
            json!(["Calculation_1"])
        );
        assert_eq!(
            report["comparison"]["unrepresentedCalculations"],
            json!(["Calculation_1"])
        );
        assert_eq!(report["omissions"].as_array().unwrap().len(), 1);
        assert_eq!(
            report["omissions"][0]["reason"],
            "Nombre de cálculo ambiguo: la evidencia no distingue los orígenes de datos"
        );
    }

    #[test]
    fn colliding_normalized_pages_keep_multiplicity() {
        let input = sample_case(vec!["A.B", "AB"], vec!["AB"], vec![], "", "[]");
        let report = analyze_gate0_case(&input).unwrap();
        assert_eq!(report["comparison"]["matchedExpectedPages"], json!(["AB"]));
        assert_eq!(report["comparison"]["missingExpectedPages"], json!(["A.B"]));
        assert_eq!(report["comparison"]["extraTargetPages"], json!([]));
        assert_eq!(report["omissions"][0]["category"], json!("page"));
        assert_eq!(report["omissions"][0]["sourceItem"], json!("A.B"));

        let extra_input = sample_case(vec!["AB"], vec!["A.B", "AB"], vec![], "", "[]");
        let extra_report = analyze_gate0_case(&extra_input).unwrap();
        assert_eq!(
            extra_report["comparison"]["matchedExpectedPages"],
            json!(["AB"])
        );
        assert_eq!(
            extra_report["comparison"]["missingExpectedPages"],
            json!([])
        );
        assert_eq!(
            extra_report["comparison"]["extraTargetPages"],
            json!(["A.B"])
        );
    }

    #[test]
    fn escaped_tmdl_apostrophes_preserve_full_identifier() {
        let tmdl = "table Sales\n\tmeasure 'Customer''s Sales' = SUM(Sales[Amount])\n\tcolumn 'O''Brien''s ID'\n";
        let input = sample_case(
            vec!["Main"],
            vec!["Main"],
            vec!["Customer's Sales"],
            tmdl,
            "[]",
        );
        let report = analyze_gate0_case(&input).unwrap();
        assert_eq!(
            report["target"]["semanticObjectNames"],
            json!(["Customer's Sales", "O'Brien's ID"])
        );
        assert_eq!(
            report["comparison"]["representedCalculations"],
            json!(["Customer's Sales"])
        );
        assert_eq!(report["comparison"]["unrepresentedCalculations"], json!([]));
    }

    #[test]
    fn unknown_manifest_status_is_not_reported_as_missing_status() {
        let manifest = r#"[{"name":"Pending","status":"unknown"},{"name":"NoField"}]"#;
        let input = sample_case(
            vec!["Main"],
            vec!["Main"],
            vec!["Absent", "NoField", "Pending"],
            "",
            manifest,
        );
        let report = analyze_gate0_case(&input).unwrap();
        let omissions = report["omissions"].as_array().unwrap();
        assert_eq!(omissions.len(), 3);
        assert_eq!(omissions[0]["sourceItem"], json!("Absent"));
        assert_eq!(
            omissions[0]["reason"],
            json!("No tiene objeto TMDL ni estado en el manifiesto de cálculos")
        );
        assert_eq!(omissions[1]["sourceItem"], json!("NoField"));
        assert_eq!(
            omissions[1]["reason"],
            json!(
                "No tiene objeto TMDL y el manifiesto de cálculos reporta estado no representado (unknown)"
            )
        );
        assert_eq!(omissions[2]["sourceItem"], json!("Pending"));
        assert_eq!(
            omissions[2]["reason"],
            json!(
                "No tiene objeto TMDL y el manifiesto de cálculos reporta estado no representado (unknown)"
            )
        );
    }

    #[test]
    fn rendered_markdown_uses_dataviz_tools_cli() {
        let md = render_gate0_markdown(&[]);
        assert!(md.contains(
            "dataviz-tools gate0-coverage --case \"SOURCE.twbx=MIGRATION_ROOT\" --json-output output/validation/gate0_coverage.json --markdown-output output/validation/gate0_coverage_matrix.md"
        ));
        assert!(!md.contains("scripts/generate_gate0_coverage.py"));
    }
}

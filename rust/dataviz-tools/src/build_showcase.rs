use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;

use chrono::Utc;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::cli::{Arg, Failure, Outcome, Parser, Streams};
use crate::fs_util::{
    check_no_linked_ancestors, lexical_absolute, read_bounded_bytes, sha256_lower_hex,
};
use crate::migration_run::{migrate, write_json};

const ARGS: &[Arg] = &[
    Arg::value(
        &["--sources"],
        "Create or verify the retained synthetic source files here.",
    ),
    Arg::value(&["--output"], "Write the full JSON handoff here."),
    Arg::value(
        &["--ui-output"],
        "Destination for the web showcase envelope.",
    ),
    Arg::value(
        &["--repetitions"],
        "Executions per filter case, 1 to 100 (default: 1).",
    ),
];
const REGIONS: [Option<&str>; 5] = [
    None,
    Some("North"),
    Some("South"),
    Some("West"),
    Some("Missing"),
];
const SOURCE_HASH: &str = "90e30f0242a0e7a5d3c3ca5d2f9734fe265463cc5e0ef8d6b192d50fccfe10b4";

macro_rules! sources {
    ($($file:literal),+ $(,)?)=>{ &[$(($file,include_bytes!(concat!("../../../Demos/migration_showcase/",$file)).as_slice())),+] };
}
const SOURCES: &[(&str, &[u8])] = sources![
    "RetailOperations.twb",
    "orders.csv",
    "powerbi/RetailOperations.Report/.platform",
    "powerbi/RetailOperations.Report/definition.pbir",
    "powerbi/RetailOperations.Report/definition/pages/4a7f4fa6b3103f149795/page.json",
    "powerbi/RetailOperations.Report/definition/pages/4a7f4fa6b3103f149795/visuals/430d4888054cd3d57c1b/visual.json",
    "powerbi/RetailOperations.Report/definition/pages/4a7f4fa6b3103f149795/visuals/f1ae3bd1a53a81e665ed/visual.json",
    "powerbi/RetailOperations.Report/definition/pages/930c6a7ebddacb2bae94/page.json",
    "powerbi/RetailOperations.Report/definition/pages/930c6a7ebddacb2bae94/visuals/292bdc57a6b452ceca1a/visual.json",
    "powerbi/RetailOperations.Report/definition/pages/930c6a7ebddacb2bae94/visuals/55e751ff4608d9fad418/visual.json",
    "powerbi/RetailOperations.Report/definition/pages/pages.json",
    "powerbi/RetailOperations.Report/definition/report.json",
    "powerbi/RetailOperations.Report/definition/version.json",
    "powerbi/RetailOperations.SemanticModel/.platform",
    "powerbi/RetailOperations.SemanticModel/definition.pbism",
    "powerbi/RetailOperations.SemanticModel/definition/model.tmdl",
    "powerbi/RetailOperations.SemanticModel/definition/tables/Orders.tmdl",
    "powerbi/RetailOperations.pbip",
    "showcase.schema.json",
];

pub fn generate_sources(root: &Path) -> Outcome<Vec<Value>> {
    let mut hash = Sha256::new();
    let mut files = Vec::new();
    let mut missing = Vec::new();
    for &(name, bytes) in SOURCES {
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update(Sha256::digest(bytes));
        let path = root.join(name);
        check_no_linked_ancestors(&path, "Synthetic input")?;
        if path.try_exists()? {
            if read_bounded_bytes(&path, 16 * 1024 * 1024, "Synthetic source")? != bytes {
                return Err(Failure::new(format!(
                    "Synthetic source differs; preserve and review: {name}"
                )));
            }
        } else {
            missing.push((path, bytes));
        }
        files.push(json!({"path":name,"sha256":sha256_lower_hex(bytes),"bytes":bytes.len()}));
    }
    if format!("{:x}", hash.finalize()) != SOURCE_HASH {
        return Err(Failure::new(
            "Review changes to the pinned synthetic sources before exporting.",
        ));
    }
    for (path, bytes) in missing {
        fs::create_dir_all(path.parent().unwrap())?;
        fs::File::create_new(path)?.write_all(bytes)?;
    }
    Ok(files)
}

fn invalid() -> Failure {
    Failure::new("Incomplete synthetic source, query or evidence")
}

pub fn synthetic_rows() -> Outcome<Vec<Value>> {
    let mut csv = csv::Reader::from_reader(SOURCES[1].1);
    let columns = csv.headers().map_err(|_| invalid())?.clone();
    let mut rows = Vec::new();
    for row in csv.records() {
        let row = row.map_err(|_| invalid())?;
        let mut record = Map::new();
        for (name, value) in columns.iter().zip(&row) {
            record.insert(
                name.into(),
                match name {
                    "OrderId" | "Revenue" | "Cost" | "Units" => {
                        json!(value.parse::<i64>().map_err(|_| invalid())?)
                    }
                    _ => json!(value),
                },
            );
        }
        rows.push(Value::Object(record));
    }
    Ok(rows)
}

pub fn numeric_oracle(rows: &[Value], region: Option<&str>) -> Outcome<Value> {
    let mut ids = BTreeSet::new();
    let mut categories = BTreeMap::new();
    let mut months = BTreeMap::new();
    let mut revenue = 0;
    let mut profit = 0;
    for row in rows
        .iter()
        .filter(|r| region.is_none_or(|name| r["Region"] == name))
    {
        if !ids.insert(row["OrderId"].as_i64().ok_or_else(invalid)?) {
            return Err(invalid());
        }
        let sales = row["Revenue"].as_i64().ok_or_else(invalid)?;
        let margin = sales - row["Cost"].as_i64().ok_or_else(invalid)?;
        revenue += sales;
        profit += margin;
        *categories
            .entry(row["Category"].as_str().ok_or_else(invalid)?)
            .or_insert(0) += sales;
        *months
            .entry(row["Month"].as_str().ok_or_else(invalid)?)
            .or_insert(0) += margin;
    }
    Ok(
        json!({"row_count":ids.len(),"grain_unique":true,"TotalRevenue":revenue,"GrossProfit":profit,"revenue_by_category":categories,"profit_by_month":months}),
    )
}

fn list<'a>(object: &'a Value, key: &str) -> Outcome<&'a [Value]> {
    object[key]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(invalid)
}

fn check_results(runtime: &Value, oracle: &Value) -> Outcome<Value> {
    let mut seen = BTreeSet::new();
    let mut results = Map::new();
    for v in list(&runtime["plan"], "visuals")? {
        let name = v["name"].as_str().ok_or_else(invalid)?;
        let columns = runtime["results"]["visuals"][name]
            .as_object()
            .ok_or_else(invalid)?;
        let roles = v["data_roles"].as_object().ok_or_else(invalid)?;
        if !v["query"].is_object()
            || roles
                .values()
                .any(|r| r.as_str().is_none_or(|key| !columns.contains_key(key)))
        {
            return Err(invalid());
        }
        let (field, metric, group) = if columns.contains_key("measure:TotalRevenue") {
            ("Category", "TotalRevenue", "revenue_by_category")
        } else {
            ("Month", "GrossProfit", "profit_by_month")
        };
        let values = columns
            .get(&format!("measure:{metric}"))
            .ok_or_else(invalid)?;
        let mut records = Vec::new();
        if v["kind"] == "kpi" {
            if !seen.insert(metric)
                || (if oracle["row_count"] == 0 {
                    !values.is_null()
                } else {
                    values.as_f64() != oracle[metric].as_f64()
                })
            {
                return Err(Failure::new(format!("KPI mismatch: {name}")));
            }
            records.push(json!({(metric):values}));
        } else {
            let labels = columns
                .get(&format!("field:{field}"))
                .and_then(Value::as_array)
                .ok_or_else(invalid)?;
            let values = values.as_array().ok_or_else(invalid)?;
            let expected = oracle[group].as_object().ok_or_else(invalid)?;
            if !seen.insert(group) || labels.len() != values.len() || labels.len() != expected.len()
            {
                return Err(Failure::new(format!("Group count mismatch: {name}")));
            }
            let mut unique = BTreeSet::new();
            for (label, value) in labels.iter().zip(values) {
                let label = label.as_str().ok_or_else(invalid)?;
                if !unique.insert(label)
                    || expected
                        .get(label)
                        .is_none_or(|v| v.as_f64() != value.as_f64())
                {
                    return Err(Failure::new(format!("Grouped value mismatch: {name}")));
                }
                records.push(json!({(field):label,(metric):value}));
            }
        }
        results.insert(name.to_owned(), Value::Array(records));
    }
    if seen.len() != 4 || results.len() != 4 {
        return Err(invalid());
    }
    Ok(Value::Object(results))
}

fn source(
    root: &Path,
    entry: &str,
    origin: &str,
    rows: &[Value],
    repetitions: usize,
) -> Outcome<Value> {
    let request = json!({"field":"Region","values":REGIONS,"repetitions":repetitions});
    let data = migrate(&root.join(entry), Some(&request))?;
    let import_compile_ms = data.validation["import_compile_ms"]
        .as_f64()
        .ok_or_else(invalid)?;
    let hydrated = list(&data.validation["datasets"]["Orders"], "rows")?;
    if hydrated != rows || rows.len() != 12 {
        return Err(Failure::new(format!(
            "{origin} row hydration differs from retained orders"
        )));
    }
    let mut cases = Vec::new();
    let mut samples = Vec::new();
    let snapshots = list(&data.validation, "cases")?;
    if snapshots.len() != REGIONS.len() {
        return Err(invalid());
    }
    for (case, region) in snapshots.iter().zip(REGIONS) {
        if case["value"] != json!(region) {
            return Err(invalid());
        }
        let oracle = numeric_oracle(rows, region)?;
        let results = check_results(&case["runtime"], &oracle)?;
        for ms in list(case, "milliseconds")? {
            samples.push(ms.as_f64().ok_or_else(invalid)?);
        }
        cases.push(json!({"region":region,"oracle":oracle,"results":results,"runtime":case["runtime"],"verdict":"pass"}));
    }
    if samples.len() != REGIONS.len() * repetitions {
        return Err(invalid());
    }
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    let default = &cases[1]["runtime"];
    let timings = json!({"samples":n,"p50_ms":(samples[(n-1)/2]+samples[n/2])/2.0,"p95_ms":samples[(n*95).div_ceil(100)-1],"max_ms":samples[n-1],"target_ms":200,"verdict":if samples[n-1]<200.0{"pass"}else{"fail"}});
    Ok(json!({
        "origin":origin,"entry":entry,"source_sha256":data.hash,"source_hash_scope":"sorted relative member paths, NUL, and raw member SHA-256 digests",
        "hydration":if origin=="tableau"{"packaged relative CSV"}else{"embedded M partition"},
        "source_row_count":rows.len(),"hydrated_row_count":hydrated.len(),"render_plan_derivation":"three_ir_snapshot",
        "semantic_model":data.model,"presentation_ir":data.presentation,"interaction_ir":data.interaction,
        "imported_render_plan":data.plan,"render_plan":default["plan"],"runtime_results":default["results"],"cases":cases,
        "timings":{"import_compile_ms":import_compile_ms,"filter_compile_and_query":timings}
    }))
}

fn corpus() -> Outcome<Value> {
    let root =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../pbir-importer/tests/fixtures/pbi_import");
    let sales = migrate(&root.join("synthetic_sales/SyntheticSales.pbip"), None)?;
    let layout = migrate(&root.join("synthetic_layout.pbix"), None)?;
    Ok(json!({
        "synthetic_sales":{"tables":list(&sales.model,"entities")?.len(),"visuals":list(&sales.plan,"visuals")?.len(),"row_hydration":if sales.validation["datasets"]==json!({}){"unavailable; external source declared only"}else{"materialized"}},
        "synthetic_layout.pbix":{"mode":layout.metadata["mode"],"layout":layout.metadata["layout"],"data_model_member_present":layout.metadata["data_model_member_present"]}
    }))
}

pub fn build_showcase(root: &Path, repetitions: usize) -> Outcome<Value> {
    if !(1..=100).contains(&repetitions) {
        return Err(Failure::new("Repetitions must be between 1 and 100."));
    }
    let files = generate_sources(root)?;
    let staging = tempfile::tempdir()?;
    generate_sources(staging.path())?;
    let rows = synthetic_rows()?;
    let sources = [
        source(
            staging.path(),
            "powerbi/RetailOperations.pbip",
            "power_bi",
            &rows,
            repetitions,
        )?,
        source(
            staging.path(),
            "RetailOperations.twb",
            "tableau",
            &rows,
            repetitions,
        )?,
    ];
    let performance = sources
        .iter()
        .all(|s| s["timings"]["filter_compile_and_query"]["verdict"] == "pass");
    let corpus = corpus()?;
    Ok(json!({
        "schema_version":"1.0.0","artifact_version":"retail-operations-v1","generated_at":Utc::now().to_rfc3339(),"origin":"original_synthetic",
        "source_sha256":SOURCE_HASH,"source_hash_scope":"ordered file paths, NUL, and raw SHA-256 digests", "files":files,"rows":rows,
        "default_filter":{"field":"Region","values":["North"]},"sources":sources,"corpus":corpus,
        "acceptance":{"structural":"partial: native import and compilation","numerical":"pass: independent synthetic row totals and groups","runtime":"pass: local service queries","interaction_performance":if performance{"pass"}else{"fail"},"visual":"requires_manual_review","production":"not_validated"},
        "gaps":["Only packaged CSV and embedded M rows were checked. The PBIX fixture has layout only.","Selections replace imported Region filters. Import timing includes the initial queries and artifact staging. Filter timings include recompilation and execution.","Desktop, browser fidelity and hosted operation require separate validation."]
    }))
}

fn label(en: &str, es: &str) -> Value {
    json!({"en":en,"es":es})
}

fn page_variant(page: &Value, case: &Value) -> Outcome<Value> {
    if case["verdict"] != "pass" {
        return Err(Failure::new("Cannot export failed numerical cases"));
    }
    let mut runtime = case["runtime"].clone();
    let visuals = runtime["plan"]["visuals"]
        .as_array_mut()
        .ok_or_else(invalid)?;
    visuals.retain(|v| v["page"] == page["page_id"]);
    if visuals.len() != 2 {
        return Err(invalid());
    }
    let names = visuals
        .iter()
        .map(|v| v["name"].as_str().map(str::to_owned).ok_or_else(invalid))
        .collect::<Outcome<BTreeSet<_>>>()?;
    let results = runtime["results"]["visuals"]
        .as_object_mut()
        .ok_or_else(invalid)?;
    results.retain(|name, _| names.contains(name));
    if results.len() != 2 {
        return Err(invalid());
    }
    let group = if results.values().any(|r| r.get("field:Category").is_some()) {
        "revenue_by_category"
    } else {
        "profit_by_month"
    };
    let values = case["oracle"][group]
        .as_object()
        .ok_or_else(invalid)?
        .iter()
        .map(|(name, value)| json!({"label":label(name,name),"value":value}))
        .collect::<Vec<_>>();
    Ok(
        json!({"filter":case["region"].as_str().unwrap_or("all"),"runtime":runtime,"sourceValues":values}),
    )
}

pub fn ui_artifact(artifact: &Value) -> Outcome<Value> {
    if artifact["origin"] != "original_synthetic"
        || artifact["schema_version"] != "1.0.0"
        || artifact["source_sha256"] != SOURCE_HASH
    {
        return Err(invalid());
    }
    let mut examples = Vec::new();
    let labels = [
        label("All regions", "Todas las regiones"),
        label("North", "Norte"),
        label("South", "Sur"),
        label("West", "Oeste"),
        label("Empty selection", "Selección vacía"),
    ];
    let options = REGIONS
        .into_iter()
        .zip(labels)
        .map(|(region, text)| json!({"value":region.unwrap_or("all"),"label":text}))
        .collect::<Vec<_>>();
    for source in list(artifact, "sources")? {
        let mut pages = Vec::new();
        for page in list(&source["presentation_ir"], "pages")? {
            let variants = list(source, "cases")?
                .iter()
                .map(|case| page_variant(page, case))
                .collect::<Outcome<Vec<_>>>()?;
            if variants.len() != 5 {
                return Err(invalid());
            }
            let name = page["name"].as_str().ok_or_else(invalid)?;
            pages.push(json!({"id":page["page_id"],"title":label(name,name),"width":page["width"],"height":page["height"],"variants":variants}));
        }
        if pages.len() != 2 {
            return Err(invalid());
        }
        pages.sort_by_key(|p| p["title"]["en"] != "Overview");
        let reference = json!({"source":format!("Demos/migration_showcase/{}",source["entry"].as_str().ok_or_else(invalid)?),"sha256":source["source_sha256"],"timestamp":artifact["generated_at"]});
        let powerbi = source["origin"] == "power_bi";
        let table = if powerbi { "Orders" } else { "" };
        examples.push(json!({
            "id":if powerbi{"power-bi"}else{"tableau"},"title":label("Synthetic retail / Q1 2026","Comercio ficticio / T1 2026"),
            "filter":{"label":label("Region","Región"),"options":options},"pages":pages,
            "mappings":[
                {"kind":"metric","source":format!("SUM({table}[Revenue])"),"destination":"measure:TotalRevenue","note":label("Revenue summed before rendering","Ingresos sumados antes de mostrar los datos")},
                {"kind":"metric","source":format!("SUM({table}[Revenue]) - SUM({table}[Cost])"),"destination":"measure:GrossProfit","note":label("Revenue minus cost","Ingresos menos costos")},
                {"kind":"filter","source":"Region","destination":"field:Region","note":label("Filters input rows before grouping","Filtra las filas antes de agrupar")}
            ],
            "evidence":[
                {"dimension":"structural","status":"partial","reference":reference,"detail":label("Native import and compilation completed. Desktop was not exercised.","Importación y compilación nativas completadas. Sin pruebas en Desktop.")},
                {"dimension":"numerical","status":"passed","reference":reference,"detail":label("Checked totals and groups for five selections against 12 original synthetic rows.","Totales y grupos de cinco selecciones verificados con las 12 filas sintéticas originales.")},
                {"dimension":"runtime","status":"partial","reference":reference,"detail":label("The browser replays precomputed results from local Rust queries.","El navegador reproduce resultados precalculados con consultas locales en Rust.")},
                {"dimension":"visual","status":"requires_manual_review","detail":label("Source illustrations require comparison with vendor captures.","Las ilustraciones requieren comparación con capturas del proveedor.")},
                {"dimension":"operational","status":"not_run","detail":label("Hosted isolation, refresh and recovery remain unverified.","Falta verificar el aislamiento, la actualización y la recuperación en la nube.")}
            ]
        }));
    }
    if examples.len() != 2 {
        return Err(invalid());
    }
    Ok(
        json!({"schema_version":"migration-showcase/1","kind":"migration_artifact","id":artifact["artifact_version"],"examples":examples,
        "description":label("DataVIZ imported and queried both synthetic sources. Region replaces the original filter. Each page replays the selected results. Source views are illustrations.","DataVIZ importó y consultó ambos orígenes sintéticos. Región sustituye el filtro original. Cada página reproduce los resultados seleccionados. Las vistas de origen son ilustraciones.")}),
    )
}

pub fn run(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools build-showcase",
        "Build and verify both synthetic migration examples using dataviz-server.",
        ARGS,
    );
    let m = parser.parse(args)?;
    let repetitions = parser
        .number::<usize>(&m, "--repetitions", "integer")?
        .unwrap_or(1);
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = |key: &str, default: &str| {
        lexical_absolute(&m.get(key).map_or_else(|| repo.join(default), Into::into))
    };
    let root = path("--sources", "Demos/migration_showcase")?;
    let output = path("--output", ".cache/test_runs/migration/showcase.json")?;
    let ui = path(
        "--ui-output",
        "apps/dataviz_web/public/migration-showcase.json",
    )?;
    if output == ui || output.starts_with(&root) || ui.starts_with(&root) {
        return Err(Failure::new(
            "Choose distinct output files outside the source folder.",
        ));
    }
    let artifact = build_showcase(&root, repetitions)?;
    let web = ui_artifact(&artifact)?;
    write_json(&output, &artifact)?;
    write_json(&ui, &web)?;
    writeln!(
        streams.out,
        "Verified both sources and five region selections. Wrote {} and {}.",
        output.display(),
        ui.display()
    )?;
    Ok(0)
}

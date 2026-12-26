use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

use crate::cli::{Arg, Failure, Outcome, Parser, REPORT_ARG, Streams};
use crate::fs_util::{check_no_linked_ancestors, lexical_absolute, sha256_lower_hex};
use crate::migration_run::{Migration, extension, inventory, migrate, write_json};
use crate::validate_runtime_numeric::evaluate;

const ARGS: &[Arg] = &[
    Arg::positional(
        &["folder"],
        "Recursively inspect PBIX, PBIP, TWB and TWBX sources.",
    ),
    REPORT_ARG,
];

fn private_destination(path: &Path) -> Outcome<()> {
    check_no_linked_ancestors(path, "Report")?;
    let invalid =
        || Failure::new("Use a Git-ignored JSON report path or a location outside a checkout.");
    if extension(path) != "json" {
        return Err(invalid());
    }
    if let Some(repo) = path.ancestors().skip(1).find(|p| p.join(".git").exists()) {
        let rel = path.strip_prefix(repo).map_err(|_| invalid())?;
        if rel.starts_with(".git")
            || !Command::new("git")
                .current_dir(repo)
                .args(["check-ignore", "-q", "--"])
                .arg(rel)
                .output()?
                .status
                .success()
        {
            return Err(invalid());
        }
    }
    Ok(())
}

fn verdicts(data: &Migration) -> Value {
    let mut report = json!({"structural":"compiled","numeric":"blocked","runtime":"blocked","visual":"blocked","source_sha256":data.hash,"reference":"blocked","checked_values":0,"executed_queries":0});
    let Some(visuals) = data.plan["visuals"].as_array().filter(|v| !v.is_empty()) else {
        report["structural"] = json!("blocked");
        return report;
    };
    report["visual_count"] = json!(visuals.len());
    let executed = visuals
        .iter()
        .filter(|v| {
            let Some(name) = v["name"].as_str() else {
                return false;
            };
            let state = &data.results["visuals"][name];
            v["query"].is_object()
                && state["status"].is_null()
                && state.as_object().is_some_and(|columns| {
                    columns
                        .keys()
                        .any(|k| k.starts_with("measure:") || k.starts_with("field:"))
                })
        })
        .count();
    report["executed_queries"] = json!(executed);
    if executed > 0 {
        report["runtime"] = json!(if executed == visuals.len() {
            "executed"
        } else {
            "partial"
        });
    }
    let Ok(checks) = evaluate(
        &data.plan,
        &data.results,
        &data.model,
        &data.validation["datasets"],
    ) else {
        return report;
    };
    let checked: u64 = checks
        .iter()
        .filter_map(|c| c["checked_values"].as_u64())
        .sum();
    report["checked_values"] = json!(checked);
    if checked > 0 {
        report["reference"] = json!("independent_arithmetic_on_hydrated_rows");
    }
    report["numeric"] = json!(if checks.iter().any(|c| c["status"] == "failed") {
        "mismatch"
    } else if checked == 0 {
        "blocked"
    } else if checks.iter().all(|c| c["status"] == "passed") {
        "matched_supported_cells"
    } else {
        "partial"
    });
    report
}

pub fn run(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let m = Parser::new(
        "dataviz-tools validate-corpus",
        "Run native migrations in temporary directories. Report only opaque identities, validation counts and verdicts.",
        ARGS,
    ).parse(args)?;
    let folder = lexical_absolute(Path::new(m.text("folder")))?;
    let report = lexical_absolute(Path::new(m.or(
        "--report",
        ".cache/test_runs/private-validation/report.json",
    )))?;
    private_destination(&report)?;
    let files = inventory(&folder)
        .map_err(|_| Failure::new("Cannot safely inventory the entire corpus."))?;
    let mut cases = Vec::new();
    for source in files {
        let format = extension(&source);
        if !matches!(format.as_str(), "pbix" | "pbip" | "twb" | "twbx") {
            continue;
        }
        let relative = source
            .strip_prefix(&folder)
            .ok()
            .and_then(Path::to_str)
            .ok_or_else(|| Failure::new("Invalid corpus path"))?
            .replace('\\', "/");
        let mut case = match migrate(&source, None) {
            Ok(data) => verdicts(&data),
            Err(_) => {
                json!({"structural":"blocked","numeric":"blocked","runtime":"blocked","visual":"blocked","reference":"blocked","blocker":"preflight_or_migration"})
            }
        };
        case["id"] = json!(sha256_lower_hex(relative.as_bytes()));
        case["format"] = json!(format);
        case["query_execution"] = case["runtime"].clone();
        cases.push(case);
    }
    let matched = cases
        .iter()
        .filter(|c| {
            c["numeric"] == "matched_supported_cells"
                && c["runtime"] == "executed"
                && c["structural"] == "compiled"
        })
        .count();
    write_json(
        &report,
        &json!({"schema_version":"1.0.0","mode":"execute","case_count":cases.len(),"cases":cases}),
    )?;
    writeln!(
        streams.out,
        "Supported cells matched in {matched} of {} sources. Visual review remains blocked.",
        cases.len()
    )?;
    Ok(u8::from(cases.is_empty() || matched != cases.len()))
}

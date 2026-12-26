use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use dataviz_calculation_extractor::{MAX_XML_BYTES, PROTOCOL, run as run_calc_extractor};
use dataviz_pycompat::strip;
use serde_json::{Value, json};

use crate::cli::{Arg, Failure, Outcome, Parser, Streams};
use crate::engine::call_engine;
use crate::fs_util::read_twb_xml;

const MAX_SOURCE_BYTES: usize = 128 * 1024 * 1024;

const ARGS: &[Arg] = &[
    Arg::value(&["--twb", "-t"], "Ruta al archivo Tableau (.twb o .twbx).").required(),
    Arg::value(
        &["--output", "-o"],
        "Directorio base de salida (default: ./output).",
    ),
    Arg::value(
        &["--name", "-n"],
        "Nombre del proyecto (por defecto: nombre archivo).",
    ),
    Arg::append(
        &["--page"],
        "Migra solo el dashboard u hoja indicado; repetir para varias paginas.",
    ),
    Arg::flag(&["--pbir"], "Modo Moderno (PBIR/TMDL) [Default]."),
    Arg::flag(
        &["--pbirs"],
        "Modo Legacy (Report Server); fuera de alcance del migrador Rust, siempre se rechaza.",
    ),
    Arg::flag(&["--analyze-only"], "Solo analizar calculos sin migrar."),
    Arg::flag(&["--no-validate"], "Saltar validacion post-migracion."),
    Arg::flag(&["--open"], "Abrir carpeta al finalizar (si es exitosa)."),
    Arg::flag(&["--verbose", "-v"], "Logs detallados."),
];

fn analyze_workbook(source_path: &Path, xml: &str, streams: &mut Streams<'_>) -> Outcome {
    let file_name = source_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let response = call_engine(
        "Calculation extractor",
        json!({
            "protocol": PROTOCOL,
            "op": "extract_calculations",
            "file_path": source_path.to_string_lossy(),
            "xml": xml,
        }),
        run_calc_extractor,
    )?;
    let calcs = response
        .get("analysis")
        .and_then(|analysis| analysis.get("calculated_fields"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let total = calcs.len();
    let lod_count = calcs
        .iter()
        .filter(|calc| calc.get("calc_type").and_then(Value::as_str) == Some("lod"))
        .count();
    let table_calc_count = calcs
        .iter()
        .filter(|calc| calc.get("calc_type").and_then(Value::as_str) == Some("table_calc"))
        .count();
    writeln!(streams.out, "ANALIZANDO: {file_name}")?;
    writeln!(streams.out, "  Total Calculos: {total}")?;
    writeln!(streams.out, "  LODs: {lod_count}")?;
    writeln!(streams.out, "  Table Calcs: {table_calc_count}")?;
    Ok(0)
}

pub(crate) fn server_binary() -> PathBuf {
    let name = format!("dataviz-server{}", std::env::consts::EXE_SUFFIX);
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(&name);
        if sibling.is_file() {
            return sibling;
        }
        if dir.ends_with("deps")
            && let Some(parent) = dir.parent()
            && parent.join(&name).is_file()
        {
            return parent.join(name);
        }
    }
    PathBuf::from(name)
}

pub fn run(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser {
        exclusive: &["--pbir", "--pbirs"],
        ..Parser::new(
            "dataviz-tools migrate",
            "Migrador Universal Tableau -> Power BI",
            ARGS,
        )
    };
    let matches = parser.parse(args)?;
    let source = Path::new(matches.text("--twb"));
    let resolved = fs::canonicalize(source).map_err(|error| Failure::io(source, &error))?;
    let (xml, _hash) = read_twb_xml(&resolved, MAX_XML_BYTES, MAX_SOURCE_BYTES)?;
    if matches.flag("--analyze-only") {
        return analyze_workbook(&resolved, &xml, streams);
    }
    let mode = if matches.flag("--pbirs") {
        "pbirs"
    } else {
        "pbir"
    };
    if mode == "pbirs" {
        return Err(Failure::new(
            "Legacy PBIRS (Report Server) output (--pbirs) is out of scope for the pure-Rust migrator; use --pbir (default).",
        ));
    }
    let output = matches.or("--output", "./output");
    let pages = matches.all("--page");
    if pages.iter().any(|page| strip(page).is_empty()) {
        return Err(Failure::new(
            "Page names passed to --page must not be blank.",
        ));
    }
    let _open = matches.flag("--open");
    let _verbose = matches.flag("--verbose");
    let server_bin = server_binary();
    let mut cmd = Command::new(&server_bin);
    cmd.args([
        "migrate-workbook",
        "--source",
        &resolved.to_string_lossy(),
        "--output",
        output,
        "--json",
    ]);
    if let Some(name) = matches.get("--name") {
        cmd.args(["--name", name]);
    }
    for page in pages {
        cmd.args(["--page", page.as_str()]);
    }
    let result = cmd.output().map_err(|error| {
        Failure::new(format!(
            "Failed to launch {} for full migration: {error}",
            server_bin.display()
        ))
    })?;
    if !result.stderr.is_empty() {
        streams
            .err
            .write_all(&result.stderr)
            .map_err(Failure::from)?;
    }
    if !result.status.success() {
        if !result.stdout.is_empty() {
            streams
                .out
                .write_all(&result.stdout)
                .map_err(Failure::from)?;
        }
        return Err(Failure::new("dataviz-server migrate-workbook failed."));
    }
    let summary: Value = serde_json::from_slice(&result.stdout)
        .map_err(|error| Failure::new(format!("Invalid migration summary JSON: {error}")))?;
    let output_dir = summary
        .get("output_dir")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::new("Migration summary missing output_dir."))?;
    let files_written = summary
        .get("files_written")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    writeln!(
        streams.out,
        "Migrated {} -> {output_dir} ({files_written} files)",
        resolved.display()
    )?;
    let pbip_dir = Path::new(output_dir).join("pbip");
    if summary["export_status"] == "schema_only" {
        writeln!(
            streams.out,
            "Schema-only PBIP: no source data. Configure the external data source to run queries."
        )?;
    }
    if matches!(
        summary["export_status"].as_str(),
        Some(
            "not_generated_external_data"
                | "not_generated_row_level_security"
                | "not_generated_large_data"
                | "not_generated_unsupported"
        )
    ) {
        writeln!(streams.out, "Neutral IR only: {}", summary["export_status"])?;
        return Ok(0);
    }
    if !pbip_dir.is_dir() {
        return Err(Failure::new(
            "PBIP project not generated: the workbook does not package its data. Only the neutral documents were written.",
        ));
    }
    if !matches.flag("--no-validate") {
        return crate::validate_pbip::run(&[pbip_dir.to_string_lossy().into_owned()], streams);
    }
    Ok(0)
}

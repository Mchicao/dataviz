use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use dataviz_credential_safety::{
    Finding, MAX_FILE_BYTES, MAX_FILES, MAX_TOTAL_BYTES, Report, scan_files,
};
use serde_json::json;

use crate::cli::{Arg, Failure, Outcome, Parser, Streams};
use crate::fs_util::{is_symlink_or_junction, json_pretty};

const EXCLUDE_DIRS: &[&str] = &[
    ".git",
    ".venv",
    ".cache",
    "target",
    "__pycache__",
    ".pytest_cache",
    "node_modules",
    ".agent",
    ".gemini",
];

const SCANNED_EXTENSIONS: &[&str] = &[
    "py", "js", "json", "bat", "ps1", "md", "txt", "rs", "blood", "ts", "tsx", "jsx", "mjs", "cjs",
    "toml", "yaml", "yml", "sql", "sh",
];

const ARGS: &[Arg] = &[
    Arg::value(&["--path", "-p"], "Directory to scan (default: .)."),
    Arg::flag(&["--json"], "Emit JSON report instead of text output."),
];

fn should_scan_file(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    let lower_name = file_name.to_ascii_lowercase();
    if lower_name == "scan_secrets.py" || lower_name.contains(".env.example") {
        return false;
    }
    if lower_name == ".env" || lower_name.starts_with(".env.") {
        return true;
    }
    let Some(ext) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    SCANNED_EXTENSIONS.contains(&lower.as_str())
}

fn collect_files(
    root: &Path,
    out: &mut Vec<(String, Vec<u8>)>,
    skipped: &mut usize,
) -> Outcome<()> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            *skipped += 1;
            continue;
        };
        let mut children = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => children.push(entry.path()),
                Err(_) => *skipped += 1,
            }
        }
        children.sort();
        for path in children {
            if is_symlink_or_junction(&path) {
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                *skipped += 1;
                continue;
            };
            if metadata.is_dir() {
                let name = path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or_default();
                if !EXCLUDE_DIRS.contains(&name) {
                    stack.push(path);
                }
                continue;
            }
            if !metadata.is_file() || !should_scan_file(&path) {
                continue;
            }
            if metadata.len() > MAX_FILE_BYTES as u64 {
                *skipped += 1;
                continue;
            }
            let Ok(file) = File::open(&path) else {
                *skipped += 1;
                continue;
            };
            let mut raw = Vec::new();
            if file
                .take((MAX_FILE_BYTES as u64).saturating_add(1))
                .read_to_end(&mut raw)
                .is_err()
                || raw.len() > MAX_FILE_BYTES
            {
                *skipped += 1;
                continue;
            }
            out.push((path.to_string_lossy().into_owned(), raw));
        }
    }
    Ok(())
}

fn scan_batched(files: Vec<(String, Vec<u8>)>, initial_skipped: usize) -> Report {
    let mut merged = Report {
        findings: Vec::new(),
        scanned_files: 0,
        redactions: 0,
        skipped_files: initial_skipped,
    };
    let mut batch: Vec<(String, Vec<u8>)> = Vec::new();
    let mut batch_bytes = 0usize;
    for (source, raw) in files {
        let len = raw.len();
        if !batch.is_empty() && (batch.len() >= MAX_FILES || batch_bytes + len > MAX_TOTAL_BYTES) {
            let report = scan_files(&batch);
            merged.scanned_files += report.scanned_files;
            merged.redactions += report.redactions;
            merged.skipped_files += report.skipped_files;
            merged.findings.extend(report.findings);
            batch.clear();
            batch_bytes = 0;
        }
        batch_bytes += len;
        batch.push((source, raw));
    }
    if !batch.is_empty() {
        let report = scan_files(&batch);
        merged.scanned_files += report.scanned_files;
        merged.redactions += report.redactions;
        merged.skipped_files += report.skipped_files;
        merged.findings.extend(report.findings);
    }
    merged
}

fn report_to_json(report: &Report) -> serde_json::Value {
    let findings: Vec<serde_json::Value> = report
        .findings
        .iter()
        .map(|finding: &Finding| {
            json!({
                "kind": finding.kind,
                "severity": finding.severity,
                "source": finding.source,
                "line": finding.line,
                "message": finding.message,
            })
        })
        .collect();
    json!({
        "findings": findings,
        "scanned_files": report.scanned_files,
        "redactions": report.redactions,
        "skipped_files": report.skipped_files,
    })
}

fn normalize_args(args: &[String]) -> Vec<String> {
    if args.iter().any(|arg| {
        arg == "--path" || arg == "-p" || arg.starts_with("--path=") || arg.starts_with("-p")
    }) {
        return args.to_vec();
    }
    let mut rewritten = Vec::with_capacity(args.len() + 1);
    let mut took_positional = false;
    let mut only_positional = false;
    for arg in args {
        if !only_positional && arg == "--" {
            only_positional = true;
            rewritten.push(arg.clone());
            continue;
        }
        if !took_positional && (only_positional || !arg.starts_with('-') || arg == "-") {
            rewritten.push("--path".to_owned());
            rewritten.push(arg.clone());
            took_positional = true;
            continue;
        }
        rewritten.push(arg.clone());
    }
    rewritten
}

pub fn run(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools scan-secrets",
        "Scan a directory for hardcoded credentials and secrets.",
        ARGS,
    );
    let normalized = normalize_args(args);
    let matches = parser.parse(&normalized)?;
    let start = Path::new(matches.or("--path", "."));
    let resolved = fs::canonicalize(start).map_err(|error| Failure::io(start, &error))?;
    let mut files = Vec::new();
    let mut skipped = 0usize;
    if resolved.is_file() {
        let raw = fs::read(&resolved).map_err(|error| Failure::io(&resolved, &error))?;
        if raw.len() > MAX_FILE_BYTES {
            skipped += 1;
        } else {
            files.push((resolved.to_string_lossy().into_owned(), raw));
        }
    } else if resolved.is_dir() {
        collect_files(&resolved, &mut files, &mut skipped)?;
    } else {
        return Err(Failure::new(format!(
            "Path is not a file or directory: {}",
            resolved.display()
        )));
    }
    let report = scan_batched(files, skipped);
    if matches.flag("--json") {
        let rendered = json_pretty(&report_to_json(&report))?;
        writeln!(streams.out, "{rendered}")?;
    } else {
        writeln!(
            streams.out,
            "Scanning for secrets in {}...",
            resolved.display()
        )?;
        if report.skipped_files > 0 {
            writeln!(
                streams.out,
                "Skipped entries (unreadable, binary or too large): {}",
                report.skipped_files
            )?;
        }
        if report.findings.is_empty() && report.skipped_files > 0 {
            writeln!(
                streams.out,
                "No hardcoded credentials found in the scanned files."
            )?;
        } else if report.findings.is_empty() {
            writeln!(streams.out, "No hardcoded credentials found.")?;
        } else {
            for finding in &report.findings {
                writeln!(
                    streams.out,
                    "POTENTIAL SECRET ({}) found in: {}",
                    finding.kind, finding.source
                )?;
            }
            writeln!(streams.out, "Secrets found! Please remove them.")?;
        }
    }
    Ok(if report.findings.is_empty() { 0 } else { 1 })
}

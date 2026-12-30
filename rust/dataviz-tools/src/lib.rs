pub mod audit_semantic;
pub mod build_showcase;
pub mod check_postgres;
pub mod cli;
pub mod dax;
pub mod dax_common;
pub mod engine;
pub mod fs_util;
pub mod gate0_coverage;
pub mod migrate;
pub mod migration_manifest;
mod migration_run;
pub mod scan_secrets;
pub mod validate_corpus;
pub mod validate_fidelity;
pub mod validate_migration;
pub mod validate_migration_oracle;
pub mod validate_pbip;
pub mod validate_runtime_numeric;
pub mod validate_semantic;
pub mod visual_validation;

use cli::{Failure, Outcome, Streams};

const HELP_TEXT: &str = "\
usage: dataviz-tools [-h] <command> [args...]

DataVIZ operational CLI tools.

commands:
  build-showcase     Import, query and verify the synthetic migration showcase.
  validate-runtime-numeric  Check runtime results against raw rows independently.
  validate-corpus    Migrate a folder of workbooks and write anonymized verdicts.
  scan-secrets       Scan a directory for hardcoded credentials and secrets.
  audit-semantic     Run static TMDL semantic model audit on a migration root.
  gate0-coverage     Generate Gate 0 JSON and Markdown coverage evidence.
  validate-semantic  Validate generated measures against a semantic oracle.
  validate-fidelity  Assess a migration with the fidelity oracle or verify a report.
  validate-pbip      Validate a PBIP output project structure and bindings.
  migrate            Analyze or migrate a Tableau workbook (.twb or .twbx).
  validate-migration-oracle  Validate materialized CSV tables against an oracle manifest.
  migration-manifest Emit PostgreSQL schema migration versions and SHA-256 digests.
  check-postgres     Check a PostgreSQL DSN from standard input without connecting.
  dax-queries        Generate DAX validation queries from RenderPlan and SemanticModel.
  dax-report         Generate pending DAX validation report (oracle -> queries -> comparison).
  validate-dax-numeric  Validate DAX numeric trace JSONL or G0 inventory web oracle.
  validate-dax-table Validate tabular DAX traces against runtime results.
  rescore-visual     Re-score visual fidelity from explicit source/payload pairings.
  compare-visual     Compare two raw RGB/RGBA image buffers across visual regions.
  validate-fidelity-corpus  Validate a v2.0.0 fidelity corpus manifest against rooted evidence.
  validate-migration Validate migrated corpus across structural, numeric, and web channels.

options:
  -h, --help         show this help message and exit
";

const USAGE_LINE: &str = "usage: dataviz-tools [-h] <command> [args...]";

pub fn run(args: &[String], streams: &mut Streams<'_>) -> u8 {
    match dispatch(args, streams) {
        Ok(code) => code,
        Err(Failure::Help(text)) => {
            let _ = write!(streams.out, "{text}");
            0
        }
        Err(Failure::Usage(text)) => {
            let _ = writeln!(streams.err, "{text}");
            2
        }
        Err(Failure::Message(text)) => {
            let _ = writeln!(streams.err, "{text}");
            1
        }
    }
}

pub fn dispatch(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let Some(command) = args.first() else {
        return Err(Failure::Usage(format!(
            "{USAGE_LINE}\ndataviz-tools: error: a subcommand is required"
        )));
    };
    let rest = &args[1..];
    match command.as_str() {
        "-h" | "--help" => Err(Failure::Help(HELP_TEXT.to_owned())),
        "build-showcase" => build_showcase::run(rest, streams),
        "validate-runtime-numeric" => validate_runtime_numeric::run(rest, streams),
        "validate-corpus" => validate_corpus::run(rest, streams),
        "scan-secrets" => scan_secrets::run(rest, streams),
        "audit-semantic" => audit_semantic::run(rest, streams),
        "gate0-coverage" => gate0_coverage::run(rest, streams),
        "validate-semantic" => validate_semantic::run(rest, streams),
        "validate-fidelity" => validate_fidelity::run(rest, streams),
        "validate-pbip" => validate_pbip::run(rest, streams),
        "migrate" => migrate::run(rest, streams),
        "validate-migration-oracle" => validate_migration_oracle::run(rest, streams),
        "migration-manifest" => migration_manifest::run(rest, streams),
        "check-postgres" => check_postgres::run(rest),
        "dax-queries" => dax::run_queries(rest, streams),
        "dax-report" => dax::run_report(rest, streams),
        "validate-dax-numeric" => dax::run_validate_numeric(rest, streams),
        "validate-dax-table" => dax::run_validate_table(rest, streams),
        "rescore-visual" => visual_validation::run_rescore(rest, streams),
        "compare-visual" => visual_validation::run_compare_visual(rest, streams),
        "validate-fidelity-corpus" => {
            visual_validation::run_validate_fidelity_corpus(rest, streams)
        }
        "validate-migration" => validate_migration::run(rest, streams),
        other => Err(Failure::Usage(format!(
            "{USAGE_LINE}\ndataviz-tools: error: invalid choice: '{other}' (choose from scan-secrets, audit-semantic, gate0-coverage, validate-semantic, validate-fidelity, validate-pbip, migrate, build-showcase, validate-runtime-numeric, validate-corpus, validate-migration-oracle, migration-manifest, check-postgres, dax-queries, dax-report, validate-dax-numeric, validate-dax-table, rescore-visual, compare-visual, validate-fidelity-corpus, validate-migration)"
        ))),
    }
}

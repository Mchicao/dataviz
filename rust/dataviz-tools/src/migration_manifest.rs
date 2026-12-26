use std::path::Path;

use dataviz_service_store::migration_manifest_entries;
use serde_json::{Map, Value, json};

use crate::cli::{Arg, Failure, Outcome, Parser, Streams};
use crate::fs_util::{json_pretty, write_text_file};

const ARGS: &[Arg] = &[Arg::value(&["--out"], "Optional JSON output path.")];

pub fn build_manifest_json() -> Outcome<Value> {
    let entries = migration_manifest_entries()
        .map_err(|error| Failure::new(format!("Failed to load migration manifest: {error:?}")))?;
    let mut out = Map::new();
    for (version, entry) in entries {
        out.insert(
            version.to_string(),
            json!({
                "sha256": entry.sha256,
                "legacy_sha256": entry.legacy_sha256,
            }),
        );
    }
    Ok(Value::Object(out))
}

pub fn run(args: &[String], streams: &mut Streams<'_>) -> Outcome {
    let parser = Parser::new(
        "dataviz-tools migration-manifest",
        "Emit PostgreSQL schema migration versions, SHA-256 digests, and accepted legacy digests.",
        ARGS,
    );
    let matches = parser.parse(args)?;
    let manifest = build_manifest_json()?;
    let rendered = json_pretty(&manifest)?;
    if let Some(out_path) = matches.get("--out") {
        write_text_file(Path::new(out_path), &format!("{rendered}\n"))?;
    }
    writeln!(streams.out, "{rendered}")?;
    Ok(0)
}

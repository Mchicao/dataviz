use pbir_importer::{Result, fixture_path, import_project, normalize_for_parity};
use std::path::{Path, PathBuf};

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    let compiled = first.as_deref().is_some_and(|s| s == "--compiled-plan");
    let source = (if compiled { args.next() } else { first })
        .map(PathBuf::from)
        .unwrap_or_else(fixture_path);
    let workspace = args.next().map(PathBuf::from).unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/pbi_import")
    });
    if args.next().is_some() {
        return Err(
            "Usage: parity [--compiled-plan] [PBIP_ENTRY_OR_DIRECTORY] [WORKSPACE_ROOT]".into(),
        );
    }
    let mut value = import_project(&source, &workspace)?;
    if compiled {
        value = pbir_importer::compiler::compile_imported(&value)?;
        value.sort_all_objects();
    } else {
        normalize_for_parity(&mut value);
    }
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

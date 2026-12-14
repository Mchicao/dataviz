use pbir_importer::{IMPORT_PROTOCOL, import_source_ast, rejection_code};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

fn emit(envelope: &Value) -> ExitCode {
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    let written = serde_json::to_writer(&mut stdout, envelope)
        .map_err(io::Error::from)
        .and_then(|()| stdout.flush());
    if written.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn main() -> ExitCode {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [source, workspace] = args.as_slice() else {
        let _ = emit(&json!({"protocol":IMPORT_PROTOCOL,"status":"error","code":"usage"}));
        return ExitCode::from(2);
    };
    if !source.is_absolute() || !workspace.is_absolute() {
        let _ = emit(&json!({"protocol":IMPORT_PROTOCOL,"status":"error","code":"usage"}));
        return ExitCode::from(2);
    }
    match import_source_ast(source, workspace) {
        Ok(source_ast) => {
            emit(&json!({"protocol":IMPORT_PROTOCOL,"status":"ok","source_ast":source_ast}))
        }
        Err(error) => emit(
            &json!({"protocol":IMPORT_PROTOCOL,"status":"unsupported","code":rejection_code(error.as_ref())}),
        ),
    }
}

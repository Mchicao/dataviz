use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: hyper-boundary <export.csv> <expression.m> [--emit <normalized.txt>]";

fn main() -> ExitCode {
    let mut positional: Vec<String> = Vec::new();
    let mut emit: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--emit" => match args.next() {
                Some(path) => emit = Some(PathBuf::from(path)),
                None => {
                    eprintln!("{USAGE}");
                    return ExitCode::FAILURE;
                }
            },
            other => positional.push(other.to_string()),
        }
    }
    let [csv_path, m_path] = positional.as_slice() else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    match hyper_boundary::consume_export(Path::new(csv_path), Path::new(m_path), emit.as_deref()) {
        Ok((expression, report)) => {
            println!("boundary ok: open exports consumed without the proprietary Hyper engine");
            println!("  csv: {csv_path}");
            println!("  m File.Contents: {}", expression.csv_path);
            for (name, m_type) in &expression.columns {
                println!("  column {name:?} -> {m_type}");
            }
            println!("  rows: {}", report.row_count);
            println!("  fnv1a64(normalized rows): 0x{:016x}", report.fnv1a64);
            match emit {
                Some(path) => println!("  normalized stream: {}", path.display()),
                None => println!("  normalized stream: <discarded>"),
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("boundary violation: {err}");
            ExitCode::FAILURE
        }
    }
}

use std::io;
use std::process::ExitCode;

use dataviz_tools::cli::Streams;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let stdout = io::stdout();
    let stderr = io::stderr();
    let mut out = stdout.lock();
    let mut err = stderr.lock();
    let mut streams = Streams {
        out: &mut out,
        err: &mut err,
    };
    ExitCode::from(dataviz_tools::run(&args, &mut streams))
}

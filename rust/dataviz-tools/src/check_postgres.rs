use std::io::{Read, stdin};

use dataviz_service_core::database::check_dsn;

use crate::cli::{Failure, Outcome, Parser};

const MAX_DSN_BYTES: u64 = 64 * 1024;

pub fn run(args: &[String]) -> Outcome {
    Parser::new(
        "dataviz-tools check-postgres",
        "Check a PostgreSQL DSN from standard input without connecting.",
        &[],
    )
    .parse(args)?;
    let mut dsn = String::new();
    stdin().take(MAX_DSN_BYTES).read_to_string(&mut dsn)?;
    check_dsn(&dsn).map_err(Failure::new)?;
    Ok(0)
}

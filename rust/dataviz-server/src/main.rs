mod provision;
mod reconcile;

use dataviz_server::{
    local_migrate, monitor, runtime,
    settings::{S3Settings, ServiceSettings},
    web,
    worker::{self, isolated},
};
use dataviz_service_core::{SharedObjects, read_secret};
use dataviz_service_query::S3Objects;
use dataviz_service_store::PostgresStore;
use std::{path::PathBuf, process::ExitCode, sync::Arc};

const USAGE: &str = "Usage: dataviz-server serve [--port PORT] | migrate | provision-tenant --tenant-id ID --name NAME --owner-subject SUBJECT [--owner-issuer ISSUER] [--dry-run] | worker | monitor [--test] | migrate-workbook --source PATH --output DIR [--name NAME] [--page NAME]... [--json]\nProvisioning uses DATAVIZ_ADMIN_DATABASE_URL and DATAVIZ_JWKS_JSON (or their _FILE variants). Supply the Logto user ID and, for multiple issuers, its exact issuer.";

#[derive(Debug, PartialEq)]
enum Command {
    Serve(Option<u16>),
    Migrate,
    Reconcile(reconcile::Request),
    Provision(provision::Request),
    Worker,
    Monitor {
        test: bool,
    },
    MigrateWorkbook {
        source: PathBuf,
        output: PathBuf,
        name: Option<String>,
        pages: Vec<String>,
        json: bool,
    },
    ImportFile {
        folder: PathBuf,
        worker: u32,
    },
    Help,
}

fn parse(args: &[&str]) -> Result<Command, &'static str> {
    match args {
        ["serve"] => Ok(Command::Serve(None)),
        ["serve", "--port", port] => port
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .map(|p| Command::Serve(Some(p)))
            .ok_or("Port must be between 1 and 65535"),
        ["migrate"] => Ok(Command::Migrate),
        ["reconcile-write", args @ ..] => reconcile::parse(args).map(Command::Reconcile),
        ["worker"] => Ok(Command::Worker),
        ["monitor"] => Ok(Command::Monitor { test: false }),
        ["monitor", "--test"] => Ok(Command::Monitor { test: true }),
        [isolated::SUBCOMMAND, folder, worker] => Ok(Command::ImportFile {
            folder: PathBuf::from(folder),
            worker: worker.parse().map_err(|_| USAGE)?,
        }),
        ["--help" | "-h"]
        | [
            "serve" | "worker" | "monitor" | "migrate" | "migrate-workbook" | "provision-tenant",
            "--help" | "-h",
        ] => Ok(Command::Help),
        ["provision-tenant", rest @ ..] => provision::parse(rest).map(Command::Provision),
        ["migrate-workbook", rest @ ..] => {
            let mut source = None;
            let mut output = None;
            let mut name = None;
            let mut pages = Vec::new();
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--source" if i + 1 < rest.len() => {
                        source = Some(PathBuf::from(rest[i + 1]));
                        i += 2;
                    }
                    "--output" if i + 1 < rest.len() => {
                        output = Some(PathBuf::from(rest[i + 1]));
                        i += 2;
                    }
                    "--name" if i + 1 < rest.len() => {
                        name = Some(rest[i + 1].to_owned());
                        i += 2;
                    }
                    "--page" if i + 1 < rest.len() => {
                        pages.push(rest[i + 1].to_owned());
                        i += 2;
                    }
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    _ => return Err(USAGE),
                }
            }
            Ok(Command::MigrateWorkbook {
                source: source.ok_or(USAGE)?,
                output: output.ok_or(USAGE)?,
                name,
                pages,
                json,
            })
        }
        _ => Err(USAGE),
    }
}

fn objects(s3: &S3Settings) -> Result<SharedObjects, String> {
    let backend = S3Objects::new(
        &s3.bucket,
        &s3.endpoint_url,
        &s3.access_key_id,
        &s3.secret_access_key,
        "us-east-1",
        s3.allow_http,
    )
    .map_err(|error| format!("Invalid object storage configuration: {error}"))?;
    Ok(Arc::new(backend))
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn run(command: Command) -> Result<(), String> {
    match command {
        Command::Help | Command::ImportFile { .. } => println!("{USAGE}\n{}", reconcile::USAGE),
        Command::Reconcile(request) => reconcile::run(request).await?,
        Command::Provision(request) => println!("{}", provision::run(request).await?),
        Command::Migrate => {
            let url = read_secret("DATAVIZ_ADMIN_DATABASE_URL")?;
            let store = PostgresStore::new(&url, Default::default())
                .await
                .map_err(|error| format!("Could not initialize migration store: {error}"))?;
            let result = store.migrate().await;
            store.close().await;
            result.map_err(|error| format!("Schema migration failed: {error}"))?;
        }
        Command::Serve(port) => {
            let settings = ServiceSettings::from_environment()?;
            let objects = objects(&settings.s3)?;
            let runtime = runtime::build_runtime(&settings.database_url, objects.clone())
                .await
                .map_err(|error| format!("Could not initialize service runtime: {error}"))?;
            let state = web::build(&settings, runtime, objects)
                .await
                .map_err(|error| format!("Could not initialize API services: {error}"))?;
            let listener = tokio::net::TcpListener::bind((
                std::net::Ipv4Addr::UNSPECIFIED,
                port.unwrap_or(settings.port),
            ))
            .await
            .map_err(|e| format!("Cannot bind API listener: {e}"))?;
            axum::serve(listener, dataviz_service_http::build_router(state))
                .with_graceful_shutdown(wait_for_shutdown_signal())
                .await
                .map_err(|error| format!("HTTP server failed: {error}"))?;
        }
        Command::Worker => {
            dataviz_process_sandbox::protect_credentials()
                .map_err(|error| format!("Could not protect worker credentials: {error}"))?;
            let url = read_secret("DATAVIZ_DATABASE_URL")?;
            let objects = objects(&S3Settings::from_environment()?)?;
            let runtime = runtime::build_runtime(&url, objects.clone())
                .await
                .map_err(|error| format!("Could not initialize worker runtime: {error}"))?;
            let result = worker::run_with_shutdown(
                &url,
                runtime.clone(),
                objects,
                wait_for_shutdown_signal(),
            )
            .await
            .map_err(|error| format!("Worker failed: {error}"));
            runtime.store.close().await;
            result?;
        }
        Command::Monitor { test } => {
            let settings = monitor::MonitorSettings::from_environment()?;
            if test {
                return monitor::send_test(settings).await;
            }
            let url = read_secret("DATAVIZ_DATABASE_URL")?;
            let store = PostgresStore::new(&url, Default::default())
                .await
                .map_err(|error| format!("Could not initialize monitor store: {error}"))?;
            let result = monitor::run(settings, &store, wait_for_shutdown_signal()).await;
            store.close().await;
            result?;
        }
        Command::MigrateWorkbook {
            source,
            output,
            name,
            pages,
            json,
        } => {
            let summary =
                local_migrate::migrate_workbook_pages(&source, &output, name.as_deref(), &pages)
                    .await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "Migrated {} -> {} ({} files)",
                    source.display(),
                    summary["output_dir"].as_str().unwrap_or(""),
                    summary["files_written"].as_u64().unwrap_or(0)
                );
            }
        }
    }
    Ok(())
}

#[tokio::main]
async fn execute(command: Command) -> ExitCode {
    match run(command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let args: Vec<_> = std::env::args().skip(1).collect();
    let command = match parse(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    match command {
        Command::ImportFile { folder, worker } => isolated::child::run(&folder, worker),
        command => execute(command),
    }
}

#[test]
fn commands_are_explicit_and_ports_are_bounded() {
    assert_eq!(
        parse(&["serve", "--port", "8080"]),
        Ok(Command::Serve(Some(8080)))
    );
    assert_eq!(parse(&["migrate", "--help"]), Ok(Command::Help));
    assert!(parse(&[]).is_err());
    assert!(parse(&["migrate", "worker"]).is_err());
    assert_eq!(
        parse(&["monitor", "--test"]),
        Ok(Command::Monitor { test: true })
    );
    for port in ["0", "65536", "abc"] {
        assert!(parse(&["serve", "--port", port]).is_err());
    }
}

#[test]
fn migrate_workbook_collects_repeated_pages_in_order() {
    assert_eq!(
        parse(&[
            "migrate-workbook",
            "--source",
            "book.twbx",
            "--page",
            "Sales",
            "--output",
            "out",
            "--page",
            "Résumé",
            "--json",
        ]),
        Ok(Command::MigrateWorkbook {
            source: PathBuf::from("book.twbx"),
            output: PathBuf::from("out"),
            name: None,
            pages: vec!["Sales".to_owned(), "Résumé".to_owned()],
            json: true,
        })
    );
    assert_eq!(
        parse(&["migrate-workbook", "--source", "a.twb", "--output", "o"]),
        Ok(Command::MigrateWorkbook {
            source: PathBuf::from("a.twb"),
            output: PathBuf::from("o"),
            name: None,
            pages: Vec::new(),
            json: false,
        })
    );
    assert!(
        parse(&[
            "migrate-workbook",
            "--source",
            "a.twb",
            "--output",
            "o",
            "--page"
        ])
        .is_err()
    );
    assert!(USAGE.contains("[--page NAME]..."));
}

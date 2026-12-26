use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use dataviz_service_assistant::{ZaiTransport, build_router, settings_from};
use tokio::net::TcpListener;

const DEFAULT_PORT: u16 = 8766;
const USAGE: &str = "Usage: dataviz-assistant [--port PORT]";

#[derive(Debug, PartialEq)]
enum Command {
    Serve(u16),
    Help,
}

fn parse(arguments: &[&str]) -> Result<Command, &'static str> {
    let port = match arguments {
        [] => return Ok(Command::Serve(DEFAULT_PORT)),
        ["--help" | "-h"] => return Ok(Command::Help),
        ["--port", port] => *port,
        [argument] => argument.strip_prefix("--port=").ok_or(USAGE)?,
        _ => return Err(USAGE),
    };
    port.parse()
        .map(Command::Serve)
        .map_err(|_| "Port must be between 0 and 65535")
}

fn read_dotenv() -> Result<String, String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.env");
    match std::fs::read_to_string(path) {
        Ok(source) => Ok(source),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(_) => Err("Cannot read the project .env file".to_owned()),
    }
}

async fn serve(port: u16) -> Result<(), String> {
    let settings = settings_from(&read_dotenv()?, |name| std::env::var(name).ok())
        .map_err(|error| error.message)?;
    let transport = ZaiTransport::new().map_err(|error| error.message)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|error| format!("Cannot bind assistant listener: {error}"))?;
    let address = listener
        .local_addr()
        .map_err(|error| format!("Cannot read assistant address: {error}"))?;
    tracing::info!(%address, "assistant_listening");
    axum::serve(listener, build_router(settings, Arc::new(transport)))
        .await
        .map_err(|error| format!("Assistant server failed: {error}"))
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::stderr)
        .init();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let outcome = match parse(&arguments) {
        Ok(Command::Help) => {
            println!("{USAGE}");
            Ok(())
        }
        Ok(Command::Serve(port)) => serve(port).await,
        Err(message) => Err(message.to_owned()),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, DEFAULT_PORT, parse};

    #[test]
    fn parses_the_optional_port() {
        assert_eq!(parse(&[]), Ok(Command::Serve(DEFAULT_PORT)));
        assert_eq!(parse(&["--port", "9000"]), Ok(Command::Serve(9000)));
        assert_eq!(parse(&["--port=9001"]), Ok(Command::Serve(9001)));
        assert!(parse(&["--port", "70000"]).is_err());
        assert!(parse(&["--host", "0.0.0.0"]).is_err());
    }
}

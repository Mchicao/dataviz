use dataviz_mcp::{DataVizMcpService, FixtureServer, HttpServerConfig, run_http_server};
use rmcp::ServiceExt;
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = match args.as_slice() {
        [] => "service",
        [flag] if flag == "--service" => "service",
        [flag] if flag == "--fixture" => "fixture",
        [flag] if flag == "--http" => "http",
        _ => {
            eprintln!("Usage: dataviz-mcp [--service | --fixture | --http]");
            return ExitCode::from(2);
        }
    };

    if mode == "fixture" {
        let server = match FixtureServer::load() {
            Ok(server) => server,
            Err(err) => {
                eprintln!("Failed to initialize fixture server: {err}");
                return ExitCode::from(1);
            }
        };
        let running = match server.serve(rmcp::transport::stdio()).await {
            Ok(running) => running,
            Err(err) => {
                eprintln!("Fixture MCP transport error: {err}");
                return ExitCode::from(1);
            }
        };
        if let Err(err) = running.waiting().await {
            eprintln!("Fixture MCP server exited with error: {err}");
            return ExitCode::from(1);
        }
        return ExitCode::SUCCESS;
    }

    if mode == "http" {
        let config = match HttpServerConfig::from_env() {
            Ok(config) => config,
            Err(message) => {
                eprintln!("DATAVIZ_MCP_CONFIGURATION_ERROR: {message}");
                return ExitCode::from(2);
            }
        };
        if let Err(err) = run_http_server(config).await {
            eprintln!("DATAVIZ_MCP_RUNTIME_ERROR: {err}");
            return ExitCode::from(1);
        }
        return ExitCode::SUCCESS;
    }

    let server = match DataVizMcpService::from_env() {
        Ok(server) => server,
        Err(message) => {
            eprintln!("DATAVIZ_MCP_CONFIGURATION_ERROR: {message}");
            return ExitCode::from(2);
        }
    };
    let running = match server.serve(rmcp::transport::stdio()).await {
        Ok(running) => running,
        Err(err) => {
            eprintln!("DATAVIZ_MCP_TRANSPORT_ERROR: {err}");
            return ExitCode::from(1);
        }
    };
    if let Err(err) = running.waiting().await {
        eprintln!("DATAVIZ_MCP_RUNTIME_ERROR: {err}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

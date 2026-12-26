mod stdio_transport;

use dataviz_mcp::{
    DataVizMcpService, FixtureServer, HttpServerConfig, ServiceConfig, ToolsMode, run_http_server,
};
use std::process::ExitCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Transport {
    Service,
    Http,
    Fixture,
}

fn parse_options<'a>(mut args: impl Iterator<Item = &'a str>) -> Option<(Transport, ToolsMode)> {
    let mut transport = None;
    let mut tools = None;
    while let Some(arg) = args.next() {
        let next = match arg {
            "--service" => Transport::Service,
            "--http" => Transport::Http,
            "--fixture" => Transport::Fixture,
            _ if tools.is_none() => {
                let value = match arg {
                    "--tools-mode" | "--tool-profile" => args.next()?,
                    _ => arg
                        .strip_prefix("--tools-mode=")
                        .or_else(|| arg.strip_prefix("--tool-profile="))?,
                };
                tools = Some(match value {
                    "compact" => ToolsMode::Compact,
                    "adaptive" => ToolsMode::Adaptive,
                    "code" => ToolsMode::Code,
                    "full" => ToolsMode::Full,
                    _ => return None,
                });
                continue;
            }
            _ => return None,
        };
        if transport.replace(next).is_some() {
            return None;
        }
    }
    if transport == Some(Transport::Fixture) && tools.is_some() {
        return None;
    }
    Some((
        transport.unwrap_or(Transport::Service),
        tools.unwrap_or_default(),
    ))
}

const HELP: &str = "Usage: dataviz-mcp [--service | --http] [--tools-mode compact|adaptive|code|full] or dataviz-mcp --fixture\nEnvironment:\n  DATAVIZ_MCP_SERVICE_URL\n  DATAVIZ_MCP_OIDC_TOKEN or DATAVIZ_MCP_OIDC_TOKEN_FILE\n  DATAVIZ_MCP_TIMEOUT_MS\n  DATAVIZ_MCP_MAX_UPSTREAM_BYTES\n  DATAVIZ_MCP_HTTP_BIND\n  DATAVIZ_MCP_HTTP_PATH\n  DATAVIZ_MCP_HTTP_ALLOW_NON_LOOPBACK\n  DATAVIZ_MCP_ALLOWED_HOSTS\n  DATAVIZ_MCP_ALLOWED_ORIGINS\n  DATAVIZ_MCP_MAX_HTTP_BODY_BYTES\n  DATAVIZ_MCP_MAX_CONCURRENT_REQUESTS";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() == 1 && matches!(args[0].as_str(), "--help" | "-h") {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let Some((mode, tools_mode)) = parse_options(args.iter().map(String::as_str)) else {
        eprintln!("{HELP}");
        return ExitCode::from(2);
    };

    if mode == Transport::Fixture {
        let server = match FixtureServer::load() {
            Ok(server) => server,
            Err(err) => {
                eprintln!("Failed to initialize fixture server: {err}");
                return ExitCode::from(1);
            }
        };
        return stdio_transport::serve(
            server,
            "Fixture MCP transport error",
            "Fixture MCP server exited with error",
        )
        .await;
    }

    if mode == Transport::Http {
        let mut config = match HttpServerConfig::from_env() {
            Ok(config) => config,
            Err(message) => {
                eprintln!("DATAVIZ_MCP_CONFIGURATION_ERROR: {message}");
                return ExitCode::from(2);
            }
        };
        config.tools_mode = tools_mode;
        if let Err(err) = run_http_server(config).await {
            eprintln!("DATAVIZ_MCP_RUNTIME_ERROR: {err}");
            return ExitCode::from(1);
        }
        return ExitCode::SUCCESS;
    }

    let server = match ServiceConfig::from_env().and_then(|mut config| {
        config.tools_mode = tools_mode;
        DataVizMcpService::from_config(config)
    }) {
        Ok(server) => server,
        Err(message) => {
            eprintln!("DATAVIZ_MCP_CONFIGURATION_ERROR: {message}");
            return ExitCode::from(2);
        }
    };
    stdio_transport::serve(
        server,
        "DATAVIZ_MCP_TRANSPORT_ERROR",
        "DATAVIZ_MCP_RUNTIME_ERROR",
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_profile_is_fixed_at_startup() {
        for (args, transport, profile) in [
            ("", Transport::Service, ToolsMode::Compact),
            ("--http", Transport::Http, ToolsMode::Compact),
            ("--http --tools-mode code", Transport::Http, ToolsMode::Code),
            (
                "--tool-profile=adaptive",
                Transport::Service,
                ToolsMode::Adaptive,
            ),
            (
                "--service --tools-mode=full",
                Transport::Service,
                ToolsMode::Full,
            ),
            (
                "--tools-mode compact --http",
                Transport::Http,
                ToolsMode::Compact,
            ),
            (
                "--tool-profile full --http",
                Transport::Http,
                ToolsMode::Full,
            ),
        ] {
            assert_eq!(
                parse_options(args.split_whitespace()),
                Some((transport, profile))
            );
        }
        for args in [
            "--tools-mode",
            "--tools-mode=",
            "--tools-mode unknown",
            "--tools-mode compact --tool-profile full",
            "--http --service",
            "--fixture --tools-mode full",
        ] {
            assert!(parse_options(args.split_whitespace()).is_none());
        }
    }
}

use std::path::{Path, PathBuf};
use std::time::Duration;

use hyperdb_api::Connection;
use serde_json::json;
use tempfile::TempDir;

use crate::model::PackagedDataError;

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct HyperConfig {
    pub hyperd_path: PathBuf,
}

impl HyperConfig {
    pub fn new(hyperd_path: impl Into<PathBuf>) -> Self {
        Self {
            hyperd_path: hyperd_path.into(),
        }
    }
}

#[cfg(unix)]
mod server {
    use std::path::Path;
    use std::time::Duration;

    use dataviz_process_sandbox::HyperServer;
    use hyperdb_api::{Connection, CreateMode};

    #[derive(Debug)]
    pub struct Server(HyperServer);

    impl Server {
        pub fn start(hyperd: &Path, parameters: &[(&str, &str)]) -> Result<Self, String> {
            HyperServer::start(hyperd, parameters.iter().copied()).map(Self)
        }

        pub fn connect(&self, database: &Path) -> hyperdb_api::Result<Connection> {
            Connection::builder(self.0.endpoint())
                .user("tableau_internal_user")
                .database(database)
                .create_mode(CreateMode::DoNotCreate)
                .build()
        }

        pub fn shutdown(self, patience: Duration) -> Result<(), String> {
            self.0.shutdown(patience)
        }
    }
}

#[cfg(not(unix))]
mod server {
    use std::path::Path;
    use std::time::Duration;

    use hyperdb_api::{Connection, CreateMode, HyperProcess, Parameters};

    #[derive(Debug)]
    pub struct Server(HyperProcess);

    impl Server {
        pub fn start(hyperd: &Path, parameters: &[(&str, &str)]) -> Result<Self, String> {
            let mut settings = Parameters::new();
            for (name, value) in parameters {
                settings.set(*name, *value);
            }
            HyperProcess::new(Some(hyperd), Some(&settings))
                .map(Self)
                .map_err(|error| error.to_string())
        }

        pub fn connect(&self, database: &Path) -> hyperdb_api::Result<Connection> {
            Connection::new(&self.0, database, CreateMode::DoNotCreate)
        }

        pub fn shutdown(self, patience: Duration) -> Result<(), String> {
            self.0
                .shutdown_timeout(patience)
                .map_err(|error| error.to_string())
        }
    }
}

#[derive(Debug)]
pub struct HyperSession {
    server: Option<server::Server>,
    _config_dir: TempDir,
}

impl HyperSession {
    pub fn start(config: &HyperConfig) -> Result<Self, PackagedDataError> {
        let config_dir = TempDir::new().map_err(|err| {
            PackagedDataError::new(format!("Failed to create hyper config directory: {err}"))
        })?;
        let config_path = config_dir.path().join("hyperd.json");
        let config_json = serde_json::to_vec(&json!({
            "log_config": "",
            "enable_cdp_usage_data": 0
        }))
        .map_err(|err| PackagedDataError::new(format!("Failed to encode hyper config: {err}")))?;
        std::fs::write(&config_path, config_json).map_err(|err| {
            PackagedDataError::new(format!("Failed to write hyper config: {err}"))
        })?;

        let config_path = config_path.to_string_lossy();
        let parameters = [
            ("no_default_parameters", ""),
            ("init_user", "tableau_internal_user"),
            ("language", "en_US"),
            ("date_style", "MDY"),
            ("date_style_lenient", "false"),
            ("no_password", ""),
            ("skip_license", ""),
            ("default_database_version", "3"),
            ("enable_cdp_usage_data", "0"),
            ("soft_concurrent_query_thread_limit", "1"),
            ("config", &*config_path),
        ];
        let server = server::Server::start(&config.hyperd_path, &parameters).map_err(|err| {
            PackagedDataError::new(format!("Failed to start Hyper process: {err}"))
        })?;

        Ok(Self {
            server: Some(server),
            _config_dir: config_dir,
        })
    }

    pub(crate) fn connect(&self, database: &Path) -> Result<Connection, PackagedDataError> {
        self.server
            .as_ref()
            .ok_or_else(|| PackagedDataError::new("Hyper process has already been shut down"))?
            .connect(database)
            .map_err(|err| {
                PackagedDataError::hyper_engine(format!("Failed to open Hyper extract: {err}"))
            })
    }

    pub fn shutdown(mut self) -> Result<(), PackagedDataError> {
        if let Some(server) = self.server.take() {
            server.shutdown(SHUTDOWN_TIMEOUT).map_err(|err| {
                PackagedDataError::new(format!("Failed to stop Hyper process: {err}"))
            })?;
        }
        Ok(())
    }
}

impl Drop for HyperSession {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            let _ = server.shutdown(SHUTDOWN_TIMEOUT);
        }
    }
}

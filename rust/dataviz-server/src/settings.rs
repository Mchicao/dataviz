use std::fmt;
use std::path::PathBuf;

use dataviz_service_core::read_secret;
use serde_json::{Map, Value};

pub struct S3Settings {
    pub endpoint_url: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub allow_http: bool,
}

pub struct MotionSettings {
    pub root: PathBuf,
    pub font_file: PathBuf,
    pub font_family: String,
    pub cargo_lock: PathBuf,
}

pub struct ServiceSettings {
    pub database_url: String,
    pub jwks_by_issuer: Map<String, Value>,
    pub audiences: Vec<String>,
    pub worker_tenants: Option<Vec<String>>,
    pub cors_origins: Vec<String>,
    pub allowed_hosts: Vec<String>,
    pub s3: S3Settings,
    pub port: u16,
    pub workspace_accept_url: Option<String>,
    pub motion: Option<MotionSettings>,
}

type Variable<'a> = &'a dyn Fn(&str) -> Option<String>;
type Secret<'a> = &'a dyn Fn(&str) -> Result<String, String>;

impl fmt::Debug for ServiceSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServiceSettings")
            .field("audiences", &self.audiences)
            .field("cors_origins", &self.cors_origins)
            .field("allowed_hosts", &self.allowed_hosts)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl S3Settings {
    pub fn from_environment() -> Result<Self, String> {
        Self::from_lookup(&|name| std::env::var(name).ok(), &read_secret)
    }

    fn from_lookup(variable: Variable<'_>, secret: Secret<'_>) -> Result<Self, String> {
        Ok(Self {
            endpoint_url: secret("DATAVIZ_S3_ENDPOINT_URL")?,
            bucket: secret("DATAVIZ_S3_BUCKET")?,
            access_key_id: secret("DATAVIZ_S3_ACCESS_KEY_ID")?,
            secret_access_key: secret("DATAVIZ_S3_SECRET_ACCESS_KEY")?,
            allow_http: variable("DATAVIZ_S3_ALLOW_HTTP")
                .is_some_and(|raw| raw.to_lowercase() == "true"),
        })
    }
}

impl MotionSettings {
    fn from_lookup(variable: Variable<'_>) -> Result<Option<Self>, String> {
        let path = |name: &str| {
            variable(name)
                .map(|raw| raw.trim().to_owned())
                .filter(|raw| !raw.is_empty())
                .map(PathBuf::from)
        };
        match (
            path("DATAVIZ_MOTION_ROOT"),
            path("DATAVIZ_MOTION_FONT_FILE"),
            path("DATAVIZ_MOTION_CARGO_LOCK"),
        ) {
            (None, None, None) => Ok(None),
            (Some(root), Some(font_file), Some(cargo_lock)) => Ok(Some(Self {
                root,
                font_file,
                font_family: variable("DATAVIZ_MOTION_FONT_FAMILY")
                    .unwrap_or_else(|| "Inter".to_owned()),
                cargo_lock,
            })),
            _ => Err("Motion requiere root, font_file y Cargo.lock juntos.".to_owned()),
        }
    }
}

impl ServiceSettings {
    pub fn from_environment() -> Result<Self, String> {
        Self::from_lookup(&|name| std::env::var(name).ok(), &read_secret)
    }

    pub fn from_lookup(variable: Variable<'_>, secret: Secret<'_>) -> Result<Self, String> {
        let database_url = secret("DATAVIZ_DATABASE_URL")?;
        let jwks = dataviz_service_http::parse_issuer_keys(secret("DATAVIZ_JWKS_JSON")?.as_bytes())
            .map_err(|_| "DATAVIZ_JWKS_JSON must be valid JSON")?;
        let jwks_by_issuer = match jwks {
            Value::Object(issuers) if !issuers.is_empty() => issuers,
            _ => return Err("DATAVIZ_JWKS_JSON must map issuers to JWKS documents".to_owned()),
        };
        let audiences = explicit_csv(secret, "DATAVIZ_OIDC_AUDIENCES")?;
        let cors_origins = explicit_csv(secret, "DATAVIZ_CORS_ORIGINS")?;
        let allowed_hosts = explicit_csv(secret, "DATAVIZ_ALLOWED_HOSTS")?;
        let s3 = S3Settings::from_lookup(variable, secret)?;
        let port = match variable("PORT") {
            None => 8000,
            Some(raw) => raw
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|port| *port > 0)
                .ok_or("PORT must be between 1 and 65535")?,
        };
        Ok(Self {
            database_url,
            jwks_by_issuer,
            audiences,
            worker_tenants: variable("DATAVIZ_WORKER_TENANTS")
                .as_deref()
                .map(dataviz_service_migration::settings::worker_tenants)
                .transpose()?
                .flatten(),
            cors_origins,
            allowed_hosts,
            s3,
            port,
            workspace_accept_url: variable("DATAVIZ_WORKSPACE_ACCEPT_URL")
                .map(|raw| raw.trim().to_owned())
                .filter(|raw| !raw.is_empty()),
            motion: MotionSettings::from_lookup(variable)?,
        })
    }
}

fn explicit_csv(secret: Secret<'_>, name: &str) -> Result<Vec<String>, String> {
    let values: Vec<String> = secret(name)?
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect();
    if values.is_empty() || values.iter().any(|value| value == "*") {
        return Err(format!("{name} must contain explicit values"));
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn load(changes: &[(&str, &str)]) -> Result<ServiceSettings, String> {
        let mut values: BTreeMap<&str, &str> = BTreeMap::from([
            ("DATAVIZ_DATABASE_URL", "postgresql://runtime@db/app"),
            (
                "DATAVIZ_JWKS_JSON",
                r#"{"https://issuer.test": {"keys": []}}"#,
            ),
            ("DATAVIZ_OIDC_AUDIENCES", "dataviz, other"),
            ("DATAVIZ_CORS_ORIGINS", "https://app.test"),
            ("DATAVIZ_ALLOWED_HOSTS", "api.test"),
            ("DATAVIZ_S3_ENDPOINT_URL", "https://s3.test"),
            ("DATAVIZ_S3_BUCKET", "bucket"),
            ("DATAVIZ_S3_ACCESS_KEY_ID", "synthetic"),
            ("DATAVIZ_S3_SECRET_ACCESS_KEY", "synthetic"),
        ]);
        values.extend(changes.iter().copied());
        let variable = |name: &str| values.get(name).map(|value| (*value).to_owned());
        ServiceSettings::from_lookup(&variable, &|name| {
            variable(name).ok_or_else(|| format!("Set exactly one of {name} or {name}_FILE"))
        })
    }

    #[test]
    fn optional_worker_tenants_follow_worker_validation() {
        assert_eq!(load(&[]).unwrap().worker_tenants, None);
        let key = "DATAVIZ_WORKER_TENANTS";
        assert_eq!(
            load(&[(key, " a, b ,a ")]).unwrap().worker_tenants.unwrap(),
            ["a", "b"]
        );
        assert_eq!(load(&[(key, "*")]).unwrap().worker_tenants, None);
        for value in ["", " , ", "a,*"] {
            assert!(load(&[(key, value)]).is_err());
        }
    }

    #[test]
    fn defaults_match_the_python_service() {
        let settings = load(&[]).unwrap();
        assert_eq!(settings.port, 8000);
        assert_eq!(settings.audiences, ["dataviz", "other"]);
        assert!(!settings.s3.allow_http);
        assert!(settings.motion.is_none() && settings.workspace_accept_url.is_none());
    }

    #[test]
    fn duplicate_issuer_or_policy_fields_are_not_last_write_wins() {
        for document in [
            r#"{"a":{"keys":[]},"a":{"keys":[]}}"#,
            r#"{"a":{"tenant_ids":["one"],"tenant_ids":["two"]}}"#,
        ] {
            assert!(load(&[("DATAVIZ_JWKS_JSON", document)]).is_err());
        }
    }

    #[test]
    fn unsafe_or_partial_values_are_rejected() {
        for (name, value, message) in [
            (
                "DATAVIZ_CORS_ORIGINS",
                "*",
                "DATAVIZ_CORS_ORIGINS must contain explicit values",
            ),
            (
                "DATAVIZ_JWKS_JSON",
                "{",
                "DATAVIZ_JWKS_JSON must be valid JSON",
            ),
            (
                "DATAVIZ_JWKS_JSON",
                "{}",
                "DATAVIZ_JWKS_JSON must map issuers to JWKS documents",
            ),
            ("PORT", "70000", "PORT must be between 1 and 65535"),
            (
                "DATAVIZ_MOTION_ROOT",
                "/motion",
                "Motion requiere root, font_file y Cargo.lock juntos.",
            ),
        ] {
            assert_eq!(load(&[(name, value)]).unwrap_err(), message);
        }
    }
}

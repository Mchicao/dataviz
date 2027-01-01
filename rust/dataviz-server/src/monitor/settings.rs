use std::fmt;

use reqwest::Url;

const DEFAULT_STALL_MINUTES: u32 = 15;

#[derive(Debug, Clone)]
pub struct Target {
    pub name: String,
    pub url: Url,
    pub any_answer: bool,
}

#[derive(Clone)]
pub struct Email {
    pub server: String,
    pub user: Option<String>,
    pub password: Option<String>,
    pub from: String,
    pub to: Vec<String>,
}

pub struct MonitorSettings {
    pub targets: Vec<Target>,
    pub tenants: Option<Vec<String>>,
    pub stall_seconds: f64,
    pub webhook: Option<Url>,
    pub email: Option<Email>,
}

type Variable<'a> = &'a dyn Fn(&str) -> Option<String>;
type Secret<'a> = &'a dyn Fn(&str) -> Result<String, String>;

impl fmt::Debug for MonitorSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MonitorSettings")
            .field("targets", &self.targets)
            .field("stall_seconds", &self.stall_seconds)
            .field("webhook", &self.webhook.is_some())
            .field("email", &self.email.is_some())
            .finish_non_exhaustive()
    }
}

fn targets(raw: &str) -> Result<Vec<Target>, String> {
    raw.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let (name, url) = entry
                .split_once('=')
                .ok_or("DATAVIZ_MONITOR_TARGETS must list NAME=URL entries")?;
            let (name, any_answer) = match name.strip_suffix(":any") {
                Some(name) => (name, true),
                None => (name, false),
            };
            let url = Url::parse(url)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https"))
                .ok_or("DATAVIZ_MONITOR_TARGETS must use http or https URLs")?;
            if name.is_empty() {
                return Err("DATAVIZ_MONITOR_TARGETS must name every URL".to_owned());
            }
            Ok(Target {
                name: name.to_owned(),
                url,
                any_answer,
            })
        })
        .collect()
}

fn address(raw: &str, name: &str) -> Result<String, String> {
    let raw = raw.trim();
    let valid = raw
        .split_once('@')
        .is_some_and(|(user, host)| !user.is_empty() && !host.is_empty() && !host.contains('@'))
        && raw
            .chars()
            .all(|c| c.is_ascii_graphic() && !matches!(c, '<' | '>' | '"' | ',' | ';' | '\\'));
    valid
        .then(|| raw.to_owned())
        .ok_or_else(|| format!("{name} must contain plain email addresses"))
}

impl MonitorSettings {
    pub fn from_environment() -> Result<Self, String> {
        Self::from_lookup(
            &|name| std::env::var(name).ok(),
            &dataviz_service_core::read_secret,
        )
    }

    fn from_lookup(variable: Variable<'_>, secret: Secret<'_>) -> Result<Self, String> {
        let optional = |name: &str| {
            variable(name)
                .map(|raw| raw.trim().to_owned())
                .filter(|raw| !raw.is_empty())
        };
        let optional_secret = |name: &str| {
            (optional(name).is_some() || optional(&format!("{name}_FILE")).is_some())
                .then(|| secret(name))
                .transpose()
        };
        let stall_minutes = match optional("DATAVIZ_MONITOR_STALL_MINUTES") {
            None => DEFAULT_STALL_MINUTES,
            Some(raw) => raw
                .parse()
                .ok()
                .filter(|minutes| (1..=1440).contains(minutes))
                .ok_or("DATAVIZ_MONITOR_STALL_MINUTES must be between 1 and 1440")?,
        };
        let webhook = optional_secret("DATAVIZ_ALERT_WEBHOOK_URL")?
            .map(|raw| {
                Url::parse(&raw)
                    .ok()
                    .filter(|url| url.scheme() == "https")
                    .ok_or("DATAVIZ_ALERT_WEBHOOK_URL must be an https URL")
            })
            .transpose()?;
        Ok(Self {
            targets: targets(&variable("DATAVIZ_MONITOR_TARGETS").unwrap_or_default())?,
            tenants: dataviz_service_migration::settings::worker_tenants(
                &variable("DATAVIZ_WORKER_TENANTS").unwrap_or_default(),
            )?,
            stall_seconds: f64::from(stall_minutes) * 60.0,
            webhook,
            email: email(&optional, &optional_secret)?,
        })
    }
}

fn email(
    optional: &dyn Fn(&str) -> Option<String>,
    secret: &dyn Fn(&str) -> Result<Option<String>, String>,
) -> Result<Option<Email>, String> {
    let Some(to) = optional("DATAVIZ_ALERT_EMAIL_TO") else {
        return Ok(None);
    };
    let server = optional("DATAVIZ_ALERT_SMTP_URL")
        .filter(|raw| {
            Url::parse(raw).is_ok_and(|url| {
                matches!(url.scheme(), "smtp" | "smtps")
                    && url.host_str().is_some_and(|host| !host.is_empty())
                    && url.username().is_empty()
                    && url.password().is_none()
            })
        })
        .ok_or("DATAVIZ_ALERT_SMTP_URL must look like smtps://HOST:465 or smtp://HOST:587, without the user or password")?;
    let from =
        optional("DATAVIZ_ALERT_EMAIL_FROM").ok_or("Email alerts need DATAVIZ_ALERT_EMAIL_FROM")?;
    let user = optional("DATAVIZ_ALERT_SMTP_USER");
    let password = secret("DATAVIZ_ALERT_SMTP_PASSWORD")?;
    if user.is_some() != password.is_some() {
        return Err(
            "Set DATAVIZ_ALERT_SMTP_USER and DATAVIZ_ALERT_SMTP_PASSWORD together".to_owned(),
        );
    }
    if user.as_deref().is_some_and(|user| user.contains(':'))
        || [&user, &password]
            .into_iter()
            .flatten()
            .any(|value| value.chars().any(char::is_control))
    {
        return Err("The SMTP user or password contains unsupported characters".to_owned());
    }
    Ok(Some(Email {
        server,
        user,
        password,
        from: address(&from, "DATAVIZ_ALERT_EMAIL_FROM")?,
        to: to
            .split(',')
            .map(|to| address(to, "DATAVIZ_ALERT_EMAIL_TO"))
            .collect::<Result<_, _>>()?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMAIL: [(&str, &str); 5] = [
        ("DATAVIZ_ALERT_EMAIL_TO", "a@example.test, b@example.test"),
        ("DATAVIZ_ALERT_EMAIL_FROM", "dataviz@example.test"),
        ("DATAVIZ_ALERT_SMTP_URL", "smtp://mail.example.test:587"),
        ("DATAVIZ_ALERT_SMTP_USER", "synthetic"),
        ("DATAVIZ_ALERT_SMTP_PASSWORD", "synthetic-password"),
    ];

    fn load(changes: &[(&str, &str)]) -> Result<MonitorSettings, String> {
        let variable = |name: &str| {
            changes
                .iter()
                .rev()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
                .or_else(|| (name == "DATAVIZ_WORKER_TENANTS").then(|| "tenant".to_owned()))
        };
        MonitorSettings::from_lookup(&variable, &|name| variable(name).ok_or("unset".to_owned()))
    }

    #[test]
    fn empty_compose_variables_leave_the_channels_off() {
        let settings = load(&[
            ("DATAVIZ_ALERT_WEBHOOK_URL", ""),
            ("DATAVIZ_ALERT_EMAIL_TO", ""),
            ("DATAVIZ_MONITOR_STALL_MINUTES", ""),
        ])
        .unwrap();
        assert!(settings.webhook.is_none() && settings.email.is_none());
        assert_eq!(settings.stall_seconds, 900.0);
    }

    #[test]
    fn targets_keep_their_names_and_the_answer_they_need() {
        let settings = load(&[(
            "DATAVIZ_MONITOR_TARGETS",
            "api=http://api:8000/readyz, mcp:any=http://api:8787/mcp?a=b",
        )])
        .unwrap();
        let found: Vec<_> = settings
            .targets
            .iter()
            .map(|t| (t.name.as_str(), t.url.as_str(), t.any_answer))
            .collect();
        assert_eq!(
            found,
            [
                ("api", "http://api:8000/readyz", false),
                ("mcp", "http://api:8787/mcp?a=b", true),
            ]
        );
        for invalid in ["api", "=http://api", "api=ftp://api", "api=nothing"] {
            assert!(load(&[("DATAVIZ_MONITOR_TARGETS", invalid)]).is_err());
        }
    }

    #[test]
    fn incomplete_or_unsafe_channels_are_refused_without_showing_secrets() {
        assert_eq!(load(&EMAIL).unwrap().email.unwrap().to.len(), 2);
        for change in [
            ("DATAVIZ_ALERT_EMAIL_FROM", ""),
            (
                "DATAVIZ_ALERT_EMAIL_TO",
                "a@example.test\r\nBcc: x@example.test",
            ),
            ("DATAVIZ_ALERT_SMTP_URL", "http://mail.example.test"),
            ("DATAVIZ_ALERT_SMTP_URL", "smtp://u:p@mail.example.test"),
            ("DATAVIZ_ALERT_SMTP_USER", ""),
            ("DATAVIZ_ALERT_SMTP_PASSWORD", ""),
            ("DATAVIZ_ALERT_SMTP_PASSWORD", "one\ntwo"),
            ("DATAVIZ_ALERT_WEBHOOK_URL", "http://hooks.example.test/key"),
            ("DATAVIZ_MONITOR_STALL_MINUTES", "0"),
        ] {
            let mut values = EMAIL.to_vec();
            values.push(change);
            let error = load(&values).unwrap_err();
            assert!(
                !error.contains("synthetic") && !error.contains("key"),
                "{error}"
            );
        }
    }
}

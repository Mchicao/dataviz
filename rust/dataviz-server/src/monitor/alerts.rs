use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use reqwest::{Client, Url};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use super::settings::Email;

const FAILURES_BEFORE_ALERT: u32 = 3;
const REMINDER_HOURS: i64 = 6;
const MAX_PENDING: usize = 50;
const CURL_TIMEOUT: Duration = Duration::from_secs(40);

pub struct Check {
    pub service: String,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Status {
    Down,
    StillDown,
    Recovered,
    Test,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub service: String,
    pub status: Status,
    pub since: DateTime<Utc>,
    pub detail: String,
}

impl Event {
    fn status(&self) -> &'static str {
        match self.status {
            Status::Down => "down",
            Status::StillDown => "still_down",
            Status::Recovered => "recovered",
            Status::Test => "test",
        }
    }

    fn line(&self) -> String {
        let since = self.since.format("%Y-%m-%d %H:%M UTC");
        match self.status {
            Status::Down => format!("PROBLEM: {} since {since}. {}", self.service, self.detail),
            Status::StillDown => format!(
                "STILL FAILING: {} since {since}. {}",
                self.service, self.detail
            ),
            Status::Recovered => format!(
                "RECOVERED: {} works again. It had failed since {since}.",
                self.service
            ),
            Status::Test => "TEST: DataVIZ alerts reach this channel.".to_owned(),
        }
    }
}

struct Failing {
    since: DateTime<Utc>,
    count: u32,
    alerted_at: Option<DateTime<Utc>>,
}

#[derive(Default)]
pub struct Health {
    failing: BTreeMap<String, Failing>,
}

impl Health {
    pub fn observe(&mut self, checks: Vec<Check>, now: DateTime<Utc>) -> Vec<Event> {
        let mut events = Vec::new();
        for Check { service, problem } in checks {
            let Some(detail) = problem else {
                if let Some(failing) = self.failing.remove(&service)
                    && failing.alerted_at.is_some()
                {
                    tracing::info!(service, "monitored_service_recovered");
                    events.push(Event {
                        service,
                        status: Status::Recovered,
                        since: failing.since,
                        detail: String::new(),
                    });
                }
                continue;
            };
            let failing = self.failing.entry(service.clone()).or_insert(Failing {
                since: now,
                count: 0,
                alerted_at: None,
            });
            failing.count = failing.count.saturating_add(1);
            let status = match failing.alerted_at {
                None if failing.count >= FAILURES_BEFORE_ALERT => Status::Down,
                Some(at) if now - at >= TimeDelta::hours(REMINDER_HOURS) => Status::StillDown,
                _ => continue,
            };
            failing.alerted_at = Some(now);
            tracing::error!(service, detail, "monitored_service_failing");
            events.push(Event {
                service,
                status,
                since: failing.since,
                detail,
            });
        }
        events
    }
}

enum Destination {
    Webhook(Client, Url),
    Email(Email),
}

impl Destination {
    fn name(&self) -> &'static str {
        match self {
            Self::Webhook(..) => "webhook",
            Self::Email(_) => "email",
        }
    }

    async fn send(&self, events: &[Event]) -> Result<(), String> {
        match self {
            Self::Webhook(client, url) => post(client, url, events).await,
            Self::Email(email) => mail(email, events).await,
        }
    }
}

struct Channel {
    destination: Destination,
    pending: Vec<Event>,
}

impl Channel {
    async fn deliver(&mut self, events: &[Event]) {
        self.pending.extend_from_slice(events);
        if self.pending.is_empty() {
            return;
        }
        match self.destination.send(&self.pending).await {
            Ok(()) => self.pending.clear(),
            Err(reason) => {
                let excess = self.pending.len().saturating_sub(MAX_PENDING);
                self.pending.drain(..excess);
                tracing::error!(
                    channel = self.destination.name(),
                    reason,
                    "alert_delivery_failed"
                );
            }
        }
    }
}

pub struct Channels(Vec<Channel>);

impl Channels {
    pub fn new(client: Client, webhook: Option<Url>, email: Option<Email>) -> Self {
        let webhook = webhook.map(|url| Destination::Webhook(client, url));
        Self(
            webhook
                .into_iter()
                .chain(email.map(Destination::Email))
                .map(|destination| Channel {
                    destination,
                    pending: Vec::new(),
                })
                .collect(),
        )
    }

    pub async fn deliver(&mut self, events: Vec<Event>) {
        futures_util::future::join_all(self.0.iter_mut().map(|channel| channel.deliver(&events)))
            .await;
    }

    pub async fn test(&self) -> Result<(), String> {
        let event = [Event {
            service: "monitor".to_owned(),
            status: Status::Test,
            since: Utc::now(),
            detail: String::new(),
        }];
        let mut failures = Vec::new();
        for channel in &self.0 {
            let name = channel.destination.name();
            match channel.destination.send(&event).await {
                Ok(()) => println!("{name}: sent"),
                Err(reason) => failures.push(format!("{name}: {reason}")),
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("\n"))
        }
    }
}

fn text(events: &[Event]) -> String {
    events
        .iter()
        .map(Event::line)
        .collect::<Vec<_>>()
        .join("\n")
}

async fn post(client: &Client, url: &Url, events: &[Event]) -> Result<(), String> {
    let details: Vec<_> = events
        .iter()
        .map(|event| {
            json!({
                "service": event.service,
                "status": event.status(),
                "since": event.since.to_rfc3339(),
                "detail": event.detail,
            })
        })
        .collect();
    let body = json!({"text": text(events), "events": details}).to_string();
    let response = client
        .post(url.clone())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                "the webhook did not answer in time".to_owned()
            } else {
                "the webhook could not be reached".to_owned()
            }
        })?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!(
            "the webhook answered with HTTP {}",
            response.status().as_u16()
        ))
    }
}

fn message(email: &Email, events: &[Event], now: DateTime<Utc>) -> String {
    let mut services: Vec<_> = events.iter().map(|event| event.service.as_str()).collect();
    services.sort_unstable();
    services.dedup();
    let subject = if events.iter().all(|event| event.status == Status::Recovered) {
        "recovered"
    } else if events.iter().all(|event| event.status == Status::Test) {
        "test"
    } else {
        "problem"
    };
    format!(
        "From: DataVIZ <{}>\r\nTo: {}\r\nSubject: [DataVIZ] {subject}: {}\r\nDate: {}\r\nMessage-ID: <{}@dataviz.invalid>\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{}\r\n",
        email.from,
        email.to.join(", "),
        services.join(", "),
        now.to_rfc2822(),
        uuid::Uuid::new_v4(),
        text(events).replace('\n', "\r\n"),
    )
}

fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn curl_config(email: &Email, upload: &str) -> String {
    let mut lines = vec![
        "silent".to_owned(),
        "ssl-reqd".to_owned(),
        "max-time = 30".to_owned(),
        format!("url = {}", quoted(&email.server)),
        format!("mail-from = {}", quoted(&email.from)),
        format!("upload-file = {}", quoted(upload)),
    ];
    lines.extend(
        email
            .to
            .iter()
            .map(|to| format!("mail-rcpt = {}", quoted(to))),
    );
    if let (Some(user), Some(password)) = (&email.user, &email.password) {
        lines.push(format!("user = {}", quoted(&format!("{user}:{password}"))));
    }
    lines.join("\n") + "\n"
}

async fn mail(email: &Email, events: &[Event]) -> Result<(), String> {
    let prepared = "the message could not be prepared";
    let file = tempfile::NamedTempFile::new().map_err(|_| prepared)?;
    tokio::fs::write(file.path(), message(email, events, Utc::now()))
        .await
        .map_err(|_| prepared)?;
    let upload = file.path().to_str().ok_or(prepared)?;
    let mut curl = Command::new("curl")
        .args(["--disable", "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "curl is not available")?;
    let mut input = curl.stdin.take().ok_or("curl is not available")?;
    let send = async {
        input
            .write_all(curl_config(email, upload).as_bytes())
            .await
            .map_err(|_| "curl did not accept the message".to_owned())?;
        drop(input);
        let status = curl
            .wait()
            .await
            .map_err(|_| "curl did not finish".to_owned())?;
        match status.code() {
            Some(0) => Ok(()),
            Some(6 | 7 | 28) => Err("the mail server could not be reached".to_owned()),
            Some(35 | 60 | 64) => {
                Err("the mail server did not offer a trusted encrypted connection".to_owned())
            }
            Some(55) => Err("the mail server refused the sender or a recipient".to_owned()),
            Some(67) => Err("the mail server refused the user or password".to_owned()),
            code => Err(format!("curl failed with code {code:?}")),
        }
    };
    tokio::time::timeout(CURL_TIMEOUT, send)
        .await
        .map_err(|_| "the mail server did not answer in time".to_owned())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Bytes, http::StatusCode, routing::post as route};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    fn check(service: &str, up: bool) -> Check {
        Check {
            service: service.to_owned(),
            problem: (!up).then(|| "It cannot be reached.".to_owned()),
        }
    }

    fn statuses(events: &[Event]) -> Vec<(&str, Status)> {
        events
            .iter()
            .map(|event| (event.service.as_str(), event.status))
            .collect()
    }

    fn email() -> Email {
        Email {
            server: "smtps://mail.example.test:465".to_owned(),
            user: Some("synthetic".to_owned()),
            password: Some("a\"b\\c".to_owned()),
            from: "dataviz@example.test".to_owned(),
            to: vec!["a@example.test".to_owned(), "b@example.test".to_owned()],
        }
    }

    #[test]
    fn a_lasting_failure_alerts_once_reminds_and_reports_recovery() {
        let start = Utc::now();
        let minute = |n: i64| start + TimeDelta::minutes(n);
        let mut health = Health::default();
        for n in 0..2 {
            assert!(
                health
                    .observe(vec![check("api", false)], minute(n))
                    .is_empty()
            );
        }
        let down = health.observe(vec![check("api", false), check("web", true)], minute(2));
        assert_eq!(statuses(&down), [("api", Status::Down)]);
        assert_eq!(down[0].since, start);
        assert!(
            health
                .observe(vec![check("api", false)], minute(3))
                .is_empty()
        );
        let later = health.observe(vec![check("api", false)], minute(2 + 6 * 60));
        assert_eq!(statuses(&later), [("api", Status::StillDown)]);
        let back = health.observe(vec![check("api", true)], minute(400));
        assert_eq!(statuses(&back), [("api", Status::Recovered)]);
        assert!(
            health
                .observe(vec![check("api", true)], minute(401))
                .is_empty()
        );
    }

    #[test]
    fn short_failures_are_not_reported_and_unchecked_services_keep_their_state() {
        let now = Utc::now();
        let mut health = Health::default();
        for up in [false, false, true, false, false] {
            assert!(health.observe(vec![check("api", up)], now).is_empty());
        }
        assert!(health.observe(Vec::new(), now).is_empty());
        assert_eq!(
            statuses(&health.observe(vec![check("api", false)], now)),
            [("api", Status::Down)]
        );
    }

    #[test]
    fn the_mail_password_is_escaped_and_encryption_is_required() {
        let config = curl_config(&email(), "/tmp/message");
        assert!(config.contains("user = \"synthetic:a\\\"b\\\\c\"\n"));
        assert!(config.contains("ssl-reqd\n"));
        assert_eq!(config.matches("mail-rcpt").count(), 2);
        let mut health = Health::default();
        let events: Vec<_> = (0..3)
            .flat_map(|_| health.observe(vec![check("worker", false)], Utc::now()))
            .collect();
        let message = message(&email(), &events, Utc::now());
        assert!(message.contains("Subject: [DataVIZ] problem: worker\r\n"));
        assert!(message.contains("\r\n\r\nPROBLEM: worker since "));
        assert!(!message.contains("synthetic"));
    }

    #[tokio::test]
    async fn an_alert_the_webhook_missed_is_sent_again() {
        let failing = Arc::new(AtomicBool::new(true));
        let received = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let (fail, seen) = (failing.clone(), received.clone());
        let app = Router::new().route(
            "/hook",
            route(move |body: Bytes| async move {
                if fail.load(Ordering::SeqCst) {
                    return StatusCode::BAD_GATEWAY;
                }
                seen.lock()
                    .unwrap()
                    .push(serde_json::from_slice(&body).unwrap());
                StatusCode::OK
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let mut channels = Channels::new(Client::new(), Some(url.parse().unwrap()), None);
        let down = Event {
            service: "api".to_owned(),
            status: Status::Down,
            since: Utc::now(),
            detail: "It cannot be reached.".to_owned(),
        };
        channels.deliver(vec![down]).await;
        assert!(received.lock().unwrap().is_empty());
        failing.store(false, Ordering::SeqCst);
        channels.deliver(Vec::new()).await;
        channels.deliver(Vec::new()).await;
        let received = received.lock().unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0]["events"][0]["status"], "down");
        assert!(received[0]["text"].as_str().unwrap().contains("api"));
    }
}

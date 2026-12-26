use std::fmt;
use std::future::poll_fn;
use std::time::Duration;

use async_trait::async_trait;
use dataviz_pycompat::{is_printable, strip};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TryRecvError;
use tokio::task::JoinHandle;
use tokio_postgres::tls::{MakeTlsConnect, TlsConnect};
use tokio_postgres::{AsyncMessage, Client, Config, Socket};

pub const JOB_NOTIFY_CHANNEL: &str = "dataviz_jobs";
const APPLICATION_NAME: &str = "dataviz-worker-listener";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PAYLOAD_BYTES: usize = 8000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenerError {
    Unreachable,
    Disconnected,
}

impl fmt::Display for ListenerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unreachable => "unreachable",
            Self::Disconnected => "disconnected",
        })
    }
}

impl std::error::Error for ListenerError {}

#[async_trait]
pub trait JobNotificationListener: Send {
    async fn wait(&mut self, timeout_seconds: f64) -> Result<Vec<String>, ListenerError>;
    async fn close(&mut self);
}

#[async_trait]
pub trait JobListenerFactory: Send + Sync {
    async fn connect(&self) -> Result<Box<dyn JobNotificationListener>, ListenerError>;
}

pub struct PostgresJobListener {
    client: Option<Client>,
    driver: JoinHandle<()>,
    payloads: mpsc::UnboundedReceiver<String>,
}

impl PostgresJobListener {
    pub async fn connect<T>(config: &Config, tls: T) -> Result<Self, ListenerError>
    where
        T: MakeTlsConnect<Socket> + Send + Sync,
        T::Stream: Send + Sync + 'static,
        T::TlsConnect: Send + Sync,
        <T::TlsConnect as TlsConnect<Socket>>::Future: Send,
    {
        let mut config = config.clone();
        config
            .application_name(APPLICATION_NAME)
            .connect_timeout(CONNECT_TIMEOUT)
            .keepalives(true)
            .keepalives_idle(Duration::from_secs(30))
            .keepalives_interval(Duration::from_secs(10))
            .keepalives_retries(3);
        let (client, mut connection) = tokio::time::timeout(CONNECT_TIMEOUT, config.connect(tls))
            .await
            .map_err(|_| ListenerError::Unreachable)?
            .map_err(|_| ListenerError::Unreachable)?;
        let (sender, payloads) = mpsc::unbounded_channel();
        let driver = tokio::spawn(async move {
            while let Some(Ok(message)) = poll_fn(|context| connection.poll_message(context)).await
            {
                if let AsyncMessage::Notification(note) = message
                    && note.channel() == JOB_NOTIFY_CHANNEL
                    && sender.send(note.payload().to_owned()).is_err()
                {
                    return;
                }
            }
        });
        let mut listener = Self {
            client: Some(client),
            driver,
            payloads,
        };
        let subscribed = match &listener.client {
            Some(client) => client
                .batch_execute("LISTEN \"dataviz_jobs\"")
                .await
                .is_ok(),
            None => false,
        };
        if subscribed {
            return Ok(listener);
        }
        listener.close().await;
        Err(ListenerError::Unreachable)
    }

    fn drain(&mut self, payloads: &mut Vec<String>) -> Result<(), ListenerError> {
        loop {
            match self.payloads.try_recv() {
                Ok(payload) => payloads.push(payload),
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) if payloads.is_empty() => {
                    return Err(ListenerError::Disconnected);
                }
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
    }
}

#[async_trait]
impl JobNotificationListener for PostgresJobListener {
    async fn wait(&mut self, timeout_seconds: f64) -> Result<Vec<String>, ListenerError> {
        let mut payloads = Vec::new();
        self.drain(&mut payloads)?;
        if !payloads.is_empty() || timeout_seconds <= 0.0 {
            return Ok(payloads);
        }
        let timeout = Duration::try_from_secs_f64(timeout_seconds)
            .map_err(|_| ListenerError::Disconnected)?;
        match tokio::time::timeout(timeout, self.payloads.recv()).await {
            Err(_) => Ok(payloads),
            Ok(None) => Err(ListenerError::Disconnected),
            Ok(Some(payload)) => {
                payloads.push(payload);
                self.drain(&mut payloads)?;
                Ok(payloads)
            }
        }
    }

    async fn close(&mut self) {
        self.client = None;
        self.driver.abort();
    }
}

impl Drop for PostgresJobListener {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

pub struct PostgresListenerFactory<T> {
    config: Config,
    tls: T,
}

impl<T> PostgresListenerFactory<T> {
    pub fn new(config: Config, tls: T) -> Self {
        Self { config, tls }
    }
}

#[async_trait]
impl<T> JobListenerFactory for PostgresListenerFactory<T>
where
    T: MakeTlsConnect<Socket> + Clone + Send + Sync + 'static,
    T::Stream: Send + Sync + 'static,
    T::TlsConnect: Send + Sync,
    <T::TlsConnect as TlsConnect<Socket>>::Future: Send,
{
    async fn connect(&self) -> Result<Box<dyn JobNotificationListener>, ListenerError> {
        let listener = PostgresJobListener::connect(&self.config, self.tls.clone()).await?;
        Ok(Box::new(listener))
    }
}

pub fn valid_tenant_payload(payload: &str) -> bool {
    payload != "*"
        && !payload.is_empty()
        && payload.len() < MAX_PAYLOAD_BYTES
        && payload == strip(payload)
        && payload.chars().all(is_printable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_tenant_notification_payloads_are_ignored() {
        let oversized = "é".repeat(4000);
        for payload in [
            "",
            "*",
            " tenant-a",
            "tenant-a\t",
            "a\0b",
            "a\nb",
            oversized.as_str(),
        ] {
            assert!(!valid_tenant_payload(payload));
        }
        assert!(valid_tenant_payload("tenant-á"));
    }
}

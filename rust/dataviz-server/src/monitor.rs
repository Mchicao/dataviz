mod alerts;
mod settings;

use std::time::Duration;

use chrono::{DateTime, Utc};
use dataviz_service_store::{PostgresStore, WorkerActivity};
use futures_util::future::join_all;
use reqwest::{Client, header, redirect};

use alerts::{Channels, Check, Health};
pub use settings::MonitorSettings;
use settings::Target;

const INTERVAL: Duration = Duration::from_secs(60);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const DATABASE_TIMEOUT: Duration = Duration::from_secs(30);

fn client() -> Result<Client, String> {
    Client::builder()
        .timeout(HTTP_TIMEOUT)
        .redirect(redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|_| "Could not build the monitor HTTP client".to_owned())
}

async fn check_target(client: &Client, target: &Target) -> Check {
    let problem = match client
        .get(target.url.clone())
        .header(header::HOST, "127.0.0.1")
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => None,
        Ok(response) if target.any_answer && !response.status().is_server_error() => None,
        Ok(response) => Some(format!(
            "It answers with HTTP {}.",
            response.status().as_u16()
        )),
        Err(error) if error.is_timeout() => Some("It does not answer in time.".to_owned()),
        Err(_) => Some("It cannot be reached.".to_owned()),
    };
    Check {
        service: target.name.clone(),
        problem,
    }
}

fn worker_problem(activity: &[WorkerActivity], stall_seconds: f64) -> Option<String> {
    let waiting = activity
        .iter()
        .filter_map(|tenant| tenant.waiting_seconds)
        .fold(0.0, f64::max);
    let working = activity.iter().any(|tenant| {
        tenant.busy
            || tenant
                .finished_seconds
                .is_some_and(|ago| ago < stall_seconds)
    });
    (waiting >= stall_seconds && !working).then(|| {
        "Imports or data refreshes are waiting and the worker is not picking them up.".to_owned()
    })
}

async fn check_worker(store: &PostgresStore, settings: &MonitorSettings) -> Vec<Check> {
    let read = async {
        let tenants = match &settings.tenants {
            Some(tenants) => tenants.clone(),
            None => store.active_tenants().await?,
        };
        let mut activity = Vec::with_capacity(tenants.len());
        for tenant in &tenants {
            activity.push(store.worker_activity(tenant).await?);
        }
        Ok::<_, dataviz_service_core::ServiceError>(activity)
    };
    let database = |problem| Check {
        service: "database".to_owned(),
        problem,
    };
    match tokio::time::timeout(DATABASE_TIMEOUT, read).await {
        Ok(Ok(activity)) => vec![
            database(None),
            Check {
                service: "worker".to_owned(),
                problem: worker_problem(&activity, settings.stall_seconds),
            },
        ],
        Ok(Err(error)) => {
            tracing::warn!(error_code = %error.code, "monitor_database_check_failed");
            vec![database(Some("It cannot be queried.".to_owned()))]
        }
        Err(_) => vec![database(Some("It does not answer in time.".to_owned()))],
    }
}

async fn check_all(
    client: &Client,
    store: &PostgresStore,
    settings: &MonitorSettings,
) -> Vec<Check> {
    let (mut checks, worker) = tokio::join!(
        join_all(
            settings
                .targets
                .iter()
                .map(|target| check_target(client, target))
        ),
        check_worker(store, settings),
    );
    checks.extend(worker);
    checks
}

pub async fn send_test(settings: MonitorSettings) -> Result<(), String> {
    if settings.webhook.is_none() && settings.email.is_none() {
        return Err("Set DATAVIZ_ALERT_WEBHOOK_URL or DATAVIZ_ALERT_EMAIL_TO first".to_owned());
    }
    Channels::new(client()?, settings.webhook, settings.email)
        .test()
        .await
}

pub async fn run<F>(
    settings: MonitorSettings,
    store: &PostgresStore,
    shutdown: F,
) -> Result<(), String>
where
    F: Future<Output = ()>,
{
    if settings.webhook.is_none() && settings.email.is_none() {
        tracing::warn!("monitor_has_no_alert_channel");
    }
    let client = client()?;
    let mut channels = Channels::new(
        client.clone(),
        settings.webhook.clone(),
        settings.email.clone(),
    );
    let mut health = Health::default();
    let mut ticks = tokio::time::interval(INTERVAL);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let watch = async {
        loop {
            ticks.tick().await;
            let checks = check_all(&client, store, &settings).await;
            let now: DateTime<Utc> = Utc::now();
            channels.deliver(health.observe(checks, now)).await;
        }
    };
    tokio::select! {
        () = shutdown => Ok(()),
        () = watch => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::StatusCode, routing::get};

    fn activity(waiting: Option<f64>, busy: bool, finished: Option<f64>) -> WorkerActivity {
        WorkerActivity {
            waiting_seconds: waiting,
            busy,
            finished_seconds: finished,
        }
    }

    #[test]
    fn only_old_work_that_nobody_is_doing_means_a_stalled_worker() {
        let stalled = |tenants: &[WorkerActivity]| worker_problem(tenants, 900.0).is_some();
        assert!(stalled(&[activity(Some(900.0), false, None)]));
        assert!(stalled(&[
            activity(None, false, Some(5000.0)),
            activity(Some(1000.0), false, Some(950.0)),
        ]));
        assert!(!stalled(&[]));
        assert!(!stalled(&[activity(None, false, None)]));
        assert!(!stalled(&[activity(Some(899.0), false, None)]));
        assert!(!stalled(&[activity(Some(5000.0), false, Some(30.0))]));
        assert!(!stalled(&[
            activity(Some(5000.0), false, None),
            activity(None, true, None),
        ]));
    }

    #[tokio::test]
    async fn a_target_is_up_only_when_it_gives_the_expected_answer() {
        let app = Router::new()
            .route("/ok", get(|| async { "ok" }))
            .route("/down", get(|| async { StatusCode::SERVICE_UNAVAILABLE }))
            .route("/denied", get(|| async { StatusCode::FORBIDDEN }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let client = client().unwrap();
        for (path, any_answer, up) in [
            ("ok", false, true),
            ("down", false, false),
            ("denied", false, false),
            ("denied", true, true),
            ("down", true, false),
        ] {
            let target = Target {
                name: "api".to_owned(),
                url: format!("http://{address}/{path}").parse().unwrap(),
                any_answer,
            };
            let check = check_target(&client, &target).await;
            assert_eq!(check.problem.is_none(), up, "{path} {any_answer}");
        }
        server.abort();
        let _ = server.await;
        let gone = Target {
            name: "api".to_owned(),
            url: format!("http://{address}/ok").parse().unwrap(),
            any_answer: true,
        };
        assert!(check_target(&client, &gone).await.problem.is_some());
    }
}

use std::time::Duration;

use dataviz_service_core::Database;
use dataviz_service_migration::listener::{
    JOB_NOTIFY_CHANNEL, JobNotificationListener, PostgresJobListener,
};

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn listener_receives_committed_notifications_and_reports_disconnection() {
    let database = Database::new(&std::env::var("DATAVIZ_TEST_DATABASE_URL").unwrap(), 1).unwrap();
    let (config, tls) = database.listener_config();
    let mut listener = PostgresJobListener::connect(&config, tls).await.unwrap();
    assert!(listener.wait(0.0).await.unwrap().is_empty());

    let client = database.dedicated().await.unwrap();
    let tenant = format!("tenant-{}", uuid::Uuid::new_v4());
    client
        .execute(
            "SELECT pg_notify($1::text, $2::text)",
            &[&JOB_NOTIFY_CHANNEL, &tenant],
        )
        .await
        .unwrap();
    let received = async {
        loop {
            if listener.wait(5.0).await.unwrap().contains(&tenant) {
                return;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), received)
        .await
        .unwrap();

    listener.close().await;
    let disconnected = tokio::time::timeout(Duration::from_secs(5), async {
        while listener.wait(0.1).await.is_ok() {}
    });
    assert!(disconnected.await.is_ok());
}

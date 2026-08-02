use domain_notification::ports::events::NotificationSubscriber;
use domain_notification::ports::notifier::LogNotifier;
use domain_notification::ports::postgres::PostgresSentNotificationRepository;
use domain_notification::ports::repository::SentNotificationRepository;
use domain_notification::ports::templates::Templates;
use platform::events::{DeliveredEvent, Subscriber};
use std::sync::Arc;

fn event(event_id: i64, email: &str) -> DeliveredEvent {
    DeliveredEvent {
        event_id,
        event_type: "account.created".into(),
        aggregate_id: "1".into(),
        payload: serde_json::json!({ "account_id": 1, "auth_user_id": 1, "email": email }),
        correlation_id: "root.ab.cd".into(),
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn sends_and_records_then_is_idempotent(pool: sqlx::PgPool) {
    let repo = Arc::new(PostgresSentNotificationRepository::new(pool.clone()));
    let sub = NotificationSubscriber::new(
        repo.clone(),
        Arc::new(LogNotifier),
        Arc::new(Templates::new().unwrap()),
    );

    let e = event(10, "a@b.c");
    sub.handle(&e).await.unwrap();
    let row = repo.find_by_event_id(10).await.unwrap().unwrap();
    assert_eq!(row.recipient, "a@b.c");
    assert_eq!(row.template, "welcome");
    assert_eq!(row.subject, "Welcome");
    assert_eq!(row.created_by_cid, "root.ab.cd");

    // Redelivery is a no-op.
    sub.handle(&e).await.unwrap();
    assert_eq!(repo.list().await.unwrap().len(), 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn fail_test_recipient_errors_for_dlq(pool: sqlx::PgPool) {
    let repo = Arc::new(PostgresSentNotificationRepository::new(pool.clone()));
    let sub = NotificationSubscriber::new(
        repo,
        Arc::new(LogNotifier),
        Arc::new(Templates::new().unwrap()),
    );
    assert!(sub.handle(&event(11, "boom@fail.test")).await.is_err());
}

use domain_notification::ports::events::{EmailVerificationSubscriber, PasswordResetSubscriber};

fn reset_event(event_id: i64, email: &str, token: &str) -> DeliveredEvent {
    DeliveredEvent {
        event_id,
        event_type: "user.password_reset_requested".into(),
        aggregate_id: "1".into(),
        payload: serde_json::json!({ "auth_user_id": 1, "email": email, "token": token }),
        correlation_id: "root.ab.cd".into(),
    }
}

fn verify_event(event_id: i64, email: &str, token: &str) -> DeliveredEvent {
    DeliveredEvent {
        event_id,
        event_type: "user.email_verification_requested".into(),
        aggregate_id: "1".into(),
        payload: serde_json::json!({ "auth_user_id": 1, "email": email, "token": token }),
        correlation_id: "root.ab.cd".into(),
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn password_reset_subscriber_records_row(pool: sqlx::PgPool) {
    let repo = Arc::new(PostgresSentNotificationRepository::new(pool.clone()));
    let sub = PasswordResetSubscriber::new(
        repo.clone(),
        Arc::new(LogNotifier),
        Arc::new(Templates::new().unwrap()),
    );
    assert_eq!(sub.name(), "notification.on-password-reset-requested");
    assert_eq!(sub.event_type(), "user.password_reset_requested");

    sub.handle(&reset_event(20, "reset@x.y", "tok20"))
        .await
        .unwrap();
    let row = repo.find_by_event_id(20).await.unwrap().unwrap();
    assert_eq!(row.recipient, "reset@x.y");
    assert_eq!(row.template, "password_reset");
    assert_eq!(row.subject, "Reset your password");
    assert!(row.body.contains("tok20"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn email_verification_subscriber_records_row(pool: sqlx::PgPool) {
    let repo = Arc::new(PostgresSentNotificationRepository::new(pool.clone()));
    let sub = EmailVerificationSubscriber::new(
        repo.clone(),
        Arc::new(LogNotifier),
        Arc::new(Templates::new().unwrap()),
    );
    assert_eq!(sub.name(), "notification.on-email-verification-requested");
    assert_eq!(sub.event_type(), "user.email_verification_requested");

    sub.handle(&verify_event(21, "verify@x.y", "tok21"))
        .await
        .unwrap();
    let row = repo.find_by_event_id(21).await.unwrap().unwrap();
    assert_eq!(row.recipient, "verify@x.y");
    assert_eq!(row.template, "email_verification");
    assert_eq!(row.subject, "Verify your email");
    assert!(row.body.contains("tok21"));
}

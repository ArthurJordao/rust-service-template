use axum::body::Body;
use axum::http::{Request, StatusCode};
use domain_auth::auth::jwt::JwtIssuer;
use domain_auth::ports::http::{router, AuthState, MfaConfig};
use domain_auth::ports::postgres::PostgresUserRepository;
use http_body_util::BodyExt;
use platform::config::{EmailVerificationPolicy, MfaPolicy};
use platform::events::{OutboxPublisher, Routes};
use platform::metrics::Metrics;
use std::sync::Arc;
use tower::ServiceExt;

const TEST_PRIV_PEM: &str = include_str!("fixtures/test_priv.pem");
const TEST_PUB_PEM: &str = include_str!("fixtures/test_pub.pem");

fn state(pool: sqlx::PgPool, policy: EmailVerificationPolicy) -> AuthState {
    let repo = Arc::new(PostgresUserRepository::new(pool.clone()));
    AuthState {
        pool: pool.clone(),
        users: repo.clone(),
        refresh_tokens: repo.clone(),
        scopes: repo.clone(),
        publisher: Arc::new(OutboxPublisher::new(Routes::new().add(
            "user.email_verification_requested",
            "notification.on-email-verification-requested",
        ))),
        issuer: Arc::new(JwtIssuer::from_rsa_pem(TEST_PRIV_PEM, 900, 7).unwrap()),
        verifier: Arc::new(platform::auth::JwtVerifier::from_rsa_pem(TEST_PUB_PEM).unwrap()),
        revocation: Arc::new(platform::auth::NoopRevocationChecker),
        admin_emails: Arc::new(vec![]),
        metrics: Metrics::new().unwrap(),
        mfa: repo.clone(),
        mfa_verifier: Arc::new(domain_auth::auth::totp::TotpVerifier::new("test".into())),
        mfa_config: MfaConfig {
            policy: MfaPolicy::Off,
            cipher: None,
        },
        recovery: repo.clone(),
        email_verification_policy: policy,
    }
}

async fn post(app: &axum::Router, uri: &str, body: &str) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn json(res: axum::response::Response) -> serde_json::Value {
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn register_creates_unverified_user_and_emits_verification_event(pool: sqlx::PgPool) {
    let app = router(state(pool.clone(), EmailVerificationPolicy::Off));
    let res = post(
        &app,
        "/auth/register",
        r#"{"email":"v@x.y","password":"pw"}"#,
    )
    .await;
    assert_eq!(res.status(), StatusCode::CREATED);

    let verified: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("select email_verified_at from auth_user where email = 'v@x.y'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(verified.is_none(), "new user must be unverified");

    let events: i64 = sqlx::query_scalar(
        "select count(*) from outbox_event where event_type = 'user.email_verification_requested'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(events, 1);
    let ev_count: i64 = sqlx::query_scalar("select count(*) from email_verification")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(ev_count, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn verify_marks_verified_and_is_single_use(pool: sqlx::PgPool) {
    let app = router(state(pool.clone(), EmailVerificationPolicy::Off));
    post(
        &app,
        "/auth/register",
        r#"{"email":"v@x.y","password":"pw"}"#,
    )
    .await;

    // Read the plaintext token straight out of the emitted event payload.
    let token: String = sqlx::query_scalar(
        "select payload->>'token' from outbox_event where event_type = 'user.email_verification_requested'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let ok = post(
        &app,
        "/auth/email/verify",
        &format!(r#"{{"token":"{token}"}}"#),
    )
    .await;
    assert_eq!(ok.status(), StatusCode::OK);
    let verified: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("select email_verified_at from auth_user where email = 'v@x.y'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(verified.is_some());

    // Reuse fails with 400.
    let again = post(
        &app,
        "/auth/email/verify",
        &format!(r#"{{"token":"{token}"}}"#),
    )
    .await;
    assert_eq!(again.status(), StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = "../../migrations")]
async fn resend_issues_a_new_token_and_returns_200_for_any_email(pool: sqlx::PgPool) {
    let app = router(state(pool.clone(), EmailVerificationPolicy::Off));
    post(
        &app,
        "/auth/register",
        r#"{"email":"v@x.y","password":"pw"}"#,
    )
    .await;

    let ok = post(&app, "/auth/email/verify/resend", r#"{"email":"v@x.y"}"#).await;
    assert_eq!(ok.status(), StatusCode::OK);
    let n: i64 = sqlx::query_scalar("select count(*) from email_verification")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 2, "register + resend => two verification tokens");

    // Unknown email: still 200, no new row.
    let missing = post(
        &app,
        "/auth/email/verify/resend",
        r#"{"email":"nobody@x.y"}"#,
    )
    .await;
    assert_eq!(missing.status(), StatusCode::OK);
    let n2: i64 = sqlx::query_scalar("select count(*) from email_verification")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n2, 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn login_blocks_unverified_under_required(pool: sqlx::PgPool) {
    let app = router(state(pool.clone(), EmailVerificationPolicy::Required));
    post(
        &app,
        "/auth/register",
        r#"{"email":"v@x.y","password":"pw"}"#,
    )
    .await;

    let res = post(&app, "/auth/login", r#"{"email":"v@x.y","password":"pw"}"#).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = json(res).await;
    assert_eq!(body["status"], "email_verification_required");
    assert_eq!(body["email"], "v@x.y");
}

#[sqlx::test(migrations = "../../migrations")]
async fn login_proceeds_when_policy_off_even_if_unverified(pool: sqlx::PgPool) {
    let app = router(state(pool.clone(), EmailVerificationPolicy::Off));
    post(
        &app,
        "/auth/register",
        r#"{"email":"v@x.y","password":"pw"}"#,
    )
    .await;

    let res = post(&app, "/auth/login", r#"{"email":"v@x.y","password":"pw"}"#).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = json(res).await;
    assert_eq!(body["status"], "authenticated");
}

#[sqlx::test(migrations = "../../migrations")]
async fn login_verified_user_under_required_authenticates(pool: sqlx::PgPool) {
    let app = router(state(pool.clone(), EmailVerificationPolicy::Required));
    post(
        &app,
        "/auth/register",
        r#"{"email":"v@x.y","password":"pw"}"#,
    )
    .await;
    let token: String = sqlx::query_scalar(
        "select payload->>'token' from outbox_event where event_type = 'user.email_verification_requested'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    post(
        &app,
        "/auth/email/verify",
        &format!(r#"{{"token":"{token}"}}"#),
    )
    .await;

    let res = post(&app, "/auth/login", r#"{"email":"v@x.y","password":"pw"}"#).await;
    let body = json(res).await;
    assert_eq!(body["status"], "authenticated");
}

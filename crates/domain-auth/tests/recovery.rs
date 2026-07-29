use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::{Duration, Utc};
use domain_auth::auth::jwt::JwtIssuer;
use domain_auth::auth::password::{hash_password, verify_password};
use domain_auth::auth::token::{generate_token, hash_token};
use domain_auth::ports::http::{router, AuthState, MfaConfig};
use domain_auth::ports::postgres::PostgresUserRepository;
use domain_auth::ports::RecoveryRepository;
use platform::events::{OutboxPublisher, Routes};
use platform::metrics::Metrics;
use std::sync::Arc;
use tower::ServiceExt;

async fn seed_user(pool: &sqlx::PgPool, email: &str, password: &str) -> i64 {
    let hash = hash_password(password).unwrap();
    sqlx::query_scalar::<_, i64>(
        "insert into auth_user (email, password_hash, created_by_cid) values ($1, $2, 'test') returning id",
    )
    .bind(email)
    .bind(hash)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn insert_reset(pool: &sqlx::PgPool, user_id: i64, token: &str, ttl_minutes: i64) {
    sqlx::query("insert into password_reset (user_id, token_hash, expires_at) values ($1, $2, $3)")
        .bind(user_id)
        .bind(hash_token(token).unwrap())
        .bind(Utc::now() + Duration::minutes(ttl_minutes))
        .execute(pool)
        .await
        .unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn reset_is_single_use_and_bumps_tokens_valid_from(pool: sqlx::PgPool) {
    let repo = Arc::new(PostgresUserRepository::new(pool.clone()));
    let uid = seed_user(&pool, "reset@x.y", "old-password").await;
    let token = generate_token();
    insert_reset(&pool, uid, &token, 30).await;

    let before: chrono::DateTime<Utc> =
        sqlx::query_scalar("select tokens_valid_from from auth_user where id = $1")
            .bind(uid)
            .fetch_one(&pool)
            .await
            .unwrap();

    let new_hash = hash_password("new-password").unwrap();
    assert!(repo
        .consume_password_reset(&token, &new_hash)
        .await
        .unwrap());

    let (stored_hash, after): (String, chrono::DateTime<Utc>) =
        sqlx::query_as("select password_hash, tokens_valid_from from auth_user where id = $1")
            .bind(uid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(verify_password(&stored_hash, "new-password"));
    assert!(after > before, "tokens_valid_from must be bumped");

    // Second use of the same token fails (single-use).
    assert!(!repo
        .consume_password_reset(&token, &new_hash)
        .await
        .unwrap());
}

#[sqlx::test(migrations = "../../migrations")]
async fn reset_rejects_expired_token(pool: sqlx::PgPool) {
    let repo = Arc::new(PostgresUserRepository::new(pool.clone()));
    let uid = seed_user(&pool, "exp@x.y", "old-password").await;
    let token = generate_token();
    insert_reset(&pool, uid, &token, -1).await; // already expired

    let new_hash = hash_password("new-password").unwrap();
    assert!(!repo
        .consume_password_reset(&token, &new_hash)
        .await
        .unwrap());
}

const TEST_PRIV_PEM: &str = include_str!("fixtures/test_priv.pem");
const TEST_PUB_PEM: &str = include_str!("fixtures/test_pub.pem");

fn state(pool: sqlx::PgPool) -> AuthState {
    let repo = Arc::new(PostgresUserRepository::new(pool.clone()));
    AuthState {
        pool: pool.clone(),
        users: repo.clone(),
        refresh_tokens: repo.clone(),
        scopes: repo.clone(),
        publisher: Arc::new(OutboxPublisher::new(
            Routes::new()
                .add(
                    "user.password_reset_requested",
                    "notification.on-password-reset-requested",
                )
                .add(
                    "user.email_verification_requested",
                    "notification.on-email-verification-requested",
                ),
        )),
        issuer: Arc::new(JwtIssuer::from_rsa_pem(TEST_PRIV_PEM, 900, 7).unwrap()),
        verifier: Arc::new(platform::auth::JwtVerifier::from_rsa_pem(TEST_PUB_PEM).unwrap()),
        revocation: Arc::new(platform::auth::NoopRevocationChecker),
        admin_emails: Arc::new(vec![]),
        metrics: Metrics::new().unwrap(),
        mfa: repo.clone(),
        mfa_verifier: Arc::new(domain_auth::auth::totp::TotpVerifier::new("test".into())),
        mfa_config: MfaConfig {
            policy: platform::config::MfaPolicy::Off,
            cipher: None,
        },
        recovery: repo.clone(),
        email_verification_policy: platform::config::EmailVerificationPolicy::Off,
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

#[sqlx::test(migrations = "../../migrations")]
async fn forgot_returns_200_for_existing_and_nonexistent(pool: sqlx::PgPool) {
    let app = router(state(pool.clone()));
    seed_user(&pool, "known@x.y", "pw").await;

    let existing = post(&app, "/auth/password/forgot", r#"{"email":"known@x.y"}"#).await;
    assert_eq!(existing.status(), StatusCode::OK);

    let missing = post(&app, "/auth/password/forgot", r#"{"email":"nobody@x.y"}"#).await;
    assert_eq!(missing.status(), StatusCode::OK);

    // Existing user got a hashed token row + a delivery event; unknown email did not.
    let resets: i64 = sqlx::query_scalar("select count(*) from password_reset")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(resets, 1);
    let hash: String = sqlx::query_scalar("select token_hash from password_reset")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        hash.starts_with("$2"),
        "token stored bcrypt-hashed, not plaintext"
    );
    let events: i64 = sqlx::query_scalar(
        "select count(*) from outbox_event where event_type = 'user.password_reset_requested'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(events, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn reset_with_valid_token_changes_password_then_is_single_use(pool: sqlx::PgPool) {
    let app = router(state(pool.clone()));
    let uid = seed_user(&pool, "flow@x.y", "old-password").await;
    let token = generate_token();
    insert_reset(&pool, uid, &token, 30).await;

    let ok = post(
        &app,
        "/auth/password/reset",
        &format!(r#"{{"token":"{token}","new_password":"brand-new"}}"#),
    )
    .await;
    assert_eq!(ok.status(), StatusCode::OK);

    let stored: String = sqlx::query_scalar("select password_hash from auth_user where id = $1")
        .bind(uid)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(verify_password(&stored, "brand-new"));

    // Reusing the token now fails with 400.
    let again = post(
        &app,
        "/auth/password/reset",
        &format!(r#"{{"token":"{token}","new_password":"another"}}"#),
    )
    .await;
    assert_eq!(again.status(), StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = "../../migrations")]
async fn reset_with_bogus_token_is_400(pool: sqlx::PgPool) {
    let app = router(state(pool.clone()));
    let res = post(
        &app,
        "/auth/password/reset",
        r#"{"token":"does-not-exist","new_password":"whatever"}"#,
    )
    .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

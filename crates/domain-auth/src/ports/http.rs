use crate::auth::cookie::{clear_rt_cookie, rt_cookie, RT_COOKIE};
use crate::auth::jwt::JwtIssuer;
use crate::auth::jwt::MfaTokenClaims;
use crate::auth::jwt::RefreshClaims;
use crate::auth::mfa_crypto::MfaCipher;
use crate::auth::password::hash_password;
use crate::auth::totp::FactorVerifier;
use crate::domain::{check_credentials, effective_scopes};
use crate::models::{NewUser, ScopeRow, User};
use crate::ports::dto::{
    AccessTokenResponse, ForgotPasswordRequest, LoginRequest, LoginResponse, LogoutRequest,
    MfaConfirmRequest, MfaConfirmResponse, MfaSetupResponse, MfaStatusResponse, MfaVerifyRequest,
    RegisterRequest, ResendVerificationRequest, ResetPasswordRequest, SetScopesRequest,
    UserWithScopes, VerifyEmailRequest,
};
use crate::ports::postgres::{
    register_user_with_event, request_email_verification_with_event,
    request_password_reset_with_event, TokenGrant,
};
use crate::ports::MfaRepository;
use crate::ports::RefreshTokenRepository;
use crate::ports::ScopeRepository;
use crate::ports::UserRepository;
use axum::extract::{FromRef, Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use axum_extra::extract::cookie::CookieJar;
use http::StatusCode;
use platform::auth::{require_scope, Authenticated, JwtVerifier, RevocationChecker};
use platform::config::MfaPolicy;
use platform::db::Db;
use platform::events::EventPublisher;
use platform::metrics::Metrics;
use platform::observability::CorrelationId;
use platform::server::AppError;
use std::sync::Arc;

#[derive(Clone)]
pub struct MfaConfig {
    pub policy: MfaPolicy,
    pub cipher: Option<Arc<MfaCipher>>,
}

#[derive(Clone)]
pub struct AuthState {
    pub pool: Db,
    pub users: Arc<dyn UserRepository>,
    pub refresh_tokens: Arc<dyn RefreshTokenRepository>,
    pub scopes: Arc<dyn ScopeRepository>,
    pub publisher: Arc<dyn EventPublisher>,
    pub issuer: Arc<JwtIssuer>,
    pub verifier: Arc<JwtVerifier>,
    pub revocation: Arc<dyn RevocationChecker>,
    pub admin_emails: Arc<Vec<String>>,
    pub metrics: Metrics,
    pub mfa: Arc<dyn MfaRepository>,
    pub mfa_verifier: Arc<dyn FactorVerifier>,
    pub mfa_config: MfaConfig,
    pub recovery: Arc<dyn crate::ports::RecoveryRepository>,
    pub email_verification_policy: platform::config::EmailVerificationPolicy,
}

impl FromRef<AuthState> for Arc<JwtVerifier> {
    fn from_ref(state: &AuthState) -> Self {
        state.verifier.clone()
    }
}

impl FromRef<AuthState> for Arc<dyn RevocationChecker> {
    fn from_ref(state: &AuthState) -> Self {
        state.revocation.clone()
    }
}

pub fn router(state: AuthState) -> Router {
    Router::new()
        .route("/auth/register", post(register))
        .route("/auth/login", post(login))
        .route("/auth/refresh", post(refresh))
        .route("/auth/logout", post(logout))
        .route("/auth/password/forgot", post(forgot_password))
        .route("/auth/password/reset", post(reset_password))
        .route("/auth/email/verify", post(verify_email))
        .route("/auth/email/verify/resend", post(resend_verification))
        .route("/auth/mfa/setup", post(mfa_setup))
        .route("/auth/mfa/confirm", post(mfa_confirm))
        .route("/auth/mfa/verify", post(mfa_verify))
        .route("/auth/mfa/recovery-codes", post(mfa_regen_recovery))
        .route("/auth/mfa", get(mfa_status).delete(mfa_self_disable))
        .route("/admin/users/:id/mfa/reset", post(admin_mfa_reset))
        .route("/scopes", get(list_scopes))
        .route("/users", get(list_users))
        .route(
            "/users/:id/scopes",
            get(get_user_scopes).put(set_user_scopes),
        )
        .with_state(state)
}

/// Build an access token + persist a fresh refresh token, returning the access
/// response body and the raw refresh JWT (the caller sets it as an httpOnly cookie).
pub async fn issue_session(
    state: &AuthState,
    user: &User,
    amr: Vec<String>,
) -> Result<(AccessTokenResponse, String), AppError> {
    let db_scopes = state
        .users
        .scope_names(user.id)
        .await
        .map_err(AppError::Internal)?;
    let scopes = effective_scopes(&user.email, db_scopes, &state.admin_emails);
    let now = chrono::Utc::now();
    let (access_token, _claims) = state
        .issuer
        .issue_access(user.id, &user.email, scopes, amr, now)
        .map_err(AppError::Internal)?;
    let (jti, refresh_token, refresh_exp) = state
        .issuer
        .issue_refresh(user.id, now)
        .map_err(AppError::Internal)?;
    state
        .refresh_tokens
        .store(&jti, user.id, refresh_exp)
        .await
        .map_err(AppError::Internal)?;
    Ok((
        AccessTokenResponse {
            access_token,
            token_type: "Bearer".into(),
            expires_in: state.issuer.access_ttl_seconds(),
        },
        refresh_token,
    ))
}

#[utoipa::path(post, path = "/auth/register", request_body = RegisterRequest,
    responses((status = 201, body = AccessTokenResponse), (status = 409)), tag = "auth")]
pub(crate) async fn register(
    State(state): State<AuthState>,
    CorrelationId(cid): CorrelationId,
    jar: CookieJar,
    Json(body): Json<RegisterRequest>,
) -> Result<(StatusCode, CookieJar, Json<AccessTokenResponse>), AppError> {
    if state
        .users
        .find_by_email(&body.email)
        .await
        .map_err(AppError::Internal)?
        .is_some()
    {
        return Err(AppError::Conflict("email already registered".into()));
    }
    let password_hash = hash_password(&body.password).map_err(AppError::Internal)?;
    let token = crate::auth::token::generate_token();
    let token_hash = crate::auth::token::hash_token(&token).map_err(AppError::Internal)?;
    let verification = TokenGrant {
        token,
        token_hash,
        expires_at: chrono::Utc::now() + chrono::Duration::minutes(EMAIL_VERIFICATION_TTL_MINUTES),
    };
    let user = register_user_with_event(
        &state.pool,
        state.publisher.as_ref(),
        NewUser {
            email: body.email,
            password_hash,
        },
        &["read:accounts:own"],
        verification,
        &cid,
    )
    .await
    .map_err(AppError::Internal)?;
    tracing::info!(email = %user.email, user_id = user.id, "user registered");
    let (tokens, refresh) = issue_session(&state, &user, vec!["pwd".into()]).await?;
    let jar = jar.add(rt_cookie(refresh, state.issuer.refresh_ttl_seconds()));
    Ok((StatusCode::CREATED, jar, Json(tokens)))
}

#[utoipa::path(post, path = "/auth/login", request_body = LoginRequest,
    responses((status = 200, body = LoginResponse), (status = 401)), tag = "auth")]
pub(crate) async fn login(
    State(state): State<AuthState>,
    jar: CookieJar,
    Json(body): Json<LoginRequest>,
) -> Result<(CookieJar, Json<LoginResponse>), AppError> {
    let found = state
        .users
        .find_by_email(&body.email)
        .await
        .map_err(AppError::Internal)?;
    let user = match check_credentials(found.as_ref(), &body.password) {
        Ok(u) => u.clone(),
        Err(e) => {
            tracing::warn!(email = %body.email, "login failed");
            return Err(e);
        }
    };

    // Email-verification gate runs BEFORE MFA: an unverified user under `Required`
    // never reaches the MFA step.
    if state.email_verification_policy == platform::config::EmailVerificationPolicy::Required
        && user.email_verified_at.is_none()
    {
        tracing::info!(email = %user.email, "login blocked: email unverified");
        return Ok((
            jar,
            Json(LoginResponse::EmailVerificationRequired { email: user.email }),
        ));
    }

    let enabled = state
        .mfa
        .confirmed_factor(user.id)
        .await
        .map_err(AppError::Internal)?
        .is_some();
    let now = chrono::Utc::now();
    use platform::config::MfaPolicy;
    let mut jar = jar;
    let response = match (state.mfa_config.policy, enabled) {
        (MfaPolicy::Off, _) | (MfaPolicy::Optional, false) => {
            let (tokens, refresh) = issue_session(&state, &user, vec!["pwd".into()]).await?;
            jar = jar.add(rt_cookie(refresh, state.issuer.refresh_ttl_seconds()));
            LoginResponse::Authenticated { tokens }
        }
        (_, true) => {
            let mfa_token = state
                .issuer
                .issue_mfa_token(user.id, crate::auth::jwt::MfaPurpose::Pending, now)
                .map_err(AppError::Internal)?;
            LoginResponse::MfaRequired {
                purpose: "verify".into(),
                mfa_token,
                factor_types: vec!["totp".into()],
            }
        }
        (MfaPolicy::Required, false) => {
            let mfa_token = state
                .issuer
                .issue_mfa_token(user.id, crate::auth::jwt::MfaPurpose::Enroll, now)
                .map_err(AppError::Internal)?;
            LoginResponse::MfaRequired {
                purpose: "enroll".into(),
                mfa_token,
                factor_types: vec!["totp".into()],
            }
        }
    };
    tracing::info!(email = %user.email, "login processed");
    Ok((jar, Json(response)))
}

#[utoipa::path(post, path = "/auth/refresh",
    responses((status = 200, body = AccessTokenResponse), (status = 401)), tag = "auth")]
pub(crate) async fn refresh(
    State(state): State<AuthState>,
    jar: CookieJar,
) -> Result<(CookieJar, Json<AccessTokenResponse>), AppError> {
    let refresh_token = jar
        .get(RT_COOKIE)
        .map(|c| c.value().to_string())
        .ok_or_else(|| AppError::Unauthorized("missing refresh cookie".into()))?;
    let claims: RefreshClaims = state.verifier.decode(&refresh_token)?;
    if claims.token_type != "refresh" {
        return Err(AppError::Unauthorized(
            "access token cannot be used as refresh token".into(),
        ));
    }
    let stored = state
        .refresh_tokens
        .find_by_jti(&claims.jti)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::Unauthorized("refresh token not found".into()))?;
    if stored.revoked {
        return Err(AppError::Unauthorized("refresh token revoked".into()));
    }
    let user = state
        .users
        .find_by_id(stored.user_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::Unauthorized("user not found".into()))?;

    // Issue a fresh access token; echo the same refresh token (no rotation).
    let db_scopes = state
        .users
        .scope_names(user.id)
        .await
        .map_err(AppError::Internal)?;
    let scopes = effective_scopes(&user.email, db_scopes, &state.admin_emails);
    let now = chrono::Utc::now();
    let (access_token, _claims) = state
        .issuer
        .issue_access(user.id, &user.email, scopes, vec!["pwd".into()], now)
        .map_err(AppError::Internal)?;
    let jar = jar.add(rt_cookie(refresh_token, state.issuer.refresh_ttl_seconds()));
    Ok((
        jar,
        Json(AccessTokenResponse {
            access_token,
            token_type: "Bearer".into(),
            expires_in: state.issuer.access_ttl_seconds(),
        }),
    ))
}

#[utoipa::path(post, path = "/auth/logout", request_body = LogoutRequest,
    responses((status = 204)), tag = "auth")]
pub(crate) async fn logout(
    State(state): State<AuthState>,
    jar: CookieJar,
    Json(body): Json<LogoutRequest>,
) -> Result<(CookieJar, StatusCode), AppError> {
    tracing::info!("logout");
    // Revoke the refresh token if it parses and has the correct type (idempotent on garbage).
    if let Some(rt) = jar.get(RT_COOKIE) {
        if let Ok(claims) = state.verifier.decode::<RefreshClaims>(rt.value()) {
            if claims.token_type == "refresh" {
                state
                    .refresh_tokens
                    .revoke(&claims.jti)
                    .await
                    .map_err(AppError::Internal)?;
            }
        }
    }
    // Denylist the access token jti for its remaining lifetime, if supplied + valid.
    if let Some(at) = body.access_token {
        if let Ok(claims) = state.verifier.decode::<platform::auth::AccessClaims>(&at) {
            let expires_at = chrono::DateTime::<chrono::Utc>::from_timestamp(claims.exp as i64, 0)
                .unwrap_or_else(chrono::Utc::now);
            sqlx::query(
                "insert into revoked_access_token (jti, expires_at) values ($1, $2) \
                 on conflict (jti) do nothing",
            )
            .bind(&claims.jti)
            .bind(expires_at)
            .execute(&state.pool)
            .await
            .map_err(|e| AppError::Internal(e.into()))?;
        }
    }
    let jar = jar.remove(clear_rt_cookie());
    Ok((jar, StatusCode::NO_CONTENT))
}

#[utoipa::path(post, path = "/auth/password/forgot", request_body = ForgotPasswordRequest,
    responses((status = 200)), tag = "auth")]
pub(crate) async fn forgot_password(
    State(state): State<AuthState>,
    CorrelationId(cid): CorrelationId,
    Json(body): Json<ForgotPasswordRequest>,
) -> Result<StatusCode, AppError> {
    // Always 200 (no user enumeration); only act if the account exists.
    if let Some(user) = state
        .users
        .find_by_email(&body.email)
        .await
        .map_err(AppError::Internal)?
    {
        let token = crate::auth::token::generate_token();
        let token_hash = crate::auth::token::hash_token(&token).map_err(AppError::Internal)?;
        let expires_at = chrono::Utc::now() + chrono::Duration::minutes(PASSWORD_RESET_TTL_MINUTES);
        request_password_reset_with_event(
            &state.pool,
            state.publisher.as_ref(),
            user.id,
            &user.email,
            TokenGrant {
                token,
                token_hash,
                expires_at,
            },
            &cid,
        )
        .await
        .map_err(AppError::Internal)?;
        tracing::info!(user_id = user.id, "password reset requested");
    }
    Ok(StatusCode::OK)
}

#[utoipa::path(post, path = "/auth/password/reset", request_body = ResetPasswordRequest,
    responses((status = 200), (status = 400)), tag = "auth")]
pub(crate) async fn reset_password(
    State(state): State<AuthState>,
    Json(body): Json<ResetPasswordRequest>,
) -> Result<StatusCode, AppError> {
    let new_hash = hash_password(&body.new_password).map_err(AppError::Internal)?;
    let ok = state
        .recovery
        .consume_password_reset(&body.token, &new_hash)
        .await
        .map_err(AppError::Internal)?;
    if !ok {
        return Err(AppError::BadRequest("invalid or expired token".into()));
    }
    tracing::info!("password reset completed");
    Ok(StatusCode::OK)
}

#[utoipa::path(post, path = "/auth/email/verify", request_body = VerifyEmailRequest,
    responses((status = 200), (status = 400)), tag = "auth")]
pub(crate) async fn verify_email(
    State(state): State<AuthState>,
    Json(body): Json<VerifyEmailRequest>,
) -> Result<StatusCode, AppError> {
    let ok = state
        .recovery
        .consume_email_verification(&body.token)
        .await
        .map_err(AppError::Internal)?;
    if !ok {
        return Err(AppError::BadRequest("invalid or expired token".into()));
    }
    tracing::info!("email verified");
    Ok(StatusCode::OK)
}

#[utoipa::path(post, path = "/auth/email/verify/resend", request_body = ResendVerificationRequest,
    responses((status = 200)), tag = "auth")]
pub(crate) async fn resend_verification(
    State(state): State<AuthState>,
    CorrelationId(cid): CorrelationId,
    Json(body): Json<ResendVerificationRequest>,
) -> Result<StatusCode, AppError> {
    // Always 200 (no user enumeration). Re-issue only for an existing, still-unverified user.
    if let Some(user) = state
        .users
        .find_by_email(&body.email)
        .await
        .map_err(AppError::Internal)?
    {
        if user.email_verified_at.is_none() {
            let token = crate::auth::token::generate_token();
            let token_hash = crate::auth::token::hash_token(&token).map_err(AppError::Internal)?;
            request_email_verification_with_event(
                &state.pool,
                state.publisher.as_ref(),
                user.id,
                &user.email,
                TokenGrant {
                    token,
                    token_hash,
                    expires_at: chrono::Utc::now()
                        + chrono::Duration::minutes(EMAIL_VERIFICATION_TTL_MINUTES),
                },
                &cid,
            )
            .await
            .map_err(AppError::Internal)?;
            tracing::info!(user_id = user.id, "verification email re-issued");
        }
    }
    Ok(StatusCode::OK)
}

/// Resolve the acting user from either a normal access token or an mfa-token whose
/// token_type is in `allowed` (e.g. ["mfa_enroll"]). Returns (user_id, from_mfa_token).
async fn mfa_user_id(
    state: &AuthState,
    headers: &http::HeaderMap,
    allowed: &[&str],
) -> Result<(i64, bool), AppError> {
    let token = headers
        .get(http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or_else(|| AppError::Unauthorized("missing Bearer token".into()))?;
    // Try an access token first.
    if let Ok(claims) = state.verifier.verify(token) {
        if claims.token_type == "user" {
            if state
                .revocation
                .is_revoked(&claims)
                .await
                .map_err(AppError::Internal)?
            {
                return Err(AppError::Unauthorized("token revoked".into()));
            }
            let id = claims
                .sub
                .strip_prefix("user-")
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| AppError::Unauthorized("bad sub".into()))?;
            return Ok((id, false));
        }
    }
    // Else an mfa-token of an allowed type.
    let claims: MfaTokenClaims = state.verifier.decode(token)?;
    if !allowed.contains(&claims.token_type.as_str()) {
        return Err(AppError::Unauthorized("wrong token for this step".into()));
    }
    let id = claims
        .sub
        .strip_prefix("user-")
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| AppError::Unauthorized("bad sub".into()))?;
    Ok((id, true))
}

fn cipher(state: &AuthState) -> Result<&MfaCipher, AppError> {
    state
        .mfa_config
        .cipher
        .as_deref()
        .ok_or_else(|| AppError::Conflict("MFA is disabled".into()))
}

#[utoipa::path(post, path = "/auth/mfa/setup", responses((status = 200, body = MfaSetupResponse)), tag = "auth")]
pub(crate) async fn mfa_setup(
    State(state): State<AuthState>,
    headers: http::HeaderMap,
) -> Result<Json<MfaSetupResponse>, AppError> {
    let (user_id, _) = mfa_user_id(&state, &headers, &["mfa_enroll"]).await?;
    let user = state
        .users
        .find_by_id(user_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::Unauthorized("user not found".into()))?;
    let secret = state.mfa_verifier.generate_secret();
    let uri = state
        .mfa_verifier
        .provisioning_uri(&secret, &user.email)
        .map_err(AppError::Internal)?;
    let enc = cipher(&state)?
        .encrypt(&secret)
        .map_err(AppError::Internal)?;
    state
        .mfa
        .upsert_unconfirmed_factor(user_id, "totp", &enc)
        .await
        .map_err(AppError::Internal)?;
    tracing::info!(user_id, "mfa setup initiated");
    Ok(Json(MfaSetupResponse {
        provisioning_uri: uri,
        secret,
    }))
}

#[utoipa::path(post, path = "/auth/mfa/confirm", request_body = MfaConfirmRequest,
    responses((status = 200, body = MfaConfirmResponse)), tag = "auth")]
pub(crate) async fn mfa_confirm(
    State(state): State<AuthState>,
    headers: http::HeaderMap,
    jar: CookieJar,
    Json(body): Json<MfaConfirmRequest>,
) -> Result<(CookieJar, Json<MfaConfirmResponse>), AppError> {
    let (user_id, from_mfa_token) = mfa_user_id(&state, &headers, &["mfa_enroll"]).await?;
    let factor = state
        .mfa
        .get_factor(user_id, "totp")
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::BadRequest("no pending factor; call setup first".into()))?;
    let secret = cipher(&state)?
        .decrypt(&factor.secret_encrypted)
        .map_err(AppError::Internal)?;
    if !state
        .mfa_verifier
        .verify(&secret, &body.code, chrono::Utc::now())
    {
        return Err(AppError::Unauthorized("invalid code".into()));
    }
    state
        .mfa
        .confirm_factor(user_id, "totp")
        .await
        .map_err(AppError::Internal)?;

    // fresh recovery codes (shown once)
    let codes = crate::auth::recovery::generate_recovery_codes();
    let hashes: Vec<String> = codes
        .iter()
        .map(|c| crate::auth::recovery::hash_recovery_code(c))
        .collect::<anyhow::Result<_>>()
        .map_err(AppError::Internal)?;
    state
        .mfa
        .store_recovery_codes(user_id, &hashes)
        .await
        .map_err(AppError::Internal)?;

    let (tokens, jar) = if from_mfa_token {
        let user = state
            .users
            .find_by_id(user_id)
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::Unauthorized("user not found".into()))?;
        let (access_response, refresh) =
            issue_session(&state, &user, vec!["pwd".into(), "totp".into()]).await?;
        let jar = jar.add(rt_cookie(refresh, state.issuer.refresh_ttl_seconds()));
        (Some(access_response), jar)
    } else {
        (None, jar) // self-enroll: caller already holds a valid access token
    };
    tracing::info!(user_id, "mfa confirmed");
    Ok((
        jar,
        Json(MfaConfirmResponse {
            recovery_codes: codes,
            tokens,
        }),
    ))
}

const MFA_MAX_ATTEMPTS: i32 = 5;
const MFA_LOCK_MINUTES: i64 = 15;
const PASSWORD_RESET_TTL_MINUTES: i64 = 30;
const EMAIL_VERIFICATION_TTL_MINUTES: i64 = 1440; // 24h

#[utoipa::path(post, path = "/auth/mfa/verify", request_body = MfaVerifyRequest,
    responses((status = 200, body = AccessTokenResponse), (status = 401)), tag = "auth")]
pub(crate) async fn mfa_verify(
    State(state): State<AuthState>,
    headers: http::HeaderMap,
    jar: CookieJar,
    Json(body): Json<MfaVerifyRequest>,
) -> Result<(CookieJar, Json<AccessTokenResponse>), AppError> {
    let (user_id, from_mfa_token) = mfa_user_id(&state, &headers, &["mfa_pending"]).await?;
    if !from_mfa_token {
        return Err(AppError::Unauthorized(
            "an mfa_pending token is required".into(),
        ));
    }
    let factor = state
        .mfa
        .confirmed_factor(user_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::BadRequest("no confirmed factor".into()))?;
    let now = chrono::Utc::now();
    if factor.locked_until.map(|t| t > now).unwrap_or(false) {
        return Err(AppError::Unauthorized(
            "too many attempts; try later".into(),
        ));
    }
    let secret = cipher(&state)?
        .decrypt(&factor.secret_encrypted)
        .map_err(AppError::Internal)?;

    let (ok, amr_factor) = if state.mfa_verifier.verify(&secret, &body.code, now) {
        (true, "totp")
    } else if state
        .mfa
        .consume_recovery_code(user_id, &body.code)
        .await
        .map_err(AppError::Internal)?
    {
        (true, "recovery")
    } else {
        (false, "")
    };

    if !ok {
        let next = factor.failed_attempts + 1;
        let lock =
            (next >= MFA_MAX_ATTEMPTS).then(|| now + chrono::Duration::minutes(MFA_LOCK_MINUTES));
        state
            .mfa
            .record_failed_attempt(factor.id, lock)
            .await
            .map_err(AppError::Internal)?;
        tracing::warn!(user_id, "mfa verify failed");
        return Err(AppError::Unauthorized("invalid code".into()));
    }

    state
        .mfa
        .reset_attempts(factor.id)
        .await
        .map_err(AppError::Internal)?;
    let user = state
        .users
        .find_by_id(user_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::Unauthorized("user not found".into()))?;
    tracing::info!(user_id, amr = amr_factor, "mfa verified");
    let (access_response, refresh) =
        issue_session(&state, &user, vec!["pwd".into(), amr_factor.into()]).await?;
    let jar = jar.add(rt_cookie(refresh, state.issuer.refresh_ttl_seconds()));
    Ok((jar, Json(access_response)))
}

#[utoipa::path(post, path = "/auth/mfa/recovery-codes",
    responses((status = 200, body = [String]), (status = 401)),
    security(("bearer_auth" = [])), tag = "auth")]
pub(crate) async fn mfa_regen_recovery(
    State(state): State<AuthState>,
    Authenticated(claims): Authenticated,
) -> Result<Json<Vec<String>>, AppError> {
    let uid = user_id_from_sub(&claims.sub)?;
    let codes = crate::auth::recovery::generate_recovery_codes();
    let hashes: Vec<String> = codes
        .iter()
        .map(|c| crate::auth::recovery::hash_recovery_code(c))
        .collect::<anyhow::Result<_>>()
        .map_err(AppError::Internal)?;
    state
        .mfa
        .store_recovery_codes(uid, &hashes)
        .await
        .map_err(AppError::Internal)?;
    tracing::info!(user_id = uid, "mfa recovery codes regenerated");
    Ok(Json(codes))
}

#[utoipa::path(get, path = "/auth/mfa",
    responses((status = 200, body = MfaStatusResponse), (status = 401)),
    security(("bearer_auth" = [])), tag = "auth")]
pub(crate) async fn mfa_status(
    State(state): State<AuthState>,
    Authenticated(claims): Authenticated,
) -> Result<Json<MfaStatusResponse>, AppError> {
    let user_id = user_id_from_sub(&claims.sub)?;
    let enabled = state
        .mfa
        .confirmed_factor(user_id)
        .await
        .map_err(AppError::Internal)?
        .is_some();
    Ok(Json(MfaStatusResponse {
        enabled,
        policy: state.mfa_config.policy.as_str().to_string(),
    }))
}

#[utoipa::path(delete, path = "/auth/mfa",
    responses((status = 204), (status = 401), (status = 409)),
    security(("bearer_auth" = [])), tag = "auth")]
pub(crate) async fn mfa_self_disable(
    State(state): State<AuthState>,
    Authenticated(claims): Authenticated,
) -> Result<StatusCode, AppError> {
    if state.mfa_config.policy == platform::config::MfaPolicy::Required {
        return Err(AppError::Conflict(
            "cannot disable MFA under required policy".into(),
        ));
    }
    let uid = user_id_from_sub(&claims.sub)?;
    state
        .mfa
        .delete_factors(uid)
        .await
        .map_err(AppError::Internal)?;
    state
        .mfa
        .delete_recovery_codes(uid)
        .await
        .map_err(AppError::Internal)?;
    tracing::info!(user_id = uid, "mfa self-disabled");
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/admin/users/{id}/mfa/reset",
    params(("id" = i64, Path,)),
    responses((status = 204), (status = 401), (status = 403)),
    security(("bearer_auth" = [])), tag = "admin")]
pub(crate) async fn admin_mfa_reset(
    State(state): State<AuthState>,
    Authenticated(claims): Authenticated,
    CorrelationId(cid): CorrelationId,
    Path(target): Path<i64>,
) -> Result<StatusCode, AppError> {
    require_scope(&claims, "admin")?;
    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|e| AppError::Internal(e.into()))?;
    sqlx::query("delete from auth_mfa_factor where user_id = $1")
        .bind(target)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::Internal(e.into()))?;
    sqlx::query("delete from auth_mfa_recovery_code where user_id = $1")
        .bind(target)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::Internal(e.into()))?;
    let admin_id = user_id_from_sub(&claims.sub)?;
    state
        .publisher
        .publish(
            &mut tx,
            platform::events::NewEvent {
                event_type: "user.mfa_reset".into(),
                aggregate_id: target.to_string(),
                payload: serde_json::json!({ "admin_user_id": admin_id, "target_user_id": target }),
                correlation_id: cid.clone(),
            },
        )
        .await
        .map_err(AppError::Internal)?;
    tx.commit()
        .await
        .map_err(|e| AppError::Internal(e.into()))?;
    tracing::warn!(
        admin_user_id = admin_id,
        target_user_id = target,
        "mfa reset by admin"
    );
    Ok(StatusCode::NO_CONTENT)
}

fn user_id_from_sub(sub: &str) -> Result<i64, AppError> {
    sub.strip_prefix("user-")
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| AppError::Unauthorized("bad sub".into()))
}

#[utoipa::path(get, path = "/scopes",
    responses((status = 200, body = [ScopeRow]), (status = 401), (status = 403)),
    security(("bearer_auth" = [])), tag = "admin")]
pub(crate) async fn list_scopes(
    State(state): State<AuthState>,
    Authenticated(claims): Authenticated,
) -> Result<Json<Vec<crate::models::ScopeRow>>, AppError> {
    require_scope(&claims, "admin")?;
    let catalog = state
        .scopes
        .list_catalog()
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(catalog))
}

#[utoipa::path(get, path = "/users",
    responses((status = 200, body = [UserWithScopes]), (status = 401), (status = 403)),
    security(("bearer_auth" = [])), tag = "admin")]
pub(crate) async fn list_users(
    State(state): State<AuthState>,
    Authenticated(claims): Authenticated,
) -> Result<Json<Vec<UserWithScopes>>, AppError> {
    require_scope(&claims, "admin")?;
    let rows = state
        .scopes
        .list_users_with_scopes()
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(
        rows.into_iter()
            .map(|(u, scopes)| UserWithScopes {
                id: u.id,
                email: u.email,
                scopes,
            })
            .collect(),
    ))
}

#[utoipa::path(get, path = "/users/{id}/scopes",
    params(("id" = i64, Path,)),
    responses((status = 200, body = [String]), (status = 401), (status = 403)),
    security(("bearer_auth" = [])), tag = "admin")]
pub(crate) async fn get_user_scopes(
    State(state): State<AuthState>,
    Authenticated(claims): Authenticated,
    Path(id): Path<i64>,
) -> Result<Json<Vec<String>>, AppError> {
    require_scope(&claims, "admin")?;
    let scopes = state
        .users
        .scope_names(id)
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(scopes))
}

#[utoipa::path(put, path = "/users/{id}/scopes",
    params(("id" = i64, Path,)), request_body = SetScopesRequest,
    responses((status = 204), (status = 401), (status = 403)),
    security(("bearer_auth" = [])), tag = "admin")]
pub(crate) async fn set_user_scopes(
    State(state): State<AuthState>,
    Authenticated(claims): Authenticated,
    Path(id): Path<i64>,
    Json(body): Json<SetScopesRequest>,
) -> Result<StatusCode, AppError> {
    require_scope(&claims, "admin")?;
    state
        .scopes
        .replace_user_scopes(id, &body.scopes)
        .await
        .map_err(AppError::Internal)?;
    tracing::info!(target_user = id, "user scopes replaced");
    Ok(StatusCode::NO_CONTENT)
}

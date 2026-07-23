# Account Recovery (Password Reset + Email Verification) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add self-service password reset and email verification to `domain-auth`, delivering tokens through the existing outbox → notification pipeline (admin-visible until a real email provider exists), with config-gated login enforcement of verification (default OFF).

**Architecture:** `domain-auth` gains public HTTP endpoints and a `RecoveryRepository` port; tokens are random, stored **bcrypt-hashed**, short-TTL and single-use (mirroring the MFA recovery-code model). Token delivery is event-driven: `domain-auth` publishes `user.password_reset_requested` / `user.email_verification_requested` in the same DB transaction as the token insert; `domain-notification` consumes each via its own `Subscriber` (one subscriber = one event type), renders a dedicated handlebars template, and records a `sent_notification`. No new crate dependency; the notification domain re-derives payloads locally.

**Tech Stack:** Rust (axum, sqlx runtime API, bcrypt, chrono, utoipa), Postgres, React 19 + Vite + TS + Tailwind + shadcn, vitest + msw.

## Global Constraints

Every task's requirements implicitly include this section.

- **sqlx runtime query API only** — `sqlx::query`, `sqlx::query_as`, `.bind(...)`. NEVER the `query!`/`query_as!` compile-time macros (the crate must build without a live DB).
- **No user enumeration** — `POST /auth/password/forgot` and `POST /auth/email/verify/resend` return `200 OK` regardless of whether the email exists.
- **Single-use, short-TTL, hashed tokens** — random token, stored bcrypt-hashed (never plaintext at rest), atomic consume via `update ... where id = $1 and used_at is null` guarded by `rows_affected() == 1`. TTLs: password reset **30 min**, email verification **24 h (1440 min)**.
- **Verification enforcement policy default `Off`** — `EmailVerificationPolicy { Off, Optional, Required }`, `#[default] Off`. Only `Required` blocks unverified login.
- **Event-driven delivery, cycle-free** — publisher depends only on the plain `Routes` table (event_type → subscriber-name); keep every subscriber's registration in `crates/app/src/state.rs` in sync with the `routes()` entry. `domain-notification` MUST NOT depend on `domain-auth`.
- **Event type strings (exact):** `user.password_reset_requested`, `user.email_verification_requested`.
- **Endpoint paths (exact):** `POST /auth/password/forgot`, `POST /auth/password/reset`, `POST /auth/email/verify`, `POST /auth/email/verify/resend`.
- **Migrations start at `0009`** (current max is `0008_notification_subject.sql`): `0009_password_reset.sql`, `0010_email_verification.sql`.
- **`sent_notification.subject`** column exists (migration 0008) and MUST be set on every recorded row.
- **fmt + clippy clean** before every commit: `cargo fmt --all` and `cargo clippy --all-targets -- -D warnings` both clean.
- **Rust test DB env** (prepend for every `cargo test` that hits Postgres):
  `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres`
- **Web checks:** `CI=true npm --prefix web run lint`, `CI=true npm --prefix web run build`, `CI=true npm --prefix web run test`.
- **Commit trailer** on every commit:
  `Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>`

---

## Task 1: Config policy, migrations, and `email_verified_at` on the User model

**Files:**
- Modify: `crates/platform/src/config.rs`
- Create: `migrations/0009_password_reset.sql`
- Create: `migrations/0010_email_verification.sql`
- Modify: `crates/domain-auth/src/models.rs`
- Modify: `crates/domain-auth/src/ports/postgres.rs` (the `USER_COLS` constant only)

**Interfaces:**
- Produces (for later tasks):
  - `platform::config::EmailVerificationPolicy` — `enum { Off, Optional, Required }`, `#[default] Off`, `impl FromStr`, `fn as_str(&self) -> &'static str`.
  - `platform::config::AuthSettings::email_verification_policy(&self) -> EmailVerificationPolicy`.
  - `domain_auth::models::User.email_verified_at: Option<chrono::DateTime<chrono::Utc>>` (null = unverified).
  - Tables `password_reset` and `email_verification`, plus column `auth_user.email_verified_at`.

- [ ] **Step 1: Write the failing config test**

Add to the `#[cfg(test)] mod tests` block in `crates/platform/src/config.rs`:

```rust
    #[test]
    fn email_verification_policy_parses_and_defaults_off() {
        assert!(matches!(
            "off".parse::<EmailVerificationPolicy>().unwrap(),
            EmailVerificationPolicy::Off
        ));
        assert!(matches!(
            "optional".parse::<EmailVerificationPolicy>().unwrap(),
            EmailVerificationPolicy::Optional
        ));
        assert!(matches!(
            "required".parse::<EmailVerificationPolicy>().unwrap(),
            EmailVerificationPolicy::Required
        ));
        assert!(matches!(
            EmailVerificationPolicy::default(),
            EmailVerificationPolicy::Off
        ));
        assert!("bogus".parse::<EmailVerificationPolicy>().is_err());
        assert_eq!(EmailVerificationPolicy::Off.as_str(), "off");
    }
```

- [ ] **Step 2: Run it to verify it fails**

Run: `cargo test -p platform config::tests::email_verification_policy_parses_and_defaults_off`
Expected: FAIL to compile — `cannot find type EmailVerificationPolicy in this scope`.

- [ ] **Step 3: Add the policy enum + settings plumbing**

In `crates/platform/src/config.rs`, add the enum right after the `MfaPolicy` `FromStr` impl (before `fn default_mfa_policy`):

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmailVerificationPolicy {
    #[default]
    Off,
    Optional,
    Required,
}

impl EmailVerificationPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            EmailVerificationPolicy::Off => "off",
            EmailVerificationPolicy::Optional => "optional",
            EmailVerificationPolicy::Required => "required",
        }
    }
}

impl std::str::FromStr for EmailVerificationPolicy {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> anyhow::Result<EmailVerificationPolicy> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(EmailVerificationPolicy::Off),
            "optional" => Ok(EmailVerificationPolicy::Optional),
            "required" => Ok(EmailVerificationPolicy::Required),
            other => {
                anyhow::bail!("invalid email_verification_policy '{other}' (off|optional|required)")
            }
        }
    }
}

fn default_email_verification_policy() -> String {
    "off".to_string()
}
```

In the `AuthSettings` struct, add this field after `mfa_encryption_key_base32`:

```rust
    #[serde(default = "default_email_verification_policy")]
    pub email_verification_policy: String,
```

In `impl AuthSettings`, add this method after `mfa_policy`:

```rust
    pub fn email_verification_policy(&self) -> EmailVerificationPolicy {
        self.email_verification_policy
            .parse()
            .unwrap_or(EmailVerificationPolicy::Off)
    }
```

In the test module's `fn auth(...)` helper, add this field to the `AuthSettings { ... }` literal (after `mfa_encryption_key_base32: String::new(),`):

```rust
            email_verification_policy: "off".into(),
```

- [ ] **Step 4: Run it to verify it passes**

Run: `cargo test -p platform config::tests`
Expected: PASS (all config tests, including the new one).

- [ ] **Step 5: Create migration 0009**

Create `migrations/0009_password_reset.sql`:

```sql
create table password_reset (
    id         bigserial   primary key,
    user_id    bigint      not null references auth_user (id),
    token_hash text        not null,
    expires_at timestamptz not null,
    used_at    timestamptz,
    created_at timestamptz not null default now()
);
create index password_reset_user_idx on password_reset (user_id);
```

- [ ] **Step 6: Create migration 0010**

Create `migrations/0010_email_verification.sql`:

```sql
alter table auth_user add column email_verified_at timestamptz;

create table email_verification (
    id         bigserial   primary key,
    user_id    bigint      not null references auth_user (id),
    token_hash text        not null,
    expires_at timestamptz not null,
    used_at    timestamptz,
    created_at timestamptz not null default now()
);
create index email_verification_user_idx on email_verification (user_id);
```

- [ ] **Step 7: Add `email_verified_at` to the User model + `USER_COLS`**

In `crates/domain-auth/src/models.rs`, add the field to `struct User` after `created_by_cid`:

```rust
    pub email_verified_at: Option<chrono::DateTime<chrono::Utc>>,
```

In `crates/domain-auth/src/ports/postgres.rs`, change the `USER_COLS` constant to include the new column (order must match the `User` struct field order):

```rust
const USER_COLS: &str =
    "id, email, password_hash, tokens_valid_from, created_at, created_by_cid, email_verified_at";
```

- [ ] **Step 8: Verify the workspace still builds + existing auth tests pass**

Run: `cargo build -p domain-auth`
Expected: builds clean.

Run: `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres cargo test -p domain-auth --test http`
Expected: PASS (the `register_then_login` / `register_persists_refresh_token` tests still pass with the new column defaulting to null).

- [ ] **Step 9: fmt + clippy + commit**

Run: `cargo fmt --all && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add crates/platform/src/config.rs migrations/0009_password_reset.sql migrations/0010_email_verification.sql crates/domain-auth/src/models.rs crates/domain-auth/src/ports/postgres.rs
git commit -m "feat(auth): email-verification policy config + recovery migrations + email_verified_at

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 2: Token helper, `RecoveryRepository` port, `AuthState` wiring, and the password-reset flow

**Files:**
- Create: `crates/domain-auth/src/auth/token.rs`
- Modify: `crates/domain-auth/src/auth/mod.rs`
- Modify: `crates/domain-auth/src/ports/repository.rs`
- Modify: `crates/domain-auth/src/ports/mod.rs`
- Modify: `crates/domain-auth/src/ports/postgres.rs`
- Modify: `crates/domain-auth/src/ports/dto.rs`
- Modify: `crates/domain-auth/src/ports/http.rs`
- Modify: `crates/app/src/state.rs` (`Resources`, `build_resources`, `auth_state`)
- Modify (add two fields to each `AuthState { ... }` literal): `crates/domain-auth/tests/http.rs`, `crates/domain-auth/tests/mfa.rs`, `crates/domain-auth/tests/admin.rs`, `crates/domain-auth/tests/refresh_logout.rs`, `crates/app/tests/api_router.rs`, `crates/app/tests/auth_e2e.rs`, `crates/app/tests/cid_lineage_e2e.rs`, `crates/app/tests/account_me_e2e.rs`, `crates/app/tests/notification_e2e.rs`
- Create (test): `crates/domain-auth/tests/recovery.rs`

**Interfaces:**
- Consumes (from Task 1): `platform::config::EmailVerificationPolicy`; `domain_auth::models::User.email_verified_at`; the `password_reset` table.
- Produces:
  - `domain_auth::auth::token::{generate_token, hash_token, verify_token}` —
    `fn generate_token() -> String`, `fn hash_token(token: &str) -> anyhow::Result<String>`, `fn verify_token(hash: &str, token: &str) -> bool`.
  - `domain_auth::ports::repository::RecoveryRepository` (trait, `Send + Sync`):
    - `async fn consume_password_reset(&self, token: &str, new_password_hash: &str) -> anyhow::Result<bool>`
    - `async fn consume_email_verification(&self, token: &str) -> anyhow::Result<bool>`
  - `domain_auth::ports::postgres::TokenGrant { pub token: String, pub token_hash: String, pub expires_at: chrono::DateTime<chrono::Utc> }`.
  - `domain_auth::ports::postgres::request_password_reset_with_event(pool: &platform::db::Db, publisher: &dyn platform::events::EventPublisher, user_id: i64, email: &str, grant: TokenGrant, cid: &str) -> anyhow::Result<()>`.
  - `domain_auth::ports::postgres::request_email_verification_with_event(pool: &Db, publisher: &dyn EventPublisher, user_id: i64, email: &str, grant: TokenGrant, cid: &str) -> anyhow::Result<()>` (used by Task 3's resend; defined here alongside the shared helper).
  - New `AuthState` fields: `pub recovery: std::sync::Arc<dyn RecoveryRepository>`, `pub email_verification_policy: platform::config::EmailVerificationPolicy`.
  - DTOs: `ForgotPasswordRequest { email: String }`, `ResetPasswordRequest { token: String, new_password: String }`.
  - HTTP handlers `forgot_password`, `reset_password` at `POST /auth/password/forgot`, `POST /auth/password/reset`.

- [ ] **Step 1: Write the failing token-helper test**

Create `crates/domain-auth/src/auth/token.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_unique_urlsafe_tokens() {
        let a = generate_token();
        let b = generate_token();
        assert_ne!(a, b);
        assert!(a.len() >= 24);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn hash_then_verify() {
        let token = generate_token();
        let hash = hash_token(&token).unwrap();
        assert!(verify_token(&hash, &token));
        assert!(!verify_token(&hash, "not-the-token"));
    }
}
```

- [ ] **Step 2: Run it to verify it fails**

Run: `cargo test -p domain-auth --lib auth::token`
Expected: FAIL to compile — `cannot find function generate_token`.

- [ ] **Step 3: Implement the token helper**

Prepend to `crates/domain-auth/src/auth/token.rs` (above the test module):

```rust
use crate::auth::password::{hash_password, verify_password};
use totp_rs::Secret;

/// A random single-use token: ~160 bits of entropy, URL-safe (lowercased base32
/// alphanumerics). Short enough to bcrypt-hash (< 72 bytes) like a recovery code.
pub fn generate_token() -> String {
    let raw = Secret::generate_secret()
        .to_encoded()
        .to_string()
        .to_lowercase();
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(32)
        .collect()
}

/// Bcrypt-hash a token for storage at rest.
pub fn hash_token(token: &str) -> anyhow::Result<String> {
    hash_password(token)
}

/// Constant-time-ish bcrypt compare of a plaintext token against a stored hash.
pub fn verify_token(hash: &str, token: &str) -> bool {
    verify_password(hash, token)
}
```

Register the module: in `crates/domain-auth/src/auth/mod.rs` add (keep alphabetical grouping near `password`/`recovery`):

```rust
pub mod token;
```

- [ ] **Step 4: Run it to verify it passes**

Run: `cargo test -p domain-auth --lib auth::token`
Expected: PASS.

- [ ] **Step 5: Add the `RecoveryRepository` trait + a failing repo test**

In `crates/domain-auth/src/ports/repository.rs`, append:

```rust
#[async_trait::async_trait]
pub trait RecoveryRepository: Send + Sync {
    /// Consume a valid, unexpired, unused password-reset token: set the new
    /// password hash and bump `tokens_valid_from`, atomically. Returns true iff a
    /// matching token was found and consumed.
    async fn consume_password_reset(
        &self,
        token: &str,
        new_password_hash: &str,
    ) -> anyhow::Result<bool>;
    /// Consume a valid, unexpired, unused email-verification token: mark the user
    /// verified (`email_verified_at = now()`). Returns true iff consumed.
    async fn consume_email_verification(&self, token: &str) -> anyhow::Result<bool>;
}
```

Export it: in `crates/domain-auth/src/ports/mod.rs` change the `pub use repository::{...}` line to include `RecoveryRepository`:

```rust
pub use repository::{
    MfaFactor, MfaRepository, RecoveryRepository, RefreshTokenRepository, ScopeRepository,
    UserRepository,
};
```

Create `crates/domain-auth/tests/recovery.rs` with a first failing test (repo-level; no HTTP yet):

```rust
use chrono::{Duration, Utc};
use domain_auth::auth::password::{hash_password, verify_password};
use domain_auth::auth::token::{generate_token, hash_token};
use domain_auth::ports::postgres::PostgresUserRepository;
use domain_auth::ports::RecoveryRepository;
use std::sync::Arc;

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
```

- [ ] **Step 6: Run it to verify it fails**

Run: `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres cargo test -p domain-auth --test recovery`
Expected: FAIL to compile — `RecoveryRepository` is not implemented for `PostgresUserRepository`.

- [ ] **Step 7: Implement `RecoveryRepository` for `PostgresUserRepository` + the event helpers**

In `crates/domain-auth/src/ports/postgres.rs`, add the `RecoveryRepository` impl (place after the `MfaRepository` impl block):

```rust
use crate::ports::repository::RecoveryRepository;

#[async_trait::async_trait]
impl RecoveryRepository for PostgresUserRepository {
    async fn consume_password_reset(
        &self,
        token: &str,
        new_password_hash: &str,
    ) -> anyhow::Result<bool> {
        let rows: Vec<(i64, i64, String)> = sqlx::query_as(
            "select id, user_id, token_hash from password_reset \
             where used_at is null and expires_at > now()",
        )
        .fetch_all(&self.pool)
        .await?;
        for (id, user_id, hash) in rows {
            if crate::auth::token::verify_token(&hash, token) {
                let mut tx = self.pool.begin().await?;
                let res = sqlx::query(
                    "update password_reset set used_at = now() where id = $1 and used_at is null",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                if res.rows_affected() != 1 {
                    // Lost a race; another request consumed it. Keep scanning.
                    tx.rollback().await?;
                    continue;
                }
                sqlx::query(
                    "update auth_user set password_hash = $1, tokens_valid_from = now() where id = $2",
                )
                .bind(new_password_hash)
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn consume_email_verification(&self, token: &str) -> anyhow::Result<bool> {
        let rows: Vec<(i64, i64, String)> = sqlx::query_as(
            "select id, user_id, token_hash from email_verification \
             where used_at is null and expires_at > now()",
        )
        .fetch_all(&self.pool)
        .await?;
        for (id, user_id, hash) in rows {
            if crate::auth::token::verify_token(&hash, token) {
                let mut tx = self.pool.begin().await?;
                let res = sqlx::query(
                    "update email_verification set used_at = now() where id = $1 and used_at is null",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                if res.rows_affected() != 1 {
                    tx.rollback().await?;
                    continue;
                }
                sqlx::query("update auth_user set email_verified_at = now() where id = $1")
                    .bind(user_id)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}
```

Still in `crates/domain-auth/src/ports/postgres.rs`, add the `TokenGrant` struct + the shared insert-and-publish helpers at the end of the file:

```rust
/// A freshly minted single-use token: `token` (plaintext, delivered in the event
/// payload) + its `token_hash` (stored at rest) + `expires_at`.
pub struct TokenGrant {
    pub token: String,
    pub token_hash: String,
    pub expires_at: DateTime<Utc>,
}

async fn insert_password_reset_and_publish(
    conn: &mut sqlx::PgConnection,
    publisher: &dyn EventPublisher,
    user_id: i64,
    email: &str,
    grant: &TokenGrant,
    cid: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "insert into password_reset (user_id, token_hash, expires_at) values ($1, $2, $3)",
    )
    .bind(user_id)
    .bind(&grant.token_hash)
    .bind(grant.expires_at)
    .execute(&mut *conn)
    .await?;
    publisher
        .publish(
            conn,
            NewEvent {
                event_type: "user.password_reset_requested".into(),
                aggregate_id: user_id.to_string(),
                payload: serde_json::json!({
                    "auth_user_id": user_id,
                    "email": email,
                    "token": grant.token,
                }),
                correlation_id: cid.to_string(),
            },
        )
        .await?;
    Ok(())
}

pub(crate) async fn insert_email_verification_and_publish(
    conn: &mut sqlx::PgConnection,
    publisher: &dyn EventPublisher,
    user_id: i64,
    email: &str,
    grant: &TokenGrant,
    cid: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "insert into email_verification (user_id, token_hash, expires_at) values ($1, $2, $3)",
    )
    .bind(user_id)
    .bind(&grant.token_hash)
    .bind(grant.expires_at)
    .execute(&mut *conn)
    .await?;
    publisher
        .publish(
            conn,
            NewEvent {
                event_type: "user.email_verification_requested".into(),
                aggregate_id: user_id.to_string(),
                payload: serde_json::json!({
                    "auth_user_id": user_id,
                    "email": email,
                    "token": grant.token,
                }),
                correlation_id: cid.to_string(),
            },
        )
        .await?;
    Ok(())
}

/// Store a password-reset token and enqueue its delivery event in one transaction.
pub async fn request_password_reset_with_event(
    pool: &Db,
    publisher: &dyn EventPublisher,
    user_id: i64,
    email: &str,
    grant: TokenGrant,
    cid: &str,
) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    insert_password_reset_and_publish(&mut tx, publisher, user_id, email, &grant, cid).await?;
    tx.commit().await?;
    Ok(())
}

/// Store an email-verification token and enqueue its delivery event in one transaction.
pub async fn request_email_verification_with_event(
    pool: &Db,
    publisher: &dyn EventPublisher,
    user_id: i64,
    email: &str,
    grant: TokenGrant,
    cid: &str,
) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    insert_email_verification_and_publish(&mut tx, publisher, user_id, email, &grant, cid).await?;
    tx.commit().await?;
    Ok(())
}
```

Note: `DateTime`, `Utc`, `EventPublisher`, `NewEvent`, `Db` are already imported at the top of `postgres.rs`.

- [ ] **Step 8: Run the repo test to verify it passes**

Run: `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres cargo test -p domain-auth --test recovery`
Expected: PASS (both repo tests).

- [ ] **Step 9: Add the two `AuthState` fields + wire `Resources`/`auth_state`**

In `crates/domain-auth/src/ports/http.rs`, add to `struct AuthState` (after `mfa_config: MfaConfig,`):

```rust
    pub recovery: Arc<dyn crate::ports::RecoveryRepository>,
    pub email_verification_policy: platform::config::EmailVerificationPolicy,
```

In `crates/app/src/state.rs`:
- add `use platform::config::{EmailVerificationPolicy, MfaPolicy, Settings};` (extend the existing `platform::config` import to include `EmailVerificationPolicy`).
- add a field to `struct Resources` (after `mfa_cipher`): `pub email_verification_policy: EmailVerificationPolicy,`.
- in `build_resources`, after `let mfa_policy = settings.auth.mfa_policy();` add:
  `let email_verification_policy = settings.auth.email_verification_policy();`
  and add `email_verification_policy,` to the returned `Resources { ... }` literal.
- in `auth_state`, add to the `AuthState { ... }` literal (after `mfa_config: MfaConfig { ... },`):

```rust
        recovery: repo.clone(),
        email_verification_policy: res.email_verification_policy,
```

- [ ] **Step 10: Update every other `AuthState { ... }` literal**

Add these two lines at the end of each `AuthState { ... }` literal (after its `mfa_config: ...` entry). Use the repository variable already in scope in each file (`repo` in the domain-auth test helpers; `user_repo` in `notification_e2e.rs` — check the local variable name in the others and use it):

```rust
        recovery: repo.clone(),
        email_verification_policy: platform::config::EmailVerificationPolicy::Off,
```

Files (grep each for `AuthState {` to find the literal; there is exactly one literal per file except `mfa.rs`, which has one in `state_with_revocation`):
`crates/domain-auth/tests/http.rs`, `crates/domain-auth/tests/mfa.rs`, `crates/domain-auth/tests/admin.rs`, `crates/domain-auth/tests/refresh_logout.rs`, `crates/app/tests/api_router.rs`, `crates/app/tests/auth_e2e.rs`, `crates/app/tests/cid_lineage_e2e.rs`, `crates/app/tests/account_me_e2e.rs`, `crates/app/tests/notification_e2e.rs`.
(In `notification_e2e.rs` and any file whose repo var is `user_repo`, use `recovery: user_repo.clone(),`.)

- [ ] **Step 11: Write the failing forgot/reset HTTP tests**

Append to `crates/domain-auth/tests/recovery.rs` (add the imports at the top of the file: `use axum::body::Body;`, `use axum::http::{Request, StatusCode};`, `use domain_auth::ports::http::{router, AuthState, MfaConfig};`, `use domain_auth::auth::jwt::JwtIssuer;`, `use http_body_util::BodyExt;`, `use platform::events::{OutboxPublisher, Routes};`, `use platform::metrics::Metrics;`, `use tower::ServiceExt;`, and the PEM consts):

```rust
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
                .add("user.password_reset_requested", "notification.on-password-reset-requested")
                .add("user.email_verification_requested", "notification.on-email-verification-requested"),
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
    assert!(hash.starts_with("$2"), "token stored bcrypt-hashed, not plaintext");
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
```

- [ ] **Step 12: Run to verify they fail**

Run: `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres cargo test -p domain-auth --test recovery`
Expected: FAIL to compile — no routes `/auth/password/forgot` / `/auth/password/reset` and DTOs missing.

- [ ] **Step 13: Add DTOs**

In `crates/domain-auth/src/ports/dto.rs`, append:

```rust
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ForgotPasswordRequest {
    pub email: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ResetPasswordRequest {
    pub token: String,
    pub new_password: String,
}
```

- [ ] **Step 14: Add the handlers + routes**

In `crates/domain-auth/src/ports/http.rs`:

Extend the `use crate::ports::dto::{...}` import to include `ForgotPasswordRequest, ResetPasswordRequest`.
Extend the `use crate::ports::postgres::...` import to also bring in `request_password_reset_with_event` and `TokenGrant` (and, for Task 3, `request_email_verification_with_event`):

```rust
use crate::ports::postgres::{
    register_user_with_event, request_email_verification_with_event,
    request_password_reset_with_event, TokenGrant,
};
```

Add the TTL constants near `MFA_MAX_ATTEMPTS`:

```rust
const PASSWORD_RESET_TTL_MINUTES: i64 = 30;
const EMAIL_VERIFICATION_TTL_MINUTES: i64 = 1440; // 24h
```

Add both routes to `pub fn router` (after the `/auth/logout` route):

```rust
        .route("/auth/password/forgot", post(forgot_password))
        .route("/auth/password/reset", post(reset_password))
```

Add the handlers (place after `logout`):

```rust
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
```

- [ ] **Step 15: Run to verify they pass**

Run: `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres cargo test -p domain-auth --test recovery`
Expected: PASS (all recovery tests).

- [ ] **Step 16: Full auth + app build/test**

Run: `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres cargo test -p domain-auth -p app`
Expected: PASS (the `AuthState` literal updates keep all existing tests green).

- [ ] **Step 17: fmt + clippy + commit**

Run: `cargo fmt --all && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add crates/domain-auth crates/app/src/state.rs crates/app/tests
git commit -m "feat(auth): password-reset flow (forgot/reset) with hashed single-use tokens + outbox event

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 3: Email-verification flow (register emits event + unverified, verify/resend endpoints, login enforcement)

**Files:**
- Modify: `crates/domain-auth/src/ports/postgres.rs` (`register_user_with_event` signature + body)
- Modify: `crates/domain-auth/src/ports/dto.rs`
- Modify: `crates/domain-auth/src/ports/http.rs`
- Create (test): `crates/domain-auth/tests/email_verification.rs`

**Interfaces:**
- Consumes (from Task 2): `TokenGrant`, `insert_email_verification_and_publish` (via `register_user_with_event`), `request_email_verification_with_event`, `RecoveryRepository::consume_email_verification`, the `AuthState.recovery` + `AuthState.email_verification_policy` fields, `EMAIL_VERIFICATION_TTL_MINUTES`.
- Produces:
  - `register_user_with_event(pool, publisher, new, default_scopes, verification: TokenGrant, cid) -> anyhow::Result<User>` (now also creates the unverified user's verification token + publishes `user.email_verification_requested` in the same transaction).
  - DTOs: `VerifyEmailRequest { token: String }`, `ResendVerificationRequest { email: String }`.
  - Handlers `verify_email`, `resend_verification` at `POST /auth/email/verify`, `POST /auth/email/verify/resend`.
  - New `LoginResponse` variant `EmailVerificationRequired { email: String }`.

- [ ] **Step 1: Write the failing email-verification tests**

Create `crates/domain-auth/tests/email_verification.rs`:

```rust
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
        publisher: Arc::new(OutboxPublisher::new(
            Routes::new().add(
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
    let res = post(&app, "/auth/register", r#"{"email":"v@x.y","password":"pw"}"#).await;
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
    post(&app, "/auth/register", r#"{"email":"v@x.y","password":"pw"}"#).await;

    // Read the plaintext token straight out of the emitted event payload.
    let token: String = sqlx::query_scalar(
        "select payload->>'token' from outbox_event where event_type = 'user.email_verification_requested'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let ok = post(&app, "/auth/email/verify", &format!(r#"{{"token":"{token}"}}"#)).await;
    assert_eq!(ok.status(), StatusCode::OK);
    let verified: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("select email_verified_at from auth_user where email = 'v@x.y'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(verified.is_some());

    // Reuse fails with 400.
    let again = post(&app, "/auth/email/verify", &format!(r#"{{"token":"{token}"}}"#)).await;
    assert_eq!(again.status(), StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = "../../migrations")]
async fn resend_issues_a_new_token_and_returns_200_for_any_email(pool: sqlx::PgPool) {
    let app = router(state(pool.clone(), EmailVerificationPolicy::Off));
    post(&app, "/auth/register", r#"{"email":"v@x.y","password":"pw"}"#).await;

    let ok = post(&app, "/auth/email/verify/resend", r#"{"email":"v@x.y"}"#).await;
    assert_eq!(ok.status(), StatusCode::OK);
    let n: i64 = sqlx::query_scalar("select count(*) from email_verification")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 2, "register + resend => two verification tokens");

    // Unknown email: still 200, no new row.
    let missing = post(&app, "/auth/email/verify/resend", r#"{"email":"nobody@x.y"}"#).await;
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
    post(&app, "/auth/register", r#"{"email":"v@x.y","password":"pw"}"#).await;

    let res = post(&app, "/auth/login", r#"{"email":"v@x.y","password":"pw"}"#).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = json(res).await;
    assert_eq!(body["status"], "email_verification_required");
    assert_eq!(body["email"], "v@x.y");
}

#[sqlx::test(migrations = "../../migrations")]
async fn login_proceeds_when_policy_off_even_if_unverified(pool: sqlx::PgPool) {
    let app = router(state(pool.clone(), EmailVerificationPolicy::Off));
    post(&app, "/auth/register", r#"{"email":"v@x.y","password":"pw"}"#).await;

    let res = post(&app, "/auth/login", r#"{"email":"v@x.y","password":"pw"}"#).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = json(res).await;
    assert_eq!(body["status"], "authenticated");
}

#[sqlx::test(migrations = "../../migrations")]
async fn login_verified_user_under_required_authenticates(pool: sqlx::PgPool) {
    let app = router(state(pool.clone(), EmailVerificationPolicy::Required));
    post(&app, "/auth/register", r#"{"email":"v@x.y","password":"pw"}"#).await;
    let token: String = sqlx::query_scalar(
        "select payload->>'token' from outbox_event where event_type = 'user.email_verification_requested'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    post(&app, "/auth/email/verify", &format!(r#"{{"token":"{token}"}}"#)).await;

    let res = post(&app, "/auth/login", r#"{"email":"v@x.y","password":"pw"}"#).await;
    let body = json(res).await;
    assert_eq!(body["status"], "authenticated");
}
```

- [ ] **Step 2: Run to verify they fail**

Run: `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres cargo test -p domain-auth --test email_verification`
Expected: FAIL to compile — `register_user_with_event` arity mismatch, missing routes/DTOs, missing `email_verification_required` variant.

- [ ] **Step 3: Extend `register_user_with_event` to create the unverified user + verification token/event**

In `crates/domain-auth/src/ports/postgres.rs`, change the signature and body of `register_user_with_event`. Replace the existing function with:

```rust
/// Insert a user (unverified), seed default scopes, publish `user.registered`, and
/// store + enqueue an email-verification token — all in one transaction.
pub async fn register_user_with_event(
    pool: &Db,
    publisher: &dyn EventPublisher,
    new: NewUser,
    default_scopes: &[&str],
    verification: TokenGrant,
    cid: &str,
) -> anyhow::Result<User> {
    let mut tx = pool.begin().await?;

    let user = sqlx::query_as::<_, User>(&format!(
        "insert into auth_user (email, password_hash, created_by_cid) \
         values ($1, $2, $3) returning {USER_COLS}"
    ))
    .bind(&new.email)
    .bind(&new.password_hash)
    .bind(cid)
    .fetch_one(&mut *tx)
    .await?;

    for scope in default_scopes {
        sqlx::query("insert into user_scope (user_id, scope) values ($1, $2)")
            .bind(user.id)
            .bind(scope)
            .execute(&mut *tx)
            .await?;
    }

    publisher
        .publish(
            &mut tx,
            NewEvent {
                event_type: "user.registered".into(),
                aggregate_id: user.id.to_string(),
                payload: serde_json::json!({
                    "auth_user_id": user.id,
                    "email": user.email,
                }),
                correlation_id: cid.to_string(),
            },
        )
        .await?;

    insert_email_verification_and_publish(
        &mut tx,
        publisher,
        user.id,
        &user.email,
        &verification,
        cid,
    )
    .await?;

    tx.commit().await?;
    Ok(user)
}
```

- [ ] **Step 4: Update the `register` handler to mint the verification grant**

In `crates/domain-auth/src/ports/http.rs`, in `register`, replace the `register_user_with_event(...)` call so it passes a `TokenGrant` (build it just before the call):

```rust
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
```

- [ ] **Step 5: Add the `EmailVerificationRequired` login variant + DTOs**

In `crates/domain-auth/src/ports/dto.rs`, add the variant to `enum LoginResponse` (after `MfaRequired { ... }`):

```rust
    EmailVerificationRequired {
        email: String,
    },
```

Append the two request DTOs:

```rust
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct VerifyEmailRequest {
    pub token: String,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct ResendVerificationRequest {
    pub email: String,
}
```

- [ ] **Step 6: Enforce verification in `login` (before the MFA branch)**

In `crates/domain-auth/src/ports/http.rs`, in `login`, immediately after the `let user = match check_credentials(...) { ... };` block and before `let enabled = state.mfa.confirmed_factor(...)`, insert:

```rust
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
```

(`jar` is the un-mutated `CookieJar` in scope; returning it unchanged is correct — no cookie is set on a challenge.)

- [ ] **Step 7: Add the verify + resend routes and handlers**

Extend the `use crate::ports::dto::{...}` import to include `ResendVerificationRequest, VerifyEmailRequest`.

Add routes to `pub fn router` (after the two password routes from Task 2):

```rust
        .route("/auth/email/verify", post(verify_email))
        .route("/auth/email/verify/resend", post(resend_verification))
```

Add the handlers (place after `reset_password`):

```rust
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
```

- [ ] **Step 8: Run the email-verification tests**

Run: `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres cargo test -p domain-auth --test email_verification`
Expected: PASS (all six tests).

- [ ] **Step 9: Full auth + app suite (register now emits a second event)**

Run: `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres cargo test -p domain-auth -p app`
Expected: PASS. (`notification_e2e` still asserts exactly 1 recorded notification: its `Routes` do not route the verification event, and it never dispatches a verification subscriber.)

- [ ] **Step 10: fmt + clippy + commit**

Run: `cargo fmt --all && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add crates/domain-auth
git commit -m "feat(auth): email verification (register emits event + unverified, verify/resend, login gate under Required)

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 4: Notification templates + subscribers for both new events

**Files:**
- Create: `crates/domain-notification/src/templates/password_reset.txt.hbs`
- Create: `crates/domain-notification/src/templates/email_verification.txt.hbs`
- Modify: `crates/domain-notification/src/ports/templates.rs`
- Modify: `crates/domain-notification/src/ports/events.rs`
- Modify: `crates/app/src/state.rs` (`routes()` + subscriber registration)
- Create (test): none new — extend `crates/domain-notification/tests/subscriber.rs`

**Interfaces:**
- Consumes: the event payloads `{ auth_user_id, email, token }` for `user.password_reset_requested` and `user.email_verification_requested` (Tasks 2–3).
- Produces:
  - Templates `password_reset` and `email_verification` registered in `Templates::new()`.
  - `domain_notification::ports::events::PasswordResetSubscriber` — `Subscriber` with `name() == "notification.on-password-reset-requested"`, `event_type() == "user.password_reset_requested"`.
  - `domain_notification::ports::events::EmailVerificationSubscriber` — `Subscriber` with `name() == "notification.on-email-verification-requested"`, `event_type() == "user.email_verification_requested"`.
  - Both constructed as `::new(repo: Arc<dyn SentNotificationRepository>, notifier: Arc<dyn Notifier>, templates: Arc<Templates>)`.

- [ ] **Step 1: Write failing template tests**

Add to `crates/domain-notification/src/ports/templates.rs` test module:

```rust
    #[test]
    fn renders_password_reset_with_token() {
        let t = Templates::new().unwrap();
        let body = t
            .render(
                "password_reset",
                &serde_json::json!({ "email": "a@b.c", "token": "tok123" }),
            )
            .unwrap();
        assert!(body.contains("a@b.c"));
        assert!(body.contains("tok123"));
    }

    #[test]
    fn renders_email_verification_with_token() {
        let t = Templates::new().unwrap();
        let body = t
            .render(
                "email_verification",
                &serde_json::json!({ "email": "a@b.c", "token": "vtok" }),
            )
            .unwrap();
        assert!(body.contains("a@b.c"));
        assert!(body.contains("vtok"));
    }
```

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p domain-notification --lib templates`
Expected: FAIL — `unknown template: password_reset`.

- [ ] **Step 3: Create the templates + register them**

Create `crates/domain-notification/src/templates/password_reset.txt.hbs`:

```
Hi {{email}},

We received a request to reset your password. Open this link to choose a new one:

  /reset-password?token={{token}}

If you didn't request this, you can safely ignore this message.
```

Create `crates/domain-notification/src/templates/email_verification.txt.hbs`:

```
Hi {{email}},

Please confirm your email address by opening this link:

  /verify-email?token={{token}}
```

In `crates/domain-notification/src/ports/templates.rs`, register both in `Templates::new()` after the `welcome` registration:

```rust
        hb.register_template_string(
            "password_reset",
            include_str!("../templates/password_reset.txt.hbs"),
        )?;
        hb.register_template_string(
            "email_verification",
            include_str!("../templates/email_verification.txt.hbs"),
        )?;
```

- [ ] **Step 4: Run to verify they pass**

Run: `cargo test -p domain-notification --lib templates`
Expected: PASS.

- [ ] **Step 5: Write failing subscriber tests**

Append to `crates/domain-notification/tests/subscriber.rs`:

```rust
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

    sub.handle(&reset_event(20, "reset@x.y", "tok20")).await.unwrap();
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

    sub.handle(&verify_event(21, "verify@x.y", "tok21")).await.unwrap();
    let row = repo.find_by_event_id(21).await.unwrap().unwrap();
    assert_eq!(row.recipient, "verify@x.y");
    assert_eq!(row.template, "email_verification");
    assert_eq!(row.subject, "Verify your email");
    assert!(row.body.contains("tok21"));
}
```

- [ ] **Step 6: Run to verify they fail**

Run: `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres cargo test -p domain-notification --test subscriber`
Expected: FAIL to compile — `PasswordResetSubscriber` / `EmailVerificationSubscriber` not found.

- [ ] **Step 7: Implement the two subscribers**

Append to `crates/domain-notification/src/ports/events.rs`:

```rust
/// Local view of the `user.password_reset_requested` payload (no domain-auth dep).
#[derive(Debug, Deserialize)]
struct PasswordResetRequested {
    #[allow(dead_code)]
    auth_user_id: i64,
    email: String,
    token: String,
}

pub struct PasswordResetSubscriber {
    repo: Arc<dyn SentNotificationRepository>,
    notifier: Arc<dyn Notifier>,
    templates: Arc<Templates>,
}

impl PasswordResetSubscriber {
    pub fn new(
        repo: Arc<dyn SentNotificationRepository>,
        notifier: Arc<dyn Notifier>,
        templates: Arc<Templates>,
    ) -> PasswordResetSubscriber {
        PasswordResetSubscriber {
            repo,
            notifier,
            templates,
        }
    }
}

#[async_trait::async_trait]
impl Subscriber for PasswordResetSubscriber {
    fn name(&self) -> &'static str {
        "notification.on-password-reset-requested"
    }
    fn event_type(&self) -> &'static str {
        "user.password_reset_requested"
    }
    async fn handle(&self, event: &DeliveredEvent) -> anyhow::Result<()> {
        if self.repo.find_by_event_id(event.event_id).await?.is_some() {
            tracing::info!(event_id = event.event_id, "notification already sent; skipping");
            return Ok(());
        }
        let payload: PasswordResetRequested = serde_json::from_value(event.payload.clone())?;
        let body = self.templates.render(
            "password_reset",
            &serde_json::json!({ "email": payload.email, "token": payload.token }),
        )?;
        let subject = "Reset your password";
        let channel = NotificationChannel::Email(payload.email.clone());
        self.notifier.send(&channel, subject, &body).await?;
        let (kind, recipient) = channel.parts();
        self.repo
            .record(NewSentNotification {
                source_event_id: event.event_id,
                template: "password_reset".into(),
                subject: subject.into(),
                channel: kind.into(),
                recipient: recipient.into(),
                body,
                created_by_cid: event.correlation_id.clone(),
            })
            .await?;
        Ok(())
    }
}

/// Local view of the `user.email_verification_requested` payload (no domain-auth dep).
#[derive(Debug, Deserialize)]
struct EmailVerificationRequested {
    #[allow(dead_code)]
    auth_user_id: i64,
    email: String,
    token: String,
}

pub struct EmailVerificationSubscriber {
    repo: Arc<dyn SentNotificationRepository>,
    notifier: Arc<dyn Notifier>,
    templates: Arc<Templates>,
}

impl EmailVerificationSubscriber {
    pub fn new(
        repo: Arc<dyn SentNotificationRepository>,
        notifier: Arc<dyn Notifier>,
        templates: Arc<Templates>,
    ) -> EmailVerificationSubscriber {
        EmailVerificationSubscriber {
            repo,
            notifier,
            templates,
        }
    }
}

#[async_trait::async_trait]
impl Subscriber for EmailVerificationSubscriber {
    fn name(&self) -> &'static str {
        "notification.on-email-verification-requested"
    }
    fn event_type(&self) -> &'static str {
        "user.email_verification_requested"
    }
    async fn handle(&self, event: &DeliveredEvent) -> anyhow::Result<()> {
        if self.repo.find_by_event_id(event.event_id).await?.is_some() {
            tracing::info!(event_id = event.event_id, "notification already sent; skipping");
            return Ok(());
        }
        let payload: EmailVerificationRequested = serde_json::from_value(event.payload.clone())?;
        let body = self.templates.render(
            "email_verification",
            &serde_json::json!({ "email": payload.email, "token": payload.token }),
        )?;
        let subject = "Verify your email";
        let channel = NotificationChannel::Email(payload.email.clone());
        self.notifier.send(&channel, subject, &body).await?;
        let (kind, recipient) = channel.parts();
        self.repo
            .record(NewSentNotification {
                source_event_id: event.event_id,
                template: "email_verification".into(),
                subject: subject.into(),
                channel: kind.into(),
                recipient: recipient.into(),
                body,
                created_by_cid: event.correlation_id.clone(),
            })
            .await?;
        Ok(())
    }
}
```

- [ ] **Step 8: Run to verify they pass**

Run: `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres cargo test -p domain-notification --test subscriber`
Expected: PASS.

- [ ] **Step 9: Wire routes + register the subscribers in the composition root**

In `crates/app/src/state.rs`:

Extend the imports to bring the new subscribers in:

```rust
use domain_notification::ports::events::{
    EmailVerificationSubscriber, NotificationSubscriber, PasswordResetSubscriber,
};
```

Add the two new routes to `fn routes()`:

```rust
fn routes() -> Routes {
    Routes::new()
        .add("user.registered", "account.on-user-registered")
        .add("account.created", "notification.on-account-created")
        .add(
            "user.password_reset_requested",
            "notification.on-password-reset-requested",
        )
        .add(
            "user.email_verification_requested",
            "notification.on-email-verification-requested",
        )
}
```

In `build_resources`, after the existing `registry.register(Arc::new(NotificationSubscriber::new(...)));`, register the two new subscribers (they reuse `notif_repo` and `templates` — clone the Arcs):

```rust
    registry.register(Arc::new(PasswordResetSubscriber::new(
        notif_repo.clone(),
        Arc::new(LogNotifier),
        templates.clone(),
    )));
    registry.register(Arc::new(EmailVerificationSubscriber::new(
        notif_repo.clone(),
        Arc::new(LogNotifier),
        templates.clone(),
    )));
```

Note: the existing `NotificationSubscriber::new(notif_repo, ...)` call moves `notif_repo`; change it to `notif_repo.clone()` so the two new registrations can reuse it. `templates` is already an `Arc`; `.clone()` is cheap.

- [ ] **Step 10: Build + full app suite**

Run: `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres cargo test -p domain-notification -p app`
Expected: PASS.

- [ ] **Step 11: fmt + clippy + commit**

Run: `cargo fmt --all && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add crates/domain-notification crates/app/src/state.rs
git commit -m "feat(notification): password-reset + email-verification templates and subscribers, wired into routes

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 5: OpenAPI regen + SPA (forgot / reset / verify pages, verification-required login screen)

**Files:**
- Modify: `crates/domain-auth/src/openapi.rs`
- Modify: `crates/app/src/openapi.rs` (extend the doc self-test)
- Regenerate: `web/src/api/schema.d.ts` (+ `web/openapi.json`) via `make gen-api`
- Modify: `web/src/api/auth.ts`
- Modify: `web/src/auth/AuthProvider.tsx`
- Modify: `web/src/routes/LoginPage.tsx`
- Modify: `web/src/App.tsx`
- Create: `web/src/routes/ForgotPasswordPage.tsx`
- Create: `web/src/routes/ResetPasswordPage.tsx`
- Create: `web/src/routes/VerifyEmailPage.tsx`
- Create (test): `web/src/routes/ForgotPasswordPage.test.tsx`, `web/src/routes/ResetPasswordPage.test.tsx`, `web/src/routes/VerifyEmailPage.test.tsx`
- Modify (test): `web/src/routes/LoginPage.test.tsx`

**Interfaces:**
- Consumes: the backend endpoints + `LoginResponse::EmailVerificationRequired { email }` (Tasks 2–3).
- Produces (web api client): `forgotPassword(email)`, `resetPassword(token, new_password)`, `verifyEmail(token)`, `resendVerification(email)`; `AuthProvider.LoginChallenge` union; new public SPA routes `/forgot-password`, `/reset-password`, `/verify-email`.

- [ ] **Step 1: Register the new paths/DTOs in the auth OpenAPI doc**

In `crates/domain-auth/src/openapi.rs`, add to `paths(...)` (after `crate::ports::http::logout,`):

```rust
        crate::ports::http::forgot_password,
        crate::ports::http::reset_password,
        crate::ports::http::verify_email,
        crate::ports::http::resend_verification,
```

Add to `components(schemas(...))` (after `crate::ports::dto::LogoutRequest,`):

```rust
        crate::ports::dto::ForgotPasswordRequest,
        crate::ports::dto::ResetPasswordRequest,
        crate::ports::dto::VerifyEmailRequest,
        crate::ports::dto::ResendVerificationRequest,
```

- [ ] **Step 2: Extend the aggregated-doc self-test to assert the new paths**

In `crates/app/src/openapi.rs`, add these entries to the `for path in [ ... ]` array:

```rust
            "/auth/password/forgot",
            "/auth/password/reset",
            "/auth/email/verify",
            "/auth/email/verify/resend",
```

- [ ] **Step 3: Run the OpenAPI test to verify it fails then passes**

Run: `cargo test -p app openapi`
Expected: with paths added in Step 1 it should PASS; if you run before Step 1 it FAILs with `missing path /auth/password/forgot`. Confirm PASS after Steps 1–2.

- [ ] **Step 4: Regenerate the TS schema**

Run: `make gen-api`
Expected: `web/src/api/schema.d.ts` now contains `/auth/password/forgot`, `/auth/password/reset`, `/auth/email/verify`, `/auth/email/verify/resend`, the new request schemas, and a `LoginResponse` member with `status: "email_verification_required"` + `email`.

Sanity check: `grep -c "email_verification_required" web/src/api/schema.d.ts` → expect `>= 1`.

- [ ] **Step 5: Add the api client functions**

Append to `web/src/api/auth.ts`:

```ts
export const forgotPassword = (email: string) =>
  apiFetch<void>("/auth/password/forgot", { method: "POST", body: { email }, auth: false });

export const resetPassword = (token: string, new_password: string) =>
  apiFetch<void>("/auth/password/reset", { method: "POST", body: { token, new_password }, auth: false });

export const verifyEmail = (token: string) =>
  apiFetch<void>("/auth/email/verify", { method: "POST", body: { token }, auth: false });

export const resendVerification = (email: string) =>
  apiFetch<void>("/auth/email/verify/resend", { method: "POST", body: { email }, auth: false });
```

- [ ] **Step 6: Extend `AuthProvider` with the `LoginChallenge` union**

In `web/src/auth/AuthProvider.tsx`:

Replace the `MfaChallenge` interface line with:

```tsx
export interface MfaChallenge { mfa_token: string; purpose: string; factor_types: string[]; }
export type LoginChallenge =
  | ({ type: "mfa" } & MfaChallenge)
  | { type: "verify_email"; email: string };
```

Change the `login` signature in the `AuthCtx` interface to:

```tsx
  login: (email: string, password: string) => Promise<LoginChallenge | null>;
```

Replace the `login` implementation in the `useMemo` value with:

```tsx
    login: async (email, password) => {
      const res = await authApi.login(email, password);
      if (res.status === "authenticated") {
        applyTokens(res.tokens.access_token);
        return null;
      }
      if (res.status === "email_verification_required") {
        return { type: "verify_email", email: res.email };
      }
      return { type: "mfa", mfa_token: res.mfa_token, purpose: res.purpose, factor_types: res.factor_types };
    },
```

- [ ] **Step 7: Rewrite `LoginPage` to handle the verification-required challenge**

Replace the full contents of `web/src/routes/LoginPage.tsx` with:

```tsx
import React, { useState } from "react";
import { Link, useNavigate } from "react-router-dom";
import { toast } from "sonner";
import { useAuth, type LoginChallenge } from "@/auth/AuthProvider";
import { refSuffix } from "@/lib/errors";
import * as mfa from "@/api/mfa";
import { resendVerification } from "@/api/auth";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Card } from "@/components/ui/card";
import { MfaCodeInput } from "@/components/mfa/MfaCodeInput";
import { MfaEnrollWizard } from "@/components/mfa/MfaEnrollWizard";
import { RecoveryCodesDialog } from "@/components/mfa/RecoveryCodesDialog";
import type { components } from "@/api/schema";
type AccessTokenResponse = components["schemas"]["AccessTokenResponse"];

export function LoginPage() {
  const { login, applySession } = useAuth();
  const navigate = useNavigate();
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [challenge, setChallenge] = useState<LoginChallenge | null>(null);
  const [setup, setSetup] = useState<{ provisioning_uri: string; secret: string } | null>(null);
  const [code, setCode] = useState("");
  const [recovery, setRecovery] = useState<{ codes: string[]; tokens: AccessTokenResponse } | null>(null);

  function resetToPassword(msg: string, e?: unknown) {
    toast.error(msg + refSuffix(e));
    setChallenge(null); setSetup(null); setCode("");
  }

  async function onPassword(e: React.FormEvent) {
    e.preventDefault(); setBusy(true);
    let ch: LoginChallenge | null;
    try {
      ch = await login(email, password);
    } catch (e) {
      toast.error("Invalid credentials" + refSuffix(e));
      setBusy(false);
      return;
    }
    if (!ch) { navigate("/"); setBusy(false); return; }
    setChallenge(ch);
    if (ch.type === "mfa" && ch.purpose === "enroll") {
      try {
        const s = await mfa.mfaSetup(ch.mfa_token);
        setSetup(s);
      } catch (e) {
        resetToPassword("Couldn't start MFA setup — please sign in again", e);
      }
    }
    setBusy(false);
  }

  async function onVerify() {
    if (!challenge || challenge.type !== "mfa" || busy) return; setBusy(true);
    try {
      const tokens = await mfa.mfaVerify(code, challenge.mfa_token);
      applySession(tokens); navigate("/");
    } catch (e) { resetToPassword("Code rejected — please sign in again", e); }
    finally { setBusy(false); }
  }

  async function onConfirmEnroll(c: string) {
    if (!challenge || challenge.type !== "mfa" || busy) return; setBusy(true);
    try {
      const res = await mfa.mfaConfirm(c, challenge.mfa_token);
      if (res.tokens) setRecovery({ codes: res.recovery_codes, tokens: res.tokens });
      else resetToPassword("Enrollment succeeded but no session was returned — please sign in again");
    } catch (e) { resetToPassword("Enrollment failed — please sign in again", e); }
    finally { setBusy(false); }
  }

  async function onResendVerification() {
    if (!challenge || challenge.type !== "verify_email" || busy) return; setBusy(true);
    try {
      await resendVerification(challenge.email);
      toast.success("Verification email re-sent");
    } catch (e) { toast.error("Could not resend verification" + refSuffix(e)); }
    finally { setBusy(false); }
  }

  return (
    <div className="mx-auto mt-24 max-w-sm">
      <Card className="p-6">
        {!challenge && (<>
          <h1 className="mb-4 text-xl font-semibold">Sign in</h1>
          <form onSubmit={onPassword} className="space-y-4">
            <div className="space-y-1"><Label htmlFor="email">Email</Label>
              <Input id="email" type="email" value={email} onChange={(e) => setEmail(e.target.value)} required /></div>
            <div className="space-y-1"><Label htmlFor="password">Password</Label>
              <Input id="password" type="password" value={password} onChange={(e) => setPassword(e.target.value)} required /></div>
            <Button type="submit" className="w-full" disabled={busy}>Sign in</Button>
          </form>
          <p className="mt-4 text-sm"><Link to="/forgot-password" className="underline">Forgot password?</Link></p>
          <p className="mt-2 text-sm">No account? <Link to="/register" className="underline">Register</Link></p>
        </>)}

        {challenge?.type === "verify_email" && (<>
          <h1 className="mb-4 text-xl font-semibold">Verify your email</h1>
          <p className="text-sm text-muted-foreground">Please check your email for a verification link before signing in.</p>
          <Button className="mt-4 w-full" disabled={busy} onClick={onResendVerification}>Resend verification email</Button>
        </>)}

        {challenge?.type === "mfa" && challenge.purpose === "verify" && (<>
          <h1 className="mb-4 text-xl font-semibold">Two-factor authentication</h1>
          <div className="space-y-4">
            <MfaCodeInput value={code} onChange={setCode} onSubmit={onVerify} pending={busy} />
            <Button className="w-full" disabled={busy || !code} onClick={onVerify}>Verify</Button>
          </div>
        </>)}

        {challenge?.type === "mfa" && challenge.purpose === "enroll" && !setup && !recovery && (
          <p className="text-sm text-muted-foreground">Setting up two-factor authentication…</p>
        )}

        {challenge?.type === "mfa" && challenge.purpose === "enroll" && setup && !recovery && (<>
          <h1 className="mb-4 text-xl font-semibold">Set up two-factor authentication</h1>
          <MfaEnrollWizard provisioningUri={setup.provisioning_uri} secret={setup.secret} onConfirm={onConfirmEnroll} pending={busy} />
        </>)}

        {recovery && (
          <RecoveryCodesDialog codes={recovery.codes} open onDone={() => { applySession(recovery.tokens); navigate("/"); }} />
        )}
      </Card>
    </div>
  );
}
```

- [ ] **Step 8: Create the three public pages**

Create `web/src/routes/ForgotPasswordPage.tsx`:

```tsx
import React, { useState } from "react";
import { Link } from "react-router-dom";
import { forgotPassword } from "@/api/auth";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Card } from "@/components/ui/card";

export function ForgotPasswordPage() {
  const [email, setEmail] = useState("");
  const [busy, setBusy] = useState(false);
  const [sent, setSent] = useState(false);

  async function onSubmit(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    try {
      await forgotPassword(email);
    } catch {
      /* never reveal errors here — the endpoint is always 200 */
    } finally {
      setBusy(false);
      setSent(true);
    }
  }

  return (
    <div className="mx-auto mt-24 max-w-sm">
      <Card className="p-6">
        <h1 className="mb-4 text-xl font-semibold">Reset your password</h1>
        {sent ? (
          <p className="text-sm text-muted-foreground">
            If that account exists, we sent a reset link.
          </p>
        ) : (
          <form onSubmit={onSubmit} className="space-y-4">
            <div className="space-y-1">
              <Label htmlFor="email">Email</Label>
              <Input id="email" type="email" value={email} onChange={(e) => setEmail(e.target.value)} required />
            </div>
            <Button type="submit" className="w-full" disabled={busy}>Send reset link</Button>
          </form>
        )}
        <p className="mt-4 text-sm"><Link to="/login" className="underline">Back to sign in</Link></p>
      </Card>
    </div>
  );
}
```

Create `web/src/routes/ResetPasswordPage.tsx`:

```tsx
import React, { useState } from "react";
import { Link, useNavigate, useSearchParams } from "react-router-dom";
import { toast } from "sonner";
import { resetPassword } from "@/api/auth";
import { refSuffix } from "@/lib/errors";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Card } from "@/components/ui/card";

export function ResetPasswordPage() {
  const [params] = useSearchParams();
  const token = params.get("token") ?? "";
  const navigate = useNavigate();
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function onSubmit(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await resetPassword(token, password);
      toast.success("Password updated — please sign in");
      navigate("/login");
    } catch (e) {
      setError("This reset link is invalid or has expired." + refSuffix(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="mx-auto mt-24 max-w-sm">
      <Card className="p-6">
        <h1 className="mb-4 text-xl font-semibold">Choose a new password</h1>
        <form onSubmit={onSubmit} className="space-y-4">
          <div className="space-y-1">
            <Label htmlFor="password">New password</Label>
            <Input id="password" type="password" value={password} onChange={(e) => setPassword(e.target.value)} required />
          </div>
          <Button type="submit" className="w-full" disabled={busy || !token}>Update password</Button>
        </form>
        {error && <p className="mt-4 text-sm text-destructive">{error}</p>}
        <p className="mt-4 text-sm"><Link to="/login" className="underline">Back to sign in</Link></p>
      </Card>
    </div>
  );
}
```

Create `web/src/routes/VerifyEmailPage.tsx`:

```tsx
import { useEffect, useState } from "react";
import { Link, useSearchParams } from "react-router-dom";
import { verifyEmail } from "@/api/auth";
import { Card } from "@/components/ui/card";

export function VerifyEmailPage() {
  const [params] = useSearchParams();
  const token = params.get("token") ?? "";
  const [status, setStatus] = useState<"pending" | "ok" | "error">("pending");

  useEffect(() => {
    let active = true;
    if (!token) { setStatus("error"); return; }
    verifyEmail(token)
      .then(() => { if (active) setStatus("ok"); })
      .catch(() => { if (active) setStatus("error"); });
    return () => { active = false; };
  }, [token]);

  return (
    <div className="mx-auto mt-24 max-w-sm">
      <Card className="p-6">
        <h1 className="mb-4 text-xl font-semibold">Email verification</h1>
        {status === "pending" && <p className="text-sm text-muted-foreground">Verifying…</p>}
        {status === "ok" && <p className="text-sm">Your email is verified. You can now sign in.</p>}
        {status === "error" && (
          <p className="text-sm text-destructive">This verification link is invalid or has expired.</p>
        )}
        <p className="mt-4 text-sm"><Link to="/login" className="underline">Go to sign in</Link></p>
      </Card>
    </div>
  );
}
```

- [ ] **Step 9: Register the public routes**

In `web/src/App.tsx`, add the imports:

```tsx
import { ForgotPasswordPage } from "@/routes/ForgotPasswordPage";
import { ResetPasswordPage } from "@/routes/ResetPasswordPage";
import { VerifyEmailPage } from "@/routes/VerifyEmailPage";
```

Add these three routes next to `/login` and `/register` (inside `<Routes>`, above the `RequireAuth` group):

```tsx
        <Route path="/forgot-password" element={<ForgotPasswordPage />} />
        <Route path="/reset-password" element={<ResetPasswordPage />} />
        <Route path="/verify-email" element={<VerifyEmailPage />} />
```

- [ ] **Step 10: Write the frontend tests**

Create `web/src/routes/ForgotPasswordPage.test.tsx`:

```tsx
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { MemoryRouter } from "react-router-dom";
import { describe, expect, it } from "vitest";
import { server } from "@/test/setup";
import { ForgotPasswordPage } from "@/routes/ForgotPasswordPage";

describe("ForgotPasswordPage", () => {
  it("shows the neutral message after submit", async () => {
    server.use(http.post("/api/auth/password/forgot", () => new HttpResponse(null, { status: 200 })));
    render(<MemoryRouter><ForgotPasswordPage /></MemoryRouter>);
    await userEvent.type(screen.getByLabelText(/email/i), "a@b.c");
    await userEvent.click(screen.getByRole("button", { name: /send reset link/i }));
    await waitFor(() =>
      expect(screen.getByText(/if that account exists/i)).toBeInTheDocument(),
    );
  });
});
```

Create `web/src/routes/ResetPasswordPage.test.tsx`:

```tsx
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { describe, expect, it } from "vitest";
import { server } from "@/test/setup";
import { ResetPasswordPage } from "@/routes/ResetPasswordPage";

function renderAt(url: string) {
  return render(
    <MemoryRouter initialEntries={[url]}>
      <Routes>
        <Route path="/reset-password" element={<ResetPasswordPage />} />
        <Route path="/login" element={<p>sign in</p>} />
      </Routes>
    </MemoryRouter>,
  );
}

describe("ResetPasswordPage", () => {
  it("navigates to login on success", async () => {
    server.use(http.post("/api/auth/password/reset", () => new HttpResponse(null, { status: 200 })));
    renderAt("/reset-password?token=good");
    await userEvent.type(screen.getByLabelText(/new password/i), "brand-new");
    await userEvent.click(screen.getByRole("button", { name: /update password/i }));
    await waitFor(() => expect(screen.getByText("sign in")).toBeInTheDocument());
  });

  it("shows an inline error for an invalid token", async () => {
    server.use(http.post("/api/auth/password/reset", () => new HttpResponse(null, { status: 400 })));
    renderAt("/reset-password?token=bad");
    await userEvent.type(screen.getByLabelText(/new password/i), "whatever");
    await userEvent.click(screen.getByRole("button", { name: /update password/i }));
    await waitFor(() =>
      expect(screen.getByText(/invalid or has expired/i)).toBeInTheDocument(),
    );
  });
});
```

Create `web/src/routes/VerifyEmailPage.test.tsx`:

```tsx
import { render, screen, waitFor } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { describe, expect, it } from "vitest";
import { server } from "@/test/setup";
import { VerifyEmailPage } from "@/routes/VerifyEmailPage";

function renderAt(url: string) {
  return render(
    <MemoryRouter initialEntries={[url]}>
      <Routes>
        <Route path="/verify-email" element={<VerifyEmailPage />} />
      </Routes>
    </MemoryRouter>,
  );
}

describe("VerifyEmailPage", () => {
  it("shows success when verification succeeds", async () => {
    server.use(http.post("/api/auth/email/verify", () => new HttpResponse(null, { status: 200 })));
    renderAt("/verify-email?token=good");
    await waitFor(() => expect(screen.getByText(/your email is verified/i)).toBeInTheDocument());
  });

  it("shows an error when verification fails", async () => {
    server.use(http.post("/api/auth/email/verify", () => new HttpResponse(null, { status: 400 })));
    renderAt("/verify-email?token=bad");
    await waitFor(() =>
      expect(screen.getByText(/invalid or has expired/i)).toBeInTheDocument(),
    );
  });
});
```

Add a verification-required case to `web/src/routes/LoginPage.test.tsx` (inside the existing `describe("LoginPage", ...)` block):

```tsx
  it("shows the verify-email screen and resends", async () => {
    let resent = false;
    server.use(
      http.post("/api/auth/login", () =>
        HttpResponse.json({ status: "email_verification_required", email: "a@b.c" }),
      ),
      http.post("/api/auth/email/verify/resend", () => {
        resent = true;
        return new HttpResponse(null, { status: 200 });
      }),
    );

    renderPage();
    await fillAndSubmitPassword();

    await waitFor(() => expect(screen.getByText(/verify your email/i)).toBeInTheDocument());
    await userEvent.click(screen.getByRole("button", { name: /resend verification email/i }));
    await waitFor(() => expect(resent).toBe(true));
  });
```

- [ ] **Step 11: Run web lint + tests + build**

Run: `CI=true npm --prefix web run lint`
Expected: clean.

Run: `CI=true npm --prefix web run test`
Expected: PASS (all suites, incl. the four new/updated ones).

Run: `CI=true npm --prefix web run build`
Expected: `tsc` + Vite build succeed (the new `apiFetch` paths type-check against the regenerated `schema.d.ts`).

- [ ] **Step 12: Rust fmt + clippy + full backend test sweep**

Run: `cargo fmt --all && cargo clippy --all-targets -- -D warnings`
Expected: clean.

Run: `PATH="/opt/homebrew/opt/postgresql@17/bin:$PATH" DATABASE_URL=postgres://arthurjordao@localhost:5432/postgres cargo test`
Expected: PASS (whole workspace).

- [ ] **Step 13: Commit**

```bash
git add crates/domain-auth/src/openapi.rs crates/app/src/openapi.rs web
git commit -m "feat(web): forgot/reset/verify pages + verification-required login screen; regen OpenAPI types

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Self-Review

**Spec coverage:**
- §3 migrations `0009_password_reset`, `0010_email_verification` (+ `auth_user.email_verified_at`) → Task 1. Token gen/hash/verify reuse recovery-code style → Task 2 (`token.rs`).
- §4 password reset: `forgot` (200 always, hashed token, event in one tx) → Task 2; `reset` (single-use consume, bump `tokens_valid_from`, generic 400) → Task 2; `password_reset` template/record → Task 4.
- §5 email verification: register unverified + event in register tx → Task 3; `verify` single-use → Task 3; `resend` → Task 3; login `Required` gate returning `EmailVerificationRequired`, evaluated before MFA → Task 3; `email_verification` template/record → Task 4.
- §2 policy `EmailVerificationPolicy` default Off → Task 1. §2/§7 delivery via outbox, no enumeration, tx-atomic → Tasks 2–4.
- §6 SPA pages + verification-required screen + regen types → Task 5. §8 backend + frontend test matrix → Tasks 2/3/4/5. Routing wiring (publisher `Routes` + subscriber registration) → Task 4.

**Placeholder scan:** No TBD/TODO/"similar to above"; every code + SQL + test block is complete.

**Type/name consistency:** event strings `user.password_reset_requested` / `user.email_verification_requested` and subscriber names `notification.on-password-reset-requested` / `notification.on-email-verification-requested` match across Tasks 2/3 (publisher payloads + test `Routes`) and Task 4 (subscriber `name()`/`event_type()` + `routes()`). Endpoint paths and DTO names (`ForgotPasswordRequest`, `ResetPasswordRequest`, `VerifyEmailRequest`, `ResendVerificationRequest`, `LoginResponse::EmailVerificationRequired`) match between the producing task and the consuming test/web code. `TokenGrant` + `register_user_with_event`'s new signature are defined in Task 2 and consumed in Task 3.

## Resolved spec ambiguities

1. **Resend auth model.** §5 labels `/auth/email/verify/resend` "(Authenticated)", but §6 calls it from the login *challenge* screen — where, under `Required`, the user has **no** access token (login returned a challenge, not tokens). Those two statements are inconsistent. Resolved by making resend **unauthenticated**, taking `{ email }`, and **always returning 200** (mirroring `forgot`'s no-enumeration property). This one endpoint serves both the challenge screen (it has the `email` from `EmailVerificationRequired`) and the logged-in "didn't get it" case (the SPA sends the known email). Noted so a reviewer can flip it to Authenticated-by-access-token later if a real email provider changes the threat model.
2. **Verification token minted on every register, regardless of policy.** The spec ties the event to register but doesn't say it's policy-gated. Resolved to always create the unverified user + token + event on register (uniform, testable behavior); the policy gates only *login enforcement*. This means the `email_verification` notification is produced even under `Off`/`Optional` — intended (the admin can still see/use it).
3. **Register still auto-issues a session** (unchanged 201 + `AccessTokenResponse`), even under `Required` for an as-yet-unverified user. The spec only specifies enforcement at *login*, so register is left as-is; the gate bites on the next explicit login. Flagged as a deliberate scope boundary.
4. **Email-verification TTL** unspecified (spec gives only the reset "e.g. 30 min"). Chose **24 h (1440 min)** for verification, 30 min for reset — both as named constants in `http.rs`.

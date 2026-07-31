use crate::models::{NewUser, User};
use crate::ports::UserRepository;
use platform::db::Db;
use platform::events::{EventPublisher, NewEvent};

#[derive(Clone)]
pub struct PostgresUserRepository {
    pool: Db,
}

impl PostgresUserRepository {
    pub fn new(pool: Db) -> Self {
        PostgresUserRepository { pool }
    }
}

const USER_COLS: &str =
    "id, email, password_hash, tokens_valid_from, created_at, created_by_cid, email_verified_at";

#[async_trait::async_trait]
impl UserRepository for PostgresUserRepository {
    async fn find_by_email(&self, email: &str) -> anyhow::Result<Option<User>> {
        let row = sqlx::query_as::<_, User>(&format!(
            "select {USER_COLS} from auth_user where email = $1"
        ))
        .bind(email)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    async fn find_by_id(&self, id: i64) -> anyhow::Result<Option<User>> {
        let row =
            sqlx::query_as::<_, User>(&format!("select {USER_COLS} from auth_user where id = $1"))
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row)
    }

    async fn list(&self) -> anyhow::Result<Vec<User>> {
        let rows =
            sqlx::query_as::<_, User>(&format!("select {USER_COLS} from auth_user order by id"))
                .fetch_all(&self.pool)
                .await?;
        Ok(rows)
    }

    async fn scope_names(&self, user_id: i64) -> anyhow::Result<Vec<String>> {
        let rows: Vec<(String,)> =
            sqlx::query_as("select scope from user_scope where user_id = $1 order by scope")
                .bind(user_id)
                .fetch_all(&self.pool)
                .await?;
        Ok(rows.into_iter().map(|(s,)| s).collect())
    }
}

use crate::ports::repository::{RefreshTokenRepository, StoredRefreshToken};
use chrono::{DateTime, Utc};

#[async_trait::async_trait]
impl RefreshTokenRepository for PostgresUserRepository {
    async fn store(
        &self,
        jti: &str,
        user_id: i64,
        expires_at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        sqlx::query("insert into refresh_token (jti, user_id, expires_at) values ($1, $2, $3)")
            .bind(jti)
            .bind(user_id)
            .bind(expires_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn find_by_jti(&self, jti: &str) -> anyhow::Result<Option<StoredRefreshToken>> {
        let row = sqlx::query_as::<_, StoredRefreshToken>(
            "select id, jti, user_id, expires_at, revoked from refresh_token where jti = $1",
        )
        .bind(jti)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    async fn revoke(&self, jti: &str) -> anyhow::Result<()> {
        sqlx::query("update refresh_token set revoked = true where jti = $1")
            .bind(jti)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

use crate::models::ScopeRow;
use crate::ports::repository::ScopeRepository;

#[async_trait::async_trait]
impl ScopeRepository for PostgresUserRepository {
    async fn list_catalog(&self) -> anyhow::Result<Vec<ScopeRow>> {
        let rows =
            sqlx::query_as::<_, ScopeRow>("select id, name, description from scope order by name")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows)
    }

    async fn list_users_with_scopes(&self) -> anyhow::Result<Vec<(User, Vec<String>)>> {
        let users =
            sqlx::query_as::<_, User>(&format!("select {USER_COLS} from auth_user order by id"))
                .fetch_all(&self.pool)
                .await?;
        let mut out = Vec::with_capacity(users.len());
        for user in users {
            let scopes: Vec<(String,)> =
                sqlx::query_as("select scope from user_scope where user_id = $1 order by scope")
                    .bind(user.id)
                    .fetch_all(&self.pool)
                    .await?;
            out.push((user, scopes.into_iter().map(|(s,)| s).collect()));
        }
        Ok(out)
    }

    async fn replace_user_scopes(&self, user_id: i64, scopes: &[String]) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("delete from user_scope where user_id = $1")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        for scope in scopes {
            sqlx::query("insert into user_scope (user_id, scope) values ($1, $2)")
                .bind(user_id)
                .bind(scope)
                .execute(&mut *tx)
                .await?;
        }
        // Invalidate the user's existing access tokens (per-user revocation epoch).
        sqlx::query("update auth_user set tokens_valid_from = now() where id = $1")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

use crate::ports::repository::{MfaFactor, MfaRepository};

#[async_trait::async_trait]
impl MfaRepository for PostgresUserRepository {
    async fn confirmed_factor(&self, user_id: i64) -> anyhow::Result<Option<MfaFactor>> {
        let f = sqlx::query_as::<_, MfaFactor>(
            "select id, user_id, type, secret_encrypted, confirmed_at, failed_attempts, locked_until \
             from auth_mfa_factor where user_id = $1 and confirmed_at is not null",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(f)
    }

    async fn get_factor(
        &self,
        user_id: i64,
        factor_type: &str,
    ) -> anyhow::Result<Option<MfaFactor>> {
        let f = sqlx::query_as::<_, MfaFactor>(
            "select id, user_id, type, secret_encrypted, confirmed_at, failed_attempts, locked_until \
             from auth_mfa_factor where user_id = $1 and type = $2",
        )
        .bind(user_id)
        .bind(factor_type)
        .fetch_optional(&self.pool)
        .await?;
        Ok(f)
    }

    async fn upsert_unconfirmed_factor(
        &self,
        user_id: i64,
        factor_type: &str,
        secret_encrypted: &[u8],
    ) -> anyhow::Result<()> {
        sqlx::query(
            "insert into auth_mfa_factor (user_id, type, secret_encrypted) values ($1, $2, $3) \
             on conflict (user_id, type) do update set secret_encrypted = excluded.secret_encrypted, \
                 confirmed_at = null, failed_attempts = 0, locked_until = null",
        )
        .bind(user_id)
        .bind(factor_type)
        .bind(secret_encrypted)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn confirm_factor(&self, user_id: i64, factor_type: &str) -> anyhow::Result<()> {
        sqlx::query(
            "update auth_mfa_factor set confirmed_at = now() where user_id = $1 and type = $2",
        )
        .bind(user_id)
        .bind(factor_type)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn delete_factors(&self, user_id: i64) -> anyhow::Result<()> {
        sqlx::query("delete from auth_mfa_factor where user_id = $1")
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn record_failed_attempt(
        &self,
        factor_id: i64,
        locked_until: Option<DateTime<Utc>>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "update auth_mfa_factor set failed_attempts = failed_attempts + 1, locked_until = $2 where id = $1",
        )
        .bind(factor_id)
        .bind(locked_until)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn reset_attempts(&self, factor_id: i64) -> anyhow::Result<()> {
        sqlx::query(
            "update auth_mfa_factor set failed_attempts = 0, locked_until = null where id = $1",
        )
        .bind(factor_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn store_recovery_codes(&self, user_id: i64, hashes: &[String]) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("delete from auth_mfa_recovery_code where user_id = $1")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        for h in hashes {
            sqlx::query("insert into auth_mfa_recovery_code (user_id, code_hash) values ($1, $2)")
                .bind(user_id)
                .bind(h)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn consume_recovery_code(&self, user_id: i64, code: &str) -> anyhow::Result<bool> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "select id, code_hash from auth_mfa_recovery_code where user_id = $1 and used_at is null",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        for (id, hash) in rows {
            if crate::auth::recovery::verify_recovery_code(&hash, code) {
                let res = sqlx::query(
                    "update auth_mfa_recovery_code set used_at = now() where id = $1 and used_at is null",
                )
                .bind(id)
                .execute(&self.pool)
                .await?;
                if res.rows_affected() == 1 {
                    return Ok(true);
                }
                // else: a concurrent request already consumed this code — keep scanning.
            }
        }
        Ok(false)
    }

    async fn delete_recovery_codes(&self, user_id: i64) -> anyhow::Result<()> {
        sqlx::query("delete from auth_mfa_recovery_code where user_id = $1")
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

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
    sqlx::query("insert into password_reset (user_id, token_hash, expires_at) values ($1, $2, $3)")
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

use anyhow::Context;
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MfaPolicy {
    Off,
    Optional,
    #[default]
    Required,
}

impl MfaPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            MfaPolicy::Off => "off",
            MfaPolicy::Optional => "optional",
            MfaPolicy::Required => "required",
        }
    }
}

impl std::str::FromStr for MfaPolicy {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> anyhow::Result<MfaPolicy> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(MfaPolicy::Off),
            "optional" => Ok(MfaPolicy::Optional),
            "required" => Ok(MfaPolicy::Required),
            other => anyhow::bail!("invalid mfa_policy '{other}' (off|optional|required)"),
        }
    }
}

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

fn default_mfa_policy() -> String {
    "required".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerSettings {
    pub port: u16,
    pub environment: String,
    #[serde(default = "default_request_timeout_seconds")]
    pub request_timeout_seconds: u64,
    #[serde(default = "default_max_body_bytes")]
    pub max_body_bytes: usize,
    #[serde(default = "default_auth_rate_limit_per_minute")]
    pub auth_rate_limit_per_minute: u32,
    #[serde(default = "default_auth_rate_limit_burst")]
    pub auth_rate_limit_burst: u32,
}

impl ServerSettings {
    /// True when the app is running in production (`APP__SERVER__ENVIRONMENT=production`).
    /// Case-insensitive so `Production`/`PRODUCTION` also match.
    pub fn is_production(&self) -> bool {
        self.environment.eq_ignore_ascii_case("production")
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct DatabaseSettings {
    pub url: String,
    pub max_connections: u32,
    pub auto_migrate: bool,
    #[serde(default = "default_min_connections")]
    pub min_connections: u32,
    #[serde(default = "default_acquire_timeout_seconds")]
    pub acquire_timeout_seconds: u64,
    #[serde(default = "default_idle_timeout_seconds")]
    pub idle_timeout_seconds: u64,
    #[serde(default = "default_max_lifetime_seconds")]
    pub max_lifetime_seconds: u64,
    #[serde(default = "default_statement_timeout_ms")]
    pub statement_timeout_ms: u64,
    #[serde(default = "default_lock_timeout_ms")]
    pub lock_timeout_ms: u64,
}

fn default_request_timeout_seconds() -> u64 {
    30
}
fn default_max_body_bytes() -> usize {
    1_048_576
}
fn default_auth_rate_limit_per_minute() -> u32 {
    10
}
fn default_auth_rate_limit_burst() -> u32 {
    5
}
fn default_min_connections() -> u32 {
    1
}
fn default_acquire_timeout_seconds() -> u64 {
    5
}
fn default_idle_timeout_seconds() -> u64 {
    600
}
fn default_max_lifetime_seconds() -> u64 {
    1800
}
fn default_statement_timeout_ms() -> u64 {
    10_000
}
fn default_lock_timeout_ms() -> u64 {
    5_000
}

fn default_access_ttl() -> i64 {
    900
}

fn default_refresh_ttl() -> i64 {
    7
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuthSettings {
    /// Inline RSA public-key PEM (verification). Optional if `jwt_public_key_file` is set.
    #[serde(default)]
    pub jwt_public_key_pem: String,
    /// Path to an RSA public-key PEM file; takes precedence over the inline PEM.
    #[serde(default)]
    pub jwt_public_key_file: String,
    /// Inline RSA private-key PEM (issuance). Optional if `jwt_private_key_file` is set.
    #[serde(default)]
    pub jwt_private_key_pem: String,
    /// Path to an RSA private-key PEM file; takes precedence over the inline PEM.
    #[serde(default)]
    pub jwt_private_key_file: String,
    #[serde(default = "default_access_ttl")]
    pub access_token_ttl_seconds: i64,
    #[serde(default = "default_refresh_ttl")]
    pub refresh_token_ttl_days: i64,
    #[serde(default)]
    pub admin_emails: String,
    #[serde(default = "default_mfa_policy")]
    pub mfa_policy: String,
    #[serde(default)]
    pub mfa_encryption_key_file: String,
    #[serde(default)]
    pub mfa_encryption_key_base32: String,
    #[serde(default = "default_email_verification_policy")]
    pub email_verification_policy: String,
}

/// Resolve a key PEM: read the file if a path is set, else use the inline PEM,
/// else error. Lets local dev point at a key file instead of inlining a
/// multi-line PEM in the environment / `.env`.
fn resolve_key(kind: &str, file: &str, inline: &str) -> anyhow::Result<String> {
    if !file.is_empty() {
        std::fs::read_to_string(file)
            .with_context(|| format!("reading {kind} JWT key file '{file}'"))
    } else if !inline.is_empty() {
        Ok(inline.to_string())
    } else {
        anyhow::bail!(
            "no {kind} JWT key configured (set APP__AUTH__JWT_{up}_KEY_FILE or APP__AUTH__JWT_{up}_KEY_PEM)",
            kind = kind,
            up = kind.to_uppercase()
        )
    }
}

impl AuthSettings {
    /// The RSA public-key PEM for verifying tokens (file path wins over inline).
    pub fn public_key_pem(&self) -> anyhow::Result<String> {
        resolve_key(
            "public",
            &self.jwt_public_key_file,
            &self.jwt_public_key_pem,
        )
    }

    /// The RSA private-key PEM for issuing tokens (file path wins over inline).
    pub fn private_key_pem(&self) -> anyhow::Result<String> {
        resolve_key(
            "private",
            &self.jwt_private_key_file,
            &self.jwt_private_key_pem,
        )
    }

    /// Parse the comma-separated `admin_emails` config value into a trimmed list.
    pub fn admin_email_list(&self) -> Vec<String> {
        self.admin_emails
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    pub fn mfa_policy(&self) -> MfaPolicy {
        self.mfa_policy.parse().unwrap_or(MfaPolicy::Required)
    }

    pub fn email_verification_policy(&self) -> EmailVerificationPolicy {
        self.email_verification_policy
            .parse()
            .unwrap_or(EmailVerificationPolicy::Off)
    }

    /// Resolve the 32-byte MFA encryption key. `Ok(None)` only when policy is Off.
    /// File path wins over inline base32; errors if policy != Off and no key resolves
    /// or the decoded key is not 32 bytes.
    pub fn mfa_encryption_key(&self) -> anyhow::Result<Option<[u8; 32]>> {
        if self.mfa_policy() == MfaPolicy::Off {
            return Ok(None);
        }
        let key_str = if !self.mfa_encryption_key_file.is_empty() {
            std::fs::read_to_string(&self.mfa_encryption_key_file).with_context(|| {
                format!("reading MFA key file '{}'", self.mfa_encryption_key_file)
            })?
        } else if !self.mfa_encryption_key_base32.is_empty() {
            self.mfa_encryption_key_base32.clone()
        } else {
            anyhow::bail!(
                "mfa_policy != off but no MFA encryption key (set APP__AUTH__MFA_ENCRYPTION_KEY_FILE or _BASE32)"
            );
        };
        let bytes = base32::decode(base32::Alphabet::Rfc4648 { padding: false }, key_str.trim())
            .ok_or_else(|| anyhow::anyhow!("MFA encryption key is not valid base32"))?;
        let arr: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| anyhow::anyhow!("MFA encryption key must decode to exactly 32 bytes"))?;
        Ok(Some(arr))
    }
}

fn default_cors() -> Vec<String> {
    vec!["http://localhost:5173".to_string()]
}

#[derive(Debug, Clone, Deserialize)]
pub struct Settings {
    pub server: ServerSettings,
    pub database: DatabaseSettings,
    pub auth: AuthSettings,
    #[serde(default = "default_cors")]
    pub cors_allowed_origins: Vec<String>,
}

impl Settings {
    /// Load settings from environment variables prefixed `APP__`,
    /// nested with `__` (e.g. `APP__SERVER__PORT`).
    /// Comma-separated lists (cors origins) are split via the list parser.
    pub fn load() -> Result<Settings, config::ConfigError> {
        config::Config::builder()
            .add_source(
                config::Environment::with_prefix("APP")
                    .separator("__")
                    .list_separator(",")
                    .with_list_parse_key("cors_allowed_origins")
                    .try_parsing(true),
            )
            .build()?
            .try_deserialize()
    }
}

/// SHA-256 (lowercase hex) of the committed dev/test RSA public-key fixtures,
/// each computed over the *trimmed* PEM. A loaded public key whose fingerprint is
/// in this set is a known committed dev key and must never be used in production.
/// `dev_jwt_fixture_fingerprints_are_current` recomputes these from the fixture
/// files so a regenerated fixture can't silently defeat the guard.
const DEV_JWT_PUBLIC_KEY_FINGERPRINTS: &[&str] = &[
    // crates/domain-auth/tests/fixtures/test_pub.pem (identical to domain-notification's)
    "12ff37fa94e651a65c1f868eb947edd06c2ce9f9bbbe229f73466d87a4904da1",
    // crates/platform/tests/fixtures/test_pub.pem
    "3a17774f5a8995ee8b512fd47524efdff07c30124147a5909ba0ba65cb310a1f",
    // crates/domain-account/tests/fixtures/test_pub.pem
    "3066d612039adbf92a72c60cd997ffc6b2ce3a8283a5e83a8627088fc23b7df4",
];

/// Lowercase-hex SHA-256 of `input` after trimming leading/trailing whitespace.
/// Trimming normalizes a PEM read from a file (trailing newline) against the same
/// PEM supplied inline via an environment variable.
fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.trim().as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Boot-time production secret guard. **No-op unless `environment == production`.**
///
/// In production it refuses to start when:
/// - the configured RS256 **public key** fingerprint matches a committed dev/test
///   fixture (if the public key is a committed one, so is the private key), or
/// - MFA is enabled and the resolved 32-byte **MFA encryption key** is a
///   default/test key (all bytes identical — the only committed/test MFA material
///   that exists in this repo).
///
/// On failure it logs an error naming the offending secret and the remediation,
/// then returns an `Err` that the composition root turns into a non-zero exit.
pub fn assert_production_secrets(settings: &Settings) -> anyhow::Result<()> {
    if !settings.server.is_production() {
        return Ok(());
    }

    // 1) JWT signing key must not be a committed dev/test fixture.
    let public_key_pem = settings
        .auth
        .public_key_pem()
        .context("resolving JWT public key for the production secret check")?;
    if DEV_JWT_PUBLIC_KEY_FINGERPRINTS.contains(&sha256_hex(&public_key_pem).as_str()) {
        tracing::error!(
            "refusing to start in production: the JWT signing key is the committed dev/test key. \
             Generate real keys with `make gen-keys` and provide them as host secrets \
             (APP__AUTH__JWT_PUBLIC_KEY_PEM / APP__AUTH__JWT_PRIVATE_KEY_PEM)."
        );
        anyhow::bail!(
            "production secret check failed: JWT public key matches a committed dev/test fixture \
             (run `make gen-keys` and set the keys as host secrets)"
        );
    }

    // 2) MFA encryption key (only when MFA is enabled) must not be a default/test key.
    if let Some(key) = settings
        .auth
        .mfa_encryption_key()
        .context("resolving MFA encryption key for the production secret check")?
    {
        if key.iter().all(|&b| b == key[0]) {
            tracing::error!(
                "refusing to start in production: the MFA encryption key is a default/test key \
                 (all bytes identical). Generate a real key with `make gen-keys` and provide it as \
                 a host secret (APP__AUTH__MFA_ENCRYPTION_KEY_BASE32 / APP__AUTH__MFA_ENCRYPTION_KEY_FILE)."
            );
            anyhow::bail!(
                "production secret check failed: MFA encryption key is a default/test key \
                 (run `make gen-keys` and set APP__AUTH__MFA_ENCRYPTION_KEY_* as a host secret)"
            );
        }
    }

    tracing::info!("production secret checks passed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_settings_from_env() {
        std::env::set_var("APP__SERVER__PORT", "9999");
        std::env::set_var("APP__SERVER__ENVIRONMENT", "test");
        std::env::set_var("APP__DATABASE__URL", "postgres://localhost/x");
        std::env::set_var("APP__DATABASE__MAX_CONNECTIONS", "3");
        std::env::set_var("APP__DATABASE__AUTO_MIGRATE", "true");
        std::env::set_var("APP__AUTH__JWT_PUBLIC_KEY_PEM", "PEM");
        std::env::set_var("APP__CORS_ALLOWED_ORIGINS", "http://localhost:5173");

        let s = Settings::load().expect("settings load");
        assert_eq!(s.server.port, 9999);
        assert_eq!(s.database.max_connections, 3);
        assert!(s.database.auto_migrate);
        assert_eq!(
            s.cors_allowed_origins,
            vec!["http://localhost:5173".to_string()]
        );
    }

    fn auth(public_pem: &str, public_file: &str) -> AuthSettings {
        AuthSettings {
            jwt_public_key_pem: public_pem.into(),
            jwt_public_key_file: public_file.into(),
            jwt_private_key_pem: String::new(),
            jwt_private_key_file: String::new(),
            access_token_ttl_seconds: 900,
            refresh_token_ttl_days: 7,
            admin_emails: String::new(),
            mfa_policy: "required".into(),
            mfa_encryption_key_file: String::new(),
            mfa_encryption_key_base32: String::new(),
            email_verification_policy: "off".into(),
        }
    }

    #[test]
    fn key_resolution_inline_then_error() {
        assert_eq!(auth("INLINE", "").public_key_pem().unwrap(), "INLINE");
        assert!(auth("", "").public_key_pem().is_err());
    }

    #[test]
    fn key_file_takes_precedence_over_inline() {
        let dir = std::env::temp_dir();
        let path = dir.join("platform_cfg_key_test.pem");
        std::fs::write(&path, "FROM_FILE").unwrap();
        let s = auth("INLINE", path.to_str().unwrap());
        assert_eq!(s.public_key_pem().unwrap(), "FROM_FILE");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn server_and_db_settings_have_production_defaults() {
        // Build from an in-memory source (no global env) so this test is
        // deterministic and safe to run in parallel with `loads_settings_from_env`.
        let s: Settings = config::Config::builder()
            .set_override("server.port", 8080)
            .unwrap()
            .set_override("server.environment", "test")
            .unwrap()
            .set_override("database.url", "postgres://localhost/x")
            .unwrap()
            .set_override("database.max_connections", 5)
            .unwrap()
            .set_override("database.auto_migrate", false)
            .unwrap()
            .set_override("auth.jwt_public_key_pem", "PEM")
            .unwrap()
            .build()
            .unwrap()
            .try_deserialize()
            .unwrap();

        assert_eq!(s.server.request_timeout_seconds, 30);
        assert_eq!(s.server.max_body_bytes, 1_048_576);
        assert_eq!(s.server.auth_rate_limit_per_minute, 10);
        assert_eq!(s.server.auth_rate_limit_burst, 5);
        assert_eq!(s.database.min_connections, 1);
        assert_eq!(s.database.acquire_timeout_seconds, 5);
        assert_eq!(s.database.idle_timeout_seconds, 600);
        assert_eq!(s.database.max_lifetime_seconds, 1800);
        assert_eq!(s.database.statement_timeout_ms, 10_000);
        assert_eq!(s.database.lock_timeout_ms, 5_000);
    }

    #[test]
    fn mfa_policy_parses_and_defaults_required() {
        assert!(matches!(
            "off".parse::<MfaPolicy>().unwrap(),
            MfaPolicy::Off
        ));
        assert!(matches!(
            "optional".parse::<MfaPolicy>().unwrap(),
            MfaPolicy::Optional
        ));
        assert!(matches!(
            "required".parse::<MfaPolicy>().unwrap(),
            MfaPolicy::Required
        ));
        assert!(matches!(MfaPolicy::default(), MfaPolicy::Required));
        assert!("bogus".parse::<MfaPolicy>().is_err());
    }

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

    /// Absolute path to the committed dev JWT public-key fixture that `.env.example`
    /// wires up (belongs to a sibling crate; use the manifest dir so the test is
    /// CWD-independent).
    const DEV_PUB_FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../domain-auth/tests/fixtures/test_pub.pem"
    );

    fn guard_auth(
        public_file: &str,
        public_pem: &str,
        mfa_policy: &str,
        mfa_base32: &str,
    ) -> AuthSettings {
        AuthSettings {
            jwt_public_key_pem: public_pem.into(),
            jwt_public_key_file: public_file.into(),
            jwt_private_key_pem: String::new(),
            jwt_private_key_file: String::new(),
            access_token_ttl_seconds: 900,
            refresh_token_ttl_days: 7,
            admin_emails: String::new(),
            mfa_policy: mfa_policy.into(),
            mfa_encryption_key_file: String::new(),
            mfa_encryption_key_base32: mfa_base32.into(),
            email_verification_policy: "off".into(),
        }
    }

    fn settings_with(environment: &str, auth: AuthSettings) -> Settings {
        Settings {
            server: ServerSettings {
                port: 8080,
                environment: environment.to_string(),
                request_timeout_seconds: 30,
                max_body_bytes: 1_048_576,
                auth_rate_limit_per_minute: 10,
                auth_rate_limit_burst: 5,
            },
            database: DatabaseSettings {
                url: "postgres://localhost/x".into(),
                max_connections: 5,
                auto_migrate: false,
                min_connections: 1,
                acquire_timeout_seconds: 5,
                idle_timeout_seconds: 600,
                max_lifetime_seconds: 1800,
                statement_timeout_ms: 10_000,
                lock_timeout_ms: 5_000,
            },
            auth,
            cors_allowed_origins: vec!["http://localhost:5173".into()],
        }
    }

    #[test]
    fn guard_is_noop_when_not_production_even_with_dev_key() {
        // Dev key + MFA off, but environment is `local` -> the guard does nothing.
        let s = settings_with("local", guard_auth(DEV_PUB_FIXTURE, "", "off", ""));
        assert!(assert_production_secrets(&s).is_ok());
    }

    #[test]
    fn guard_rejects_committed_dev_jwt_key_in_production() {
        let s = settings_with("production", guard_auth(DEV_PUB_FIXTURE, "", "off", ""));
        let err = assert_production_secrets(&s).unwrap_err();
        assert!(
            err.to_string().contains("JWT public key"),
            "error should name the JWT key, got: {err}"
        );
    }

    #[test]
    fn guard_passes_with_fresh_jwt_key_in_production() {
        // A distinct (non-fixture) public key + MFA off -> passes.
        let s = settings_with(
            "production",
            guard_auth(
                "",
                "-----BEGIN PUBLIC KEY-----\nFRESHLY-GENERATED\n-----END PUBLIC KEY-----",
                "off",
                "",
            ),
        );
        assert!(assert_production_secrets(&s).is_ok());
    }

    #[test]
    fn guard_rejects_default_test_mfa_key_in_production() {
        // Fresh JWT (passes step 1) + base32 of 32 identical `0x07` bytes (a test key).
        let weak_mfa = "A4DQOBYHA4DQOBYHA4DQOBYHA4DQOBYHA4DQOBYHA4DQOBYHA4DQ";
        let s = settings_with(
            "production",
            guard_auth("", "FRESH-DIFFERENT-KEY", "required", weak_mfa),
        );
        let err = assert_production_secrets(&s).unwrap_err();
        assert!(
            err.to_string().contains("MFA encryption key"),
            "error should name the MFA key, got: {err}"
        );
    }

    #[test]
    fn guard_passes_with_fresh_mfa_key_in_production() {
        // Fresh JWT + base32 of bytes 1..=32 (not all identical) -> passes.
        let strong_mfa = "AEBAGBAFAYDQQCIKBMGA2DQPCAIREEYUCULBOGAZDINRYHI6D4QA";
        let s = settings_with(
            "production",
            guard_auth("", "ANOTHER-FRESH-KEY", "required", strong_mfa),
        );
        assert!(assert_production_secrets(&s).is_ok());
    }

    #[test]
    fn dev_jwt_fixture_fingerprints_are_current() {
        // Recompute the pinned fingerprints from the committed fixtures so a
        // regenerated fixture can't silently defeat the guard.
        let fixtures = [
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../domain-auth/tests/fixtures/test_pub.pem"
            ),
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/test_pub.pem"),
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../domain-account/tests/fixtures/test_pub.pem"
            ),
        ];
        for path in fixtures {
            let pem = std::fs::read_to_string(path)
                .unwrap_or_else(|e| panic!("read fixture {path}: {e}"));
            let fp = sha256_hex(&pem);
            assert!(
                DEV_JWT_PUBLIC_KEY_FINGERPRINTS.contains(&fp.as_str()),
                "fixture {path} fingerprint {fp} is not in DEV_JWT_PUBLIC_KEY_FINGERPRINTS \
                 — update the constant to match the committed fixtures"
            );
        }
    }
}

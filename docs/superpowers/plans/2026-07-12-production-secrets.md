# Production Secrets Guard & Readiness Docs Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Refuse to boot in production when the app is still using a committed dev/test JWT signing key or a default/test MFA encryption key (detected by fingerprint), and ship the production-readiness docs that make the safe deploy path explicit.

**Architecture:** A single production-only guard function `platform::config::assert_production_secrets(&Settings)` lives in the config layer (`crates/platform/src/config.rs`), is a no-op unless `server.environment == "production"`, and is invoked from the `app` composition root (`crates/app/src/main.rs`) right after config load and before the server binds. Detection is by SHA-256 fingerprint of the resolved key material compared against pinned constants (recomputed from the committed fixtures by a drift test). On failure it logs a `tracing::error!` naming the offending secret and the remediation, then returns an `anyhow::Error` that `main`'s existing `?` turns into a non-zero exit. Docs (`docs/production-readiness.md`, a README link, a `CLAUDE.md` pointer) are additive and touch no code.

**Tech Stack:** Rust (edition 2021, stable toolchain), `anyhow`, `tracing`, `sha2` (new workspace dependency), `base32` (already present, used by `mfa_encryption_key`).

## Global Constraints

- **Edition 2021**, Rust stable pinned via `rust-toolchain.toml` (1.85+). One line each below is copied verbatim from repo conventions:
- **sqlx runtime query API** only (`sqlx::query`/`query_as`/`.bind`) — not relevant here (no DB access in this work), but do not introduce `query!` macros.
- **Hexagonal layering:** the guard is pure config-layer logic (no axum, no SQL); it reuses the existing `AuthSettings::public_key_pem()` / `mfa_encryption_key()` resolvers.
- **Do NOT remove the committed dev fixtures** under `crates/*/tests/fixtures/` — they keep the template turnkey. The guard refuses to *use* them in production; it never deletes them.
- **`cargo fmt --all`** and **`cargo clippy --all-targets -- -D warnings`** MUST both be clean before every commit.
- **Commit trailer (exact):**
  ```
  Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>
  ```

---

## File Structure

- `Cargo.toml` (workspace root) — add `sha2` to `[workspace.dependencies]`.
- `crates/platform/Cargo.toml` — add `sha2.workspace = true`.
- `crates/platform/src/config.rs` — add `ServerSettings::is_production()`, the fingerprint constants, the `sha256_hex` helper, `assert_production_secrets()`, and unit + drift tests. (The public path stays `platform::config::assert_production_secrets`, honoring the spec, because `config` is a flat module.)
- `crates/app/src/main.rs` — call the guard after `Settings::load()?` and before `build_resources`.
- `docs/production-readiness.md` — **create**, the pre-deploy checklist + secrets inventory.
- `README.md` — **already exists**; add a "Production readiness" link (see Resolved Ambiguities).
- `CLAUDE.md` — add a one-line pointer to the guide.

---

## Resolved Ambiguities (read before starting)

1. **The README already exists.** The spec ("§3 … the README is added by this spec too, since none exists") is stale — `README.md` is present with a quickstart and a Fly deploy section. Resolution: **do not recreate it**; add a short "Production readiness" section linking `docs/production-readiness.md`. Task 2 reflects this.
2. **There is no committed default/test MFA key fixture.** `.env.example` points `APP__AUTH__MFA_ENCRYPTION_KEY_FILE` at `secrets/mfa_key.b32`, which is **gitignored and generated per-user** by `make gen-keys` (`os.urandom`). Nothing in the repo commits an MFA key, so there is no fixture to fingerprint-match. Resolution: the MFA guard implements the spec's "reject an obviously-weak/default key" clause concretely — **reject any resolved 32-byte key whose bytes are all identical**. That family (`[0u8;32]`, `[7u8;32]`, `[9u8;32]`, … — exactly the repeated-byte keys used across the test suite) is the only "default/test" MFA material that exists, and a real `make gen-keys` key effectively never has all-identical bytes. This needs no drift test (it is a structural rule, not a pinned hash).
3. **JWT fingerprint set, not a single value.** `.env.example` wires dev JWT at `crates/domain-auth/tests/fixtures/test_pub.pem`, but three *distinct* committed `test_pub.pem` fixtures exist (domain-auth == domain-notification; platform; domain-account). Resolution: embed **all three** distinct fingerprints so "pointed prod at any committed test key regardless of location" is caught, matching spec decision §2's intent. The drift test recomputes all three from their files.
4. **Fingerprint input is the trimmed PEM string.** `public_key_pem()` returns file contents (with a trailing newline) or the inline env value (no newline). Hashing `pem.trim()` normalizes both so a key provided inline via `fly secrets set` fingerprints identically to the same key in a file. Constants below are SHA-256 over the trimmed PEM.

---

### Task 1: Boot-time production secrets guard

**Files:**
- Modify: `Cargo.toml` (workspace `[workspace.dependencies]`)
- Modify: `crates/platform/Cargo.toml` (`[dependencies]`)
- Modify: `crates/platform/src/config.rs` (add helper, constants, guard, tests)
- Modify: `crates/app/src/main.rs:17` (wire the call)

**Interfaces:**
- Produces:
  - `platform::config::ServerSettings::is_production(&self) -> bool`
  - `platform::config::assert_production_secrets(settings: &platform::config::Settings) -> anyhow::Result<()>` — no-op unless production; `Err` if the JWT public key matches a committed dev fixture or the MFA key (when MFA is enabled) is all-identical bytes.
  - `fn sha256_hex(input: &str) -> String` (private; hex SHA-256 of `input.trim()`)
  - `const DEV_JWT_PUBLIC_KEY_FINGERPRINTS: &[&str]` (private)
- Consumes (existing, unchanged): `AuthSettings::public_key_pem()`, `AuthSettings::mfa_encryption_key()`, the `Settings`/`ServerSettings`/`DatabaseSettings`/`AuthSettings` structs, `anyhow::Context` (already imported at the top of `config.rs`).

---

- [x] **Step 1: Add the `sha2` workspace dependency**

In `Cargo.toml` (workspace root), add to `[workspace.dependencies]` (place it right after the `base32 = "0.5"` line):

```toml
sha2 = "0.10"
```

In `crates/platform/Cargo.toml`, add to `[dependencies]` (right after `base32.workspace = true`):

```toml
sha2.workspace = true
```

- [x] **Step 2: Verify it resolves**

Run: `cargo build -p platform`
Expected: builds successfully (downloads `sha2` if needed); no errors.

- [x] **Step 3: Add `is_production()` to `ServerSettings`**

In `crates/platform/src/config.rs`, immediately after the `ServerSettings` struct definition (after the closing `}` at line 86), add:

```rust
impl ServerSettings {
    /// True when the app is running in production (`APP__SERVER__ENVIRONMENT=production`).
    /// Case-insensitive so `Production`/`PRODUCTION` also match.
    pub fn is_production(&self) -> bool {
        self.environment.eq_ignore_ascii_case("production")
    }
}
```

- [x] **Step 4: Add the `sha2` import**

At the top of `crates/platform/src/config.rs`, below the existing `use serde::Deserialize;` line, add:

```rust
use sha2::{Digest, Sha256};
```

- [x] **Step 5: Add the fingerprint helper, constants, and guard**

In `crates/platform/src/config.rs`, add the following at the end of the file **above** the `#[cfg(test)] mod tests` block. The three fingerprint literals below were computed over the trimmed PEM of each committed fixture (Step 8 re-verifies them, so they cannot silently drift):

```rust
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
```

- [x] **Step 6: Write the failing tests**

In `crates/platform/src/config.rs`, inside the existing `#[cfg(test)] mod tests { ... }` block, add the following at the end of the module (before its closing `}`). These reuse the module's already-imported `use super::*;`:

```rust
    /// Absolute path to the committed dev JWT public-key fixture that `.env.example`
    /// wires up (belongs to a sibling crate; use the manifest dir so the test is
    /// CWD-independent).
    const DEV_PUB_FIXTURE: &str =
        concat!(env!("CARGO_MANIFEST_DIR"), "/../domain-auth/tests/fixtures/test_pub.pem");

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
            guard_auth("", "-----BEGIN PUBLIC KEY-----\nFRESHLY-GENERATED\n-----END PUBLIC KEY-----", "off", ""),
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
            concat!(env!("CARGO_MANIFEST_DIR"), "/../domain-auth/tests/fixtures/test_pub.pem"),
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/test_pub.pem"),
            concat!(env!("CARGO_MANIFEST_DIR"), "/../domain-account/tests/fixtures/test_pub.pem"),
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
```

- [x] **Step 7: Run the new tests to verify they fail (guard not yet compiled in)**

> If Step 5 was already applied, the code compiles and the tests should already pass — in that case skip to Step 8. This step exists for a strict TDD order where Step 5's function body is written after the tests; if you are following that order, temporarily stub `assert_production_secrets` to `Ok(())` before the tests, confirm the two "rejects" tests FAIL, then restore the real body.

Run: `cargo test -p platform --lib config::tests::guard_`
Expected (with a stubbed `Ok(())` body): `guard_rejects_committed_dev_jwt_key_in_production` and `guard_rejects_default_test_mfa_key_in_production` FAIL (unwrap_err on Ok); the rest pass.

- [x] **Step 8: Run the full guard + drift tests to verify they pass**

Run: `cargo test -p platform --lib config::tests`
Expected: PASS — including `dev_jwt_fixture_fingerprints_are_current` (proves the three pinned constants match the committed fixtures) and all five `guard_*` tests, alongside the pre-existing config tests.

> If `dev_jwt_fixture_fingerprints_are_current` FAILS, a fixture changed. Recompute the correct values and update `DEV_JWT_PUBLIC_KEY_FINGERPRINTS`, using exactly the trimmed-PEM hash the guard uses:
> ```bash
> for f in domain-auth platform domain-account; do
>   printf '%s' "$(cat crates/$f/tests/fixtures/test_pub.pem)" | shasum -a 256 \
>     | awk -v n=$f '{print n": "$1}'
> done
> ```
> (`$(cat …)` strips the trailing newline; `printf '%s'` adds none — matching Rust's `.trim()`.) Paste each hex into the matching constant slot, then re-run this step.

- [x] **Step 9: Wire the guard into the composition root**

In `crates/app/src/main.rs`, immediately after line 17 (`let settings = Settings::load()?;`) and before line 19 (`let res = state::build_resources(settings).await?;`), insert:

```rust
    // Refuse to boot in production with the committed dev/test secrets. No-op
    // outside production. Runs before any resource is built or the server binds.
    platform::config::assert_production_secrets(&settings)?;
```

- [x] **Step 10: Verify the app builds with the guard wired in**

Run: `cargo build -p app`
Expected: builds successfully; no errors.

- [x] **Step 11: fmt + clippy**

Run: `cargo fmt --all && cargo clippy --all-targets -- -D warnings`
Expected: fmt makes no complaints; clippy finishes with no warnings (exit 0).

- [x] **Step 12: Commit**

```bash
git add Cargo.toml crates/platform/Cargo.toml crates/platform/src/config.rs crates/app/src/main.rs
git commit -m "$(cat <<'EOF'
feat(platform): boot-time production secrets guard

Refuse to start when APP__SERVER__ENVIRONMENT=production and the JWT signing
key is a committed dev/test fixture (by SHA-256 fingerprint) or the MFA
encryption key is a default/test key (all-identical bytes). No-op outside
production. Wired into the app composition root before the server binds; a
drift test recomputes the pinned fixture fingerprints so they can't silently
go stale.

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>
EOF
)"
```

---

### Task 2: Production-readiness docs

**Files:**
- Create: `docs/production-readiness.md`
- Modify: `README.md` (add a "Production readiness" link)
- Modify: `CLAUDE.md` (add a one-line pointer)

**Interfaces:** none (docs only). No code, no tests to run — verification is a link/exists check.

---

- [x] **Step 1: Create `docs/production-readiness.md`**

Create `docs/production-readiness.md` with exactly this content:

```markdown
# Production readiness checklist

The template ships with **committed dev/test secrets** so it builds and runs with
zero setup. Those same secrets are the worst production footgun: anyone can forge
JWTs and decrypt MFA secrets. Run this checklist before your first real deploy.

A **boot-time guard** backs this up: when `APP__SERVER__ENVIRONMENT=production`,
the app refuses to start (logs an error naming the offending secret, exits
non-zero) if the JWT signing key is still a committed dev fixture or the MFA
encryption key is a default/test key. The checklist below is how you satisfy it.

## Checklist

1. **Generate real secrets.**
   ```bash
   make gen-keys
   ```
   Writes `secrets/jwt_private.pem`, `secrets/jwt_public.pem`, and
   `secrets/mfa_key.b32`. The `secrets/` directory is gitignored — **never commit
   it**.

2. **Provide the secrets to the host as env/secrets, not baked into the image.**
   Set these on the host (e.g. `fly secrets set …`):
   - `APP__AUTH__JWT_PRIVATE_KEY_PEM="$(cat secrets/jwt_private.pem)"`
   - `APP__AUTH__JWT_PUBLIC_KEY_PEM="$(cat secrets/jwt_public.pem)"`
   - `APP__AUTH__MFA_ENCRYPTION_KEY_BASE32="$(cat secrets/mfa_key.b32)"`
     (only if MFA is enabled — see `APP__AUTH__MFA_POLICY`)
   - `APP__DATABASE__URL="postgres://…"`

3. **Set `APP__SERVER__ENVIRONMENT=production`.** This activates the guard.
   Confirm on boot that the log shows `production secret checks passed` and no dev
   key warning.

4. **Lock CORS** to your real origin(s) via `APP__CORS_ALLOWED_ORIGINS` (the dev
   default is `http://localhost:5173`). Set it to your production web origin(s),
   comma-separated.

5. **Point `DATABASE_URL` at managed Postgres** and set
   `APP__DATABASE__AUTO_MIGRATE=false`. Run migrations out-of-band via the
   `migrate` release command (`fly.toml`'s `release_command = "/app/migrate"`),
   not on every process start.

6. **Key rotation.** Rotating the JWT key is a manual operation today (kid-based
   rollover is out of scope): generate a new keypair, set the new
   `APP__AUTH__JWT_*_KEY_PEM` secrets, and redeploy. All existing access/refresh
   tokens signed by the old key become invalid immediately, so every session must
   re-authenticate. Rotating the MFA encryption key requires re-encrypting stored
   TOTP secrets and is not yet automated — treat it as a break-glass procedure.

## Secrets inventory

| Secret | Purpose | Source | Blast radius if leaked |
|---|---|---|---|
| `APP__AUTH__JWT_PRIVATE_KEY_PEM` | Signs (issues) RS256 access/refresh JWTs | `make gen-keys` → host secret | Attacker can forge tokens for any user/scope — full auth bypass |
| `APP__AUTH__JWT_PUBLIC_KEY_PEM` | Verifies JWTs | `make gen-keys` → host secret | Not secret by itself, but if it matches a committed fixture the private key is the known dev key (the guard rejects this) |
| `APP__AUTH__MFA_ENCRYPTION_KEY_BASE32` | Encrypts TOTP secrets at rest (32-byte key) | `make gen-keys` → host secret | Attacker can decrypt stored TOTP secrets and defeat MFA |
| `APP__DATABASE__URL` | Postgres connection (includes credentials) | Managed Postgres provider → host secret | Full read/write access to all application data |
| `APP__AUTH__ADMIN_EMAILS` | Emails granted the `admin` scope at login | Config → host env | Not a secret, but over-broad values grant admin UI/DLQ access |

## Deployment targets

This guide covers the secret/config contract; deployment-target specifics
(Fly / VPS / managed Postgres) are noted but not prescribed. See the README's
"Deploy to Fly.io" section for a concrete Fly walkthrough.
```

- [x] **Step 2: Add a "Production readiness" link to the README**

In `README.md`, insert the following block immediately **before** the existing
`## Deploy to Fly.io` heading (so the general readiness guide precedes the
Fly-specific steps):

```markdown
## Production readiness

Before your first real deploy, work through
[`docs/production-readiness.md`](docs/production-readiness.md): generate real
secrets (`make gen-keys`), provide them as host secrets, set
`APP__SERVER__ENVIRONMENT=production`, lock CORS, and point `DATABASE_URL` at
managed Postgres. A boot-time guard refuses to start in production if the app is
still using the committed dev/test JWT or MFA keys.

```

- [x] **Step 3: Add a pointer in `CLAUDE.md`**

In `CLAUDE.md`, in the "What this repo is" section, change the last sentence of
the opening paragraph so it points at the guide. Replace:

```
microservices template — see the design doc for the full rationale.
```

with:

```
microservices template — see the design doc for the full rationale. Deploying to
production? Start with `docs/production-readiness.md` (a boot-time guard refuses
to start in prod while the committed dev/test JWT or MFA keys are still in use).
```

- [x] **Step 4: Verify the docs exist and links resolve**

Run:
```bash
test -f docs/production-readiness.md && echo "guide present"
grep -q "docs/production-readiness.md" README.md && echo "README links guide"
grep -q "docs/production-readiness.md" CLAUDE.md && echo "CLAUDE.md points to guide"
```
Expected output:
```
guide present
README links guide
CLAUDE.md points to guide
```

- [x] **Step 5: Commit**

```bash
git add docs/production-readiness.md README.md CLAUDE.md
git commit -m "$(cat <<'EOF'
docs: production-readiness checklist + secrets inventory

Add docs/production-readiness.md (generate real secrets, provide as host
secrets, ENVIRONMENT=production, lock CORS, managed Postgres + AUTO_MIGRATE=false,
rotation note, secrets inventory table), link it from the README, and point to
it from CLAUDE.md.

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>
EOF
)"
```

---

## Self-Review

**1. Spec coverage**

- §2.1 boot-time guard, production-only, before server binds, exits non-zero → Task 1 Steps 5 (no-op unless `is_production`), 9 (wired in `main` after config load, before `build_resources`), guard returns `Err` that `main`'s `?` turns into a non-zero exit.
- §2.2 detection by fingerprint (SHA-256), not path → Task 1 Step 5 (`sha256_hex`, `DEV_JWT_PUBLIC_KEY_FINGERPRINTS`).
- §3 JWT check (public key fingerprint ≠ committed fixture) → Step 5 + tests `guard_rejects_committed_dev_jwt_key_in_production`, `guard_passes_with_fresh_jwt_key_in_production`.
- §3 MFA check (≠ default/test) + optional reject weak key → Step 5 all-identical-bytes rule + tests `guard_rejects_default_test_mfa_key_in_production`, `guard_passes_with_fresh_mfa_key_in_production` (see Resolved Ambiguity #2 for why fingerprint-match degenerates to a structural rule here).
- §3 error names the offending secret + remediation (`make gen-keys`, host secret), success logs one info line → Step 5 `tracing::error!`/`anyhow::bail!` messages + `tracing::info!("production secret checks passed")`.
- §3 fixture fingerprints embedded as constants with a drift test → Step 5 constants + Step 6/8 `dev_jwt_fixture_fingerprints_are_current`.
- §4 docs checklist (gen-keys, host secrets, ENVIRONMENT=production, lock CORS, managed PG + AUTO_MIGRATE=false, rotation, secrets inventory table) → Task 2 Step 1.
- §4 top-level README (what it is / quickstart / links) → already exists; Task 2 Step 2 adds the production-readiness link (Resolved Ambiguity #1).
- §4 `CLAUDE.md` pointer → Task 2 Step 3.
- §5 testing strategy (production+test-key → error naming JWT; fresh → passes; same for MFA; non-production → no-op; drift test) → Task 1 Step 6 covers every case listed.
- §6 files touched match (`config.rs`, `app` composition root, `docs/production-readiness.md`, `README.md`, `CLAUDE.md`); plus the `sha2` dependency (spec anticipated adding it if absent — it was absent).

**2. Placeholder scan:** No TBD/TODO/"add error handling"/"similar to Task N". All code blocks are complete; fingerprint constants are real values (verified via the Step 8 command) with a re-derivation command if they ever drift.

**3. Type/name consistency:** `assert_production_secrets(&Settings)`, `ServerSettings::is_production`, `sha256_hex`, and `DEV_JWT_PUBLIC_KEY_FINGERPRINTS` are used identically across Steps 5, 6, and 9. Test helpers `guard_auth`/`settings_with` construct the exact public fields of `AuthSettings`/`ServerSettings`/`DatabaseSettings`/`Settings` as defined in `config.rs`. `mfa_encryption_key()` returns `Option<[u8; 32]>` — the guard's `if let Some(key)` + `key[0]` indexing matches.

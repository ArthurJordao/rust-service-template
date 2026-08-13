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

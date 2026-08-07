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

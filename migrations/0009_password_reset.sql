create table password_reset (
    id         bigserial   primary key,
    user_id    bigint      not null references auth_user (id),
    token_hash text        not null,
    expires_at timestamptz not null,
    used_at    timestamptz,
    created_at timestamptz not null default now()
);
create index password_reset_user_idx on password_reset (user_id);

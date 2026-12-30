CREATE TABLE users (
    user_id TEXT PRIMARY KEY,
    nickname TEXT NOT NULL,
    email TEXT NULL,
    email_verified_at INTEGER NULL,
    username TEXT NULL,
    password_hash TEXT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    disabled_at INTEGER NULL
);

CREATE TABLE auth_tokens (
    token_hash TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('device', 'session')),
    created_at INTEGER NOT NULL,
    expires_at INTEGER NULL,
    last_used_at INTEGER NULL,
    revoked_at INTEGER NULL
);

CREATE TABLE domains (
    domain_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    invite_code TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE domain_members (
    domain_id TEXT NOT NULL REFERENCES domains(domain_id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('owner', 'member')),
    joined_at INTEGER NOT NULL,
    PRIMARY KEY (domain_id, user_id)
);

CREATE TABLE voice_channels (
    channel_id TEXT PRIMARY KEY,
    domain_id TEXT NOT NULL REFERENCES domains(domain_id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    position INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (domain_id, name)
);

CREATE UNIQUE INDEX users_email_unique ON users(email) WHERE email IS NOT NULL;
CREATE UNIQUE INDEX users_username_unique ON users(username) WHERE username IS NOT NULL;
CREATE UNIQUE INDEX domain_one_owner ON domain_members(domain_id) WHERE role = 'owner';
CREATE INDEX auth_tokens_user_id_idx ON auth_tokens(user_id);
CREATE INDEX domain_members_user_id_idx ON domain_members(user_id);
CREATE INDEX voice_channels_domain_position_idx ON voice_channels(domain_id, position);

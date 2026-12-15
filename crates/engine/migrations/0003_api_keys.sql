-- API keys. The raw key (sk_...) is shown once at creation; only its SHA-256
-- hash is stored. scopes is a JSON array of strings; NULL means unrestricted.
CREATE TABLE IF NOT EXISTS api_keys (
    id           TEXT    PRIMARY KEY,
    user_id      TEXT    NOT NULL,
    key_hash     TEXT    NOT NULL UNIQUE,
    key_prefix   TEXT    NOT NULL,
    name         TEXT    NOT NULL,
    scopes       TEXT,
    revoked      INTEGER NOT NULL DEFAULT 0,
    expires_at   BIGINT,
    last_used_at BIGINT,
    created_at   BIGINT  NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_api_keys_user ON api_keys (user_id);

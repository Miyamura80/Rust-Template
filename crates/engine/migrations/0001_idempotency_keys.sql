-- Idempotency records for safe retries of mutating HTTP requests.
--
-- One row per (user_id, route, idempotency_key). The row is inserted to claim
-- the key before the command runs (completed_at NULL = in flight); once the
-- command succeeds, the response is cached and replayed on retries.
--
-- Portable SQL: runs unchanged on SQLite and Postgres (timestamps are unix ms).
CREATE TABLE IF NOT EXISTS idempotency_keys (
    user_id         TEXT    NOT NULL,
    route           TEXT    NOT NULL,
    idempotency_key TEXT    NOT NULL,
    request_hash    TEXT    NOT NULL,
    status_code     INTEGER,
    response_body   TEXT,
    created_at      BIGINT  NOT NULL,
    completed_at    BIGINT,
    PRIMARY KEY (user_id, route, idempotency_key)
);

CREATE INDEX IF NOT EXISTS idx_idempotency_keys_created_at ON idempotency_keys (created_at);

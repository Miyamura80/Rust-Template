-- Example feature table backing the note_* commands. Rows are scoped to the
-- caller (owner = Identity.subject, or 'anonymous' with auth disabled).
CREATE TABLE IF NOT EXISTS notes (
    id         TEXT   PRIMARY KEY,
    owner      TEXT   NOT NULL,
    body       TEXT   NOT NULL,
    created_at BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_notes_owner_created ON notes (owner, created_at);

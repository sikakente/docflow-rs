-- Which document an Idempotency-Key belongs to; see ADR 0009. Unlike events,
-- these rows are not history: deleting one only makes its key usable again.
CREATE TABLE upload_keys (
    -- SHA-256 of the key, which is the client's text and may say anything.
    key_hash    TEXT        PRIMARY KEY,
    document_id UUID        NOT NULL,
    -- SHA-256 of the file, to refuse the key for a different one.
    sha256      TEXT        NOT NULL,
    claimed_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- The document event log. One row per event; see ADR 0002 and ADR 0005.
CREATE TABLE events (
    -- Global insertion order, for future projections that tail the whole log.
    id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    document_id UUID        NOT NULL,
    sequence    BIGINT      NOT NULL CHECK (sequence >= 1),
    event_type  TEXT        NOT NULL,
    payload     JSONB       NOT NULL,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- Optimistic concurrency: two writers that read the same stream position
    -- cannot both append the next event.
    CONSTRAINT events_document_sequence_key UNIQUE (document_id, sequence)
);

-- Events are facts. Enforce append-only in the database, not just in code.
CREATE FUNCTION events_reject_change() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'events are append-only: % is not allowed', TG_OP;
END;
$$;

CREATE TRIGGER events_append_only
    BEFORE UPDATE OR DELETE ON events
    FOR EACH ROW EXECUTE FUNCTION events_reject_change();

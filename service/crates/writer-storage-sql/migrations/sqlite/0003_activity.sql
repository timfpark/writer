-- Writing activity metadata (ADR 0005, ADR 0006, ADR 0015):
-- cumulative per-document active writing time, per-local-day workspace totals,
-- and idempotent activity records. Intentionally has no foreign key to `items`
-- so activity survives document deletion and recovery with the same identifier.

CREATE TABLE activity_documents (
    document_id TEXT PRIMARY KEY NOT NULL,
    active_writing_seconds INTEGER NOT NULL DEFAULT 0 CHECK (active_writing_seconds >= 0)
);

CREATE TABLE activity_daily (
    local_date TEXT PRIMARY KEY NOT NULL,
    words_written INTEGER NOT NULL DEFAULT 0 CHECK (words_written >= 0),
    active_writing_seconds INTEGER NOT NULL DEFAULT 0 CHECK (active_writing_seconds >= 0)
);

CREATE TABLE activity_records (
    activity_id TEXT PRIMARY KEY NOT NULL,
    document_id TEXT NOT NULL,
    local_date TEXT NOT NULL,
    active_seconds INTEGER NOT NULL CHECK (active_seconds >= 0),
    words_written INTEGER NOT NULL CHECK (words_written >= 0)
);

CREATE INDEX activity_records_document_id ON activity_records (document_id);
CREATE INDEX activity_records_local_date ON activity_records (local_date);

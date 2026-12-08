-- Generated from migrations/sqlite/. Regenerate with UPDATE_SQL_SCHEMA=1 cargo test -p writer-storage-sql --test schema.

CREATE TABLE activity_daily (
    local_date TEXT PRIMARY KEY NOT NULL,
    words_written INTEGER NOT NULL DEFAULT 0 CHECK (words_written >= 0),
    active_writing_seconds INTEGER NOT NULL DEFAULT 0 CHECK (active_writing_seconds >= 0)
);

CREATE TABLE activity_documents (
    document_id TEXT PRIMARY KEY NOT NULL,
    active_writing_seconds INTEGER NOT NULL DEFAULT 0 CHECK (active_writing_seconds >= 0)
);

CREATE TABLE activity_records (
    activity_id TEXT PRIMARY KEY NOT NULL,
    document_id TEXT NOT NULL,
    local_date TEXT NOT NULL,
    active_seconds INTEGER NOT NULL CHECK (active_seconds >= 0),
    words_written INTEGER NOT NULL CHECK (words_written >= 0)
);

CREATE TABLE agent_ab_stats (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    stats_json TEXT NOT NULL
);

CREATE TABLE agent_artifact_entry_refs (
    entry_id TEXT PRIMARY KEY NOT NULL,
    book_root_id TEXT NOT NULL,
    artifact_kind TEXT NOT NULL,
    entry_key TEXT NOT NULL
);

CREATE TABLE agent_artifact_overrides (
    book_root_id TEXT NOT NULL,
    artifact_kind TEXT NOT NULL,
    entry_key TEXT NOT NULL,
    entry_id TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    fields_json TEXT NOT NULL,
    edited_at TEXT NOT NULL,
    PRIMARY KEY (book_root_id, artifact_kind, entry_key)
);

CREATE TABLE agent_artifact_slices (
    book_root_id TEXT NOT NULL,
    document_id TEXT NOT NULL,
    artifact_kind TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    extracted_at TEXT NOT NULL,
    what_it_read_json TEXT NOT NULL,
    audit_json TEXT NOT NULL,
    entries_json TEXT NOT NULL,
    PRIMARY KEY (book_root_id, document_id, artifact_kind)
);

CREATE TABLE agent_artifact_suppressions (
    book_root_id TEXT NOT NULL,
    artifact_kind TEXT NOT NULL,
    entry_key TEXT NOT NULL,
    entry_id TEXT NOT NULL UNIQUE,
    suppressed_citations_json TEXT NOT NULL,
    deleted_at TEXT NOT NULL,
    PRIMARY KEY (book_root_id, artifact_kind, entry_key)
);

CREATE TABLE agent_dismissals (
    dismissal_id TEXT PRIMARY KEY NOT NULL,
    document_id TEXT NOT NULL,
    agent TEXT NOT NULL,
    quote TEXT NOT NULL,
    quote_sha256 TEXT NOT NULL,
    dismissed_at TEXT NOT NULL,
    UNIQUE (document_id, agent, quote_sha256)
);

CREATE TABLE agent_findings (
    document_id TEXT NOT NULL,
    finding_id TEXT NOT NULL,
    agent TEXT NOT NULL,
    category TEXT NOT NULL,
    confidence REAL NOT NULL,
    note TEXT NOT NULL,
    passages_json TEXT NOT NULL,
    what_it_read_json TEXT NOT NULL,
    audit_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    acted_recorded INTEGER NOT NULL DEFAULT 0 CHECK (acted_recorded IN (0, 1)),
    PRIMARY KEY (document_id, finding_id)
);

CREATE TABLE agent_open_thread_states (
    book_root_id TEXT NOT NULL,
    entry_key TEXT NOT NULL,
    entry_id TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (book_root_id, entry_key)
);

CREATE TABLE agent_reviewed_hashes (
    document_id TEXT NOT NULL,
    passage_content_hash TEXT NOT NULL,
    agent TEXT NOT NULL,
    prompt_version TEXT NOT NULL,
    reviewed_at TEXT NOT NULL,
    PRIMARY KEY (document_id, passage_content_hash, agent, prompt_version)
);

CREATE TABLE agent_settings (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    settings_json TEXT NOT NULL
);

CREATE TABLE agent_snapshot_refs (
    snapshot_id TEXT NOT NULL REFERENCES agent_snapshots(snapshot_id) ON DELETE CASCADE,
    owner_kind TEXT NOT NULL CHECK (owner_kind IN ('thread', 'finding')),
    owner_id TEXT NOT NULL,
    PRIMARY KEY (snapshot_id, owner_kind, owner_id)
);

CREATE TABLE agent_snapshots (
    snapshot_id TEXT PRIMARY KEY NOT NULL,
    content TEXT NOT NULL,
    word_count INTEGER NOT NULL CHECK (word_count >= 0),
    byte_length INTEGER NOT NULL CHECK (byte_length >= 0),
    created_at TEXT NOT NULL
);

CREATE TABLE agent_threads (
    thread_id TEXT PRIMARY KEY NOT NULL,
    document_id TEXT NOT NULL,
    document_title TEXT NOT NULL,
    document_deleted INTEGER NOT NULL DEFAULT 0 CHECK (document_deleted IN (0, 1)),
    finding_id TEXT UNIQUE,
    pinned_finding_json TEXT,
    title TEXT NOT NULL,
    unread INTEGER NOT NULL DEFAULT 0 CHECK (unread IN (0, 1)),
    streaming INTEGER NOT NULL DEFAULT 0 CHECK (streaming IN (0, 1)),
    last_turn_snapshot_id TEXT,
    last_turn_draft_snapshot_id TEXT,
    turn_count INTEGER NOT NULL DEFAULT 0 CHECK (turn_count >= 0),
    created_at TEXT NOT NULL,
    last_activity_at TEXT NOT NULL
);

CREATE TABLE agent_turns (
    turn_id TEXT PRIMARY KEY NOT NULL,
    thread_id TEXT NOT NULL REFERENCES agent_threads(thread_id) ON DELETE CASCADE,
    sequence INTEGER NOT NULL CHECK (sequence >= 1),
    initiator TEXT NOT NULL,
    user_message TEXT NOT NULL,
    assistant_reply TEXT NOT NULL,
    status TEXT NOT NULL,
    error_code TEXT,
    draft_snapshot_id TEXT NOT NULL,
    continued_against_current_draft INTEGER NOT NULL DEFAULT 0 CHECK (continued_against_current_draft IN (0, 1)),
    selection_json TEXT,
    added_documents_json TEXT NOT NULL,
    what_it_read_json TEXT NOT NULL,
    audit_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    completed_at TEXT,
    suggestion_outcome TEXT,
    UNIQUE (thread_id, sequence)
);

CREATE TABLE contents (
    item_id TEXT PRIMARY KEY NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    markdown TEXT NOT NULL,
    revision TEXT NOT NULL
, blob_hash TEXT NOT NULL DEFAULT '');

CREATE TABLE history_blobs (
    hash TEXT PRIMARY KEY NOT NULL,
    markdown TEXT NOT NULL
);

CREATE TABLE history_commit_item_stats (
    commit_hash TEXT NOT NULL REFERENCES history_commits(hash),
    seq INTEGER NOT NULL,
    item_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('folder', 'document')),
    words_added INTEGER NOT NULL CHECK (words_added >= 0),
    words_removed INTEGER NOT NULL CHECK (words_removed >= 0),
    chars_added INTEGER NOT NULL CHECK (chars_added >= 0),
    chars_removed INTEGER NOT NULL CHECK (chars_removed >= 0),
    word_count INTEGER NOT NULL CHECK (word_count >= 0),
    char_count INTEGER NOT NULL CHECK (char_count >= 0),
    PRIMARY KEY (commit_hash, item_id)
);

CREATE TABLE history_commit_stats (
    commit_hash TEXT PRIMARY KEY NOT NULL REFERENCES history_commits(hash),
    stats_version INTEGER NOT NULL,
    words_added INTEGER NOT NULL CHECK (words_added >= 0),
    words_removed INTEGER NOT NULL CHECK (words_removed >= 0),
    chars_added INTEGER NOT NULL CHECK (chars_added >= 0),
    chars_removed INTEGER NOT NULL CHECK (chars_removed >= 0),
    total_words INTEGER NOT NULL CHECK (total_words >= 0),
    total_chars INTEGER NOT NULL CHECK (total_chars >= 0)
);

CREATE TABLE history_commits (
    hash TEXT PRIMARY KEY NOT NULL,
    seq INTEGER NOT NULL UNIQUE,
    tree_hash TEXT NOT NULL REFERENCES history_trees(hash),
    parent_hash TEXT REFERENCES history_commits(hash),
    kind TEXT NOT NULL CHECK (kind IN ('commit', 'snapshot')),
    message TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE history_head (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    commit_hash TEXT REFERENCES history_commits(hash)
);

CREATE TABLE history_trees (
    hash TEXT PRIMARY KEY NOT NULL,
    canonical_json TEXT NOT NULL
);

CREATE TABLE items (
    id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('folder', 'document')),
    parent_id TEXT REFERENCES items(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK (position >= 0),
    title TEXT NOT NULL,
    language TEXT CHECK (
        (kind = 'folder' AND language IS NULL)
        OR (kind = 'document' AND language IN ('en', 'es'))
    )
);

CREATE INDEX activity_records_document_id ON activity_records (document_id);

CREATE INDEX activity_records_local_date ON activity_records (local_date);

CREATE INDEX history_commit_item_stats_item_seq
    ON history_commit_item_stats (item_id, seq DESC);

CREATE INDEX history_commits_seq_desc ON history_commits (seq DESC);

CREATE INDEX idx_agent_artifact_entry_refs_book
    ON agent_artifact_entry_refs (book_root_id);

CREATE INDEX idx_agent_artifact_slices_book_kind
    ON agent_artifact_slices (book_root_id, artifact_kind);

CREATE INDEX idx_agent_dismissals_document ON agent_dismissals (document_id);

CREATE INDEX idx_agent_findings_finding_id ON agent_findings (finding_id);

CREATE INDEX idx_agent_snapshot_refs_owner ON agent_snapshot_refs (owner_kind, owner_id);

CREATE INDEX idx_agent_threads_activity
    ON agent_threads (last_activity_at DESC, thread_id DESC);

CREATE INDEX idx_agent_threads_document_activity
    ON agent_threads (document_id, last_activity_at DESC, thread_id DESC);

CREATE INDEX idx_agent_turns_thread_sequence
    ON agent_turns (thread_id, sequence ASC);

CREATE INDEX idx_items_parent_position ON items (parent_id, position);

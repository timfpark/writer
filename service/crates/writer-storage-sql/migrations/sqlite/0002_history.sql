-- ADR 0015: Content-addressed workspace history, sparse per-commit progress
-- statistics, and full 64-hex `blob_hash` on working `contents`.

ALTER TABLE contents ADD COLUMN blob_hash TEXT NOT NULL DEFAULT '';

CREATE TABLE history_blobs (
    hash TEXT PRIMARY KEY NOT NULL,
    markdown TEXT NOT NULL
);

CREATE TABLE history_trees (
    hash TEXT PRIMARY KEY NOT NULL,
    canonical_json TEXT NOT NULL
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

CREATE INDEX history_commits_seq_desc ON history_commits (seq DESC);

CREATE TABLE history_head (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    commit_hash TEXT REFERENCES history_commits(hash)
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

CREATE INDEX history_commit_item_stats_item_seq
    ON history_commit_item_stats (item_id, seq DESC);

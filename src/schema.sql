CREATE TABLE accounts (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    name      TEXT NOT NULL,
    email     TEXT NOT NULL UNIQUE COLLATE NOCASE,
    full_name TEXT NOT NULL,
    provider  TEXT NOT NULL,
    username  TEXT NOT NULL,
    imap_host TEXT NOT NULL,
    imap_port INTEGER NOT NULL,
    smtp_host TEXT NOT NULL,
    smtp_port INTEGER NOT NULL,
    color     INTEGER NOT NULL
) STRICT;

CREATE TABLE folders (
    id           INTEGER PRIMARY KEY,
    account_id   INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    uid_validity INTEGER,
    UNIQUE (account_id, name)
) STRICT;

CREATE TABLE messages (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    folder_id       INTEGER NOT NULL REFERENCES folders (id) ON DELETE CASCADE,
    uid             INTEGER NOT NULL,
    from_name       TEXT NOT NULL,
    from_addr       TEXT NOT NULL,
    recipients      TEXT NOT NULL,
    subject         TEXT NOT NULL,
    preview         TEXT NOT NULL DEFAULT '',
    date            INTEGER NOT NULL,
    seen            INTEGER NOT NULL,
    flagged         INTEGER NOT NULL,
    answered        INTEGER NOT NULL,
    has_attachments INTEGER NOT NULL,
    body            TEXT,
    UNIQUE (folder_id, uid)
) STRICT;

CREATE INDEX messages_date ON messages (date DESC, id DESC);

CREATE VIRTUAL TABLE messages_fts USING fts5 (
    from_name, from_addr, subject, body,
    content = 'messages', content_rowid = 'id',
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TRIGGER messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts (rowid, from_name, from_addr, subject, body)
    VALUES (new.id, new.from_name, new.from_addr, new.subject, new.body);
END;

CREATE TRIGGER messages_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts (messages_fts, rowid, from_name, from_addr, subject, body)
    VALUES ('delete', old.id, old.from_name, old.from_addr, old.subject, old.body);
END;

CREATE TRIGGER messages_au AFTER UPDATE OF from_name, from_addr, subject, body ON messages BEGIN
    INSERT INTO messages_fts (messages_fts, rowid, from_name, from_addr, subject, body)
    VALUES ('delete', old.id, old.from_name, old.from_addr, old.subject, old.body);
    INSERT INTO messages_fts (rowid, from_name, from_addr, subject, body)
    VALUES (new.id, new.from_name, new.from_addr, new.subject, new.body);
END;

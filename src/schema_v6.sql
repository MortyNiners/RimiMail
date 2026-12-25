-- Cum intră contul: 'password' sau 'browser'. Secretul stă în keyring, nu aici.
ALTER TABLE accounts ADD COLUMN login TEXT NOT NULL DEFAULT 'password';

-- Mesaje vechi găsite pe server, în afara ferestrei sincronizate. Sincronizarea nu ține seama de
-- ele: altfel ar descărca tot ce e între ele și fereastră.
CREATE TABLE strays (
    message INTEGER PRIMARY KEY REFERENCES messages (id) ON DELETE CASCADE,
    -- Când a fost găsit ultima dată.
    at      INTEGER NOT NULL
) STRICT;
CREATE INDEX strays_at ON strays (at);

-- Invitația dintr-un mesaj, așa cum a venit. Separat de messages, ca să nu stea după html.
CREATE TABLE invites (
    message INTEGER PRIMARY KEY REFERENCES messages (id) ON DELETE CASCADE,
    ics     TEXT NOT NULL
) STRICT;

-- Ce a răspuns utilizatorul. Legat de eveniment, nu de mesaj: mutat, mesajul primește alt rând.
CREATE TABLE replies (
    account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    -- UID și RECURRENCE-ID; al doilea e gol pentru evenimentul întreg.
    event      TEXT NOT NULL CHECK (event <> ''),
    instance   TEXT NOT NULL DEFAULT '',
    sequence   INTEGER NOT NULL,
    -- 0 particip, 1 poate, 2 nu.
    answer     INTEGER NOT NULL CHECK (answer IN (0, 1, 2)),
    PRIMARY KEY (account_id, event, instance)
) STRICT, WITHOUT ROWID;

-- Răspunsul la o invitație, trimis odată cu mesajul; gol la celelalte.
ALTER TABLE outbox ADD COLUMN calendar TEXT NOT NULL DEFAULT '';

-- Mesajele cu invitații descărcate de versiuni vechi: la deschidere se cer încă o dată. Cele deschise
-- (1) primesc -1, ca textul lor să nu se uite niciodată.
UPDATE messages SET content_version = CASE content_version WHEN 1 THEN -1 ELSE 0 END
WHERE partial = 0 AND content_version <> 0 AND id IN (
    SELECT message_id FROM parts WHERE mime IN ('text/calendar', 'application/ics') OR name LIKE '%.ics');

-- Regulile pentru mesajele noi din Inbox. Cea mai veche are id-ul cel mai mic.
CREATE TABLE rules (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    field      TEXT NOT NULL CHECK (field IN ('from', 'subject')),
    value      TEXT NOT NULL COLLATE NOCASE CHECK (length(trim(value)) >= 2),
    -- Nicio regulă nu șterge și nu trimite în Spam.
    action     TEXT NOT NULL CHECK (action IN ('folder', 'archive', 'seen', 'star')),
    -- NULL = toate conturile. Un dosar e mereu al unui cont.
    account_id INTEGER REFERENCES accounts (id) ON DELETE CASCADE,
    -- Numele de pe server, nu id-ul: un dosar dispărut și revenit primește alt id.
    folder     TEXT NOT NULL DEFAULT '',
    created    INTEGER NOT NULL,
    CHECK ((action = 'folder') = (folder <> '')),
    CHECK (action <> 'folder' OR account_id IS NOT NULL)
) STRICT;
-- Pentru aceeași condiție, la același cont, un mesaj se mută într-un singur loc.
CREATE UNIQUE INDEX rules_once ON rules (
    field, value, coalesce(account_id, 0), CASE WHEN action IN ('folder', 'archive') THEN 'move' ELSE action END);

-- Mesajele de care s-a ocupat deja o regulă: readuse în Inbox, rămân acolo.
CREATE TABLE ruled (
    account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    -- Message-ID sau, în lipsa lui, data, apoi expeditorul și subiectul.
    mail       TEXT NOT NULL CHECK (mail <> ''),
    at         INTEGER NOT NULL,
    PRIMARY KEY (account_id, mail)
) STRICT, WITHOUT ROWID;

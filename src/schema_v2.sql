-- seen/flagged/answered = starea de pe server, scrisă doar de motor.
-- want_* = ce a cerut utilizatorul și serverul nu a confirmat încă.
ALTER TABLE messages ADD COLUMN want_seen     INTEGER CHECK (want_seen     IN (0, 1));
ALTER TABLE messages ADD COLUMN want_flagged  INTEGER CHECK (want_flagged  IN (0, 1));
ALTER TABLE messages ADD COLUMN want_answered INTEGER CHECK (want_answered IN (0, 1));
-- Mutare cerută; mesajul e ascuns cât timp nu e NULL.
ALTER TABLE messages ADD COLUMN move_to       TEXT CHECK (move_to IN ('archive', 'trash', 'junk'));
-- >0: se poate anula până atunci (secunde Unix); 0: preluată de motor; -1: copiată, rămâne ștergerea.
ALTER TABLE messages ADD COLUMN move_after    INTEGER;
-- NULL = încă necitit de pe server; '' = mesajul nu are.
ALTER TABLE messages ADD COLUMN message_id    TEXT;
ALTER TABLE messages ADD COLUMN refs          TEXT NOT NULL DEFAULT '';
ALTER TABLE messages ADD COLUMN reply_to      TEXT NOT NULL DEFAULT '';

CREATE INDEX messages_pending ON messages (folder_id)
    WHERE want_seen IS NOT NULL OR want_flagged IS NOT NULL
       OR want_answered IS NOT NULL OR move_to IS NOT NULL;

-- Ciorne și mesaje pe cale să plece. Un mesaj trimis se șterge de aici.
CREATE TABLE outbox (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id  INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    -- sending: predat serverului; unsure: legătura a căzut înainte de confirmare.
    state       TEXT NOT NULL DEFAULT 'draft' CHECK (state IN ('draft', 'sending', 'unsure')),
    recipients  TEXT NOT NULL,
    cc          TEXT NOT NULL,
    bcc         TEXT NOT NULL,
    subject     TEXT NOT NULL,
    body        TEXT NOT NULL,
    in_reply_to TEXT NOT NULL,
    refs        TEXT NOT NULL,
    answers     INTEGER REFERENCES messages (id) ON DELETE SET NULL,
    files       TEXT NOT NULL,
    message_id  TEXT,
    updated     INTEGER NOT NULL
) STRICT;
CREATE INDEX outbox_answers ON outbox (answers) WHERE answers IS NOT NULL;

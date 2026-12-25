-- Rolul dosarului; numele de pe server diferă de la un furnizor la altul.
ALTER TABLE folders ADD COLUMN role         TEXT NOT NULL DEFAULT 'other'
    CHECK (role IN ('inbox', 'archive', 'sent', 'drafts', 'junk', 'trash', 'other'));
-- Numele pentru oameni; gol înseamnă la fel ca `name`.
ALTER TABLE folders ADD COLUMN title        TEXT NOT NULL DEFAULT '';
-- Ce a spus serverul ultima dată și câte dintre acelea erau atunci și aici. Diferența sunt
-- mesaje nedescărcate, deci numărul afișat urmează și ce se schimbă local până la raportul următor.
ALTER TABLE folders ADD COLUMN unread       INTEGER NOT NULL DEFAULT 0;
ALTER TABLE folders ADD COLUMN total        INTEGER NOT NULL DEFAULT 0;
ALTER TABLE folders ADD COLUMN local_unread INTEGER NOT NULL DEFAULT 0;
ALTER TABLE folders ADD COLUMN local_total  INTEGER NOT NULL DEFAULT 0;
-- NULL = nesincronizat niciodată; 0 = sincronizat de o versiune mai veche.
ALTER TABLE folders ADD COLUMN synced_at    INTEGER;
-- Câte mesaje recente se țin sincronizate.
ALTER TABLE folders ADD COLUMN depth        INTEGER NOT NULL DEFAULT 500;
-- Serverul are mesaje mai vechi decât cele descărcate.
ALTER TABLE folders ADD COLUMN more         INTEGER NOT NULL DEFAULT 0;
-- 0 = a dispărut de pe server, dar mai are acțiuni neduse la capăt.
ALTER TABLE folders ADD COLUMN listed       INTEGER NOT NULL DEFAULT 1;

UPDATE folders SET role = 'inbox' WHERE name = 'INBOX';
UPDATE folders SET synced_at = 0 WHERE uid_validity IS NOT NULL;

-- Înlocuiește move_to, care rămâne nefolosit: lista de valori permise a unei coloane nu se
-- poate schimba, iar refacerea tabelului ar pune în pericol acțiunile și indexul de căutare.
ALTER TABLE messages ADD COLUMN target          TEXT
    CHECK (target IN ('archive', 'trash', 'junk', 'inbox', 'folder', 'delete'));
-- Doar pentru target = 'folder'. Dacă dosarul dispare, mutarea se refuză.
ALTER TABLE messages ADD COLUMN target_folder   INTEGER REFERENCES folders (id) ON DELETE SET NULL;
-- De când amână serverul o mutare preluată; după o oră se renunță la ea.
ALTER TABLE messages ADD COLUMN busy_since      INTEGER;
-- 0 = conținut salvat de o versiune veche, fără html și atașamente.
ALTER TABLE messages ADD COLUMN content_version INTEGER NOT NULL DEFAULT 0;
-- Conținutul s-a descărcat doar parțial; pot exista și alte atașamente.
ALTER TABLE messages ADD COLUMN partial         INTEGER NOT NULL DEFAULT 0;
-- Ultima, ca listele să nu treacă prin el ca să ajungă la celelalte coloane.
ALTER TABLE messages ADD COLUMN html            TEXT;

UPDATE messages SET target = move_to, move_to = NULL WHERE move_to IS NOT NULL;

DROP INDEX messages_pending;
CREATE INDEX messages_pending ON messages (folder_id)
    WHERE want_seen IS NOT NULL OR want_flagged IS NOT NULL
       OR want_answered IS NOT NULL OR target IS NOT NULL;
CREATE INDEX messages_target ON messages (target_folder) WHERE target_folder IS NOT NULL;
-- Numerele din bara laterală, fără să se citească mesajele.
CREATE INDEX messages_counts ON messages (folder_id, target, want_seen, seen);

-- Copiile aceluiași mesaj din alte dosare.
CREATE INDEX messages_copies ON messages (message_id) WHERE message_id <> '';

CREATE TABLE parts (
    message_id INTEGER NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
    idx        INTEGER NOT NULL,
    name       TEXT NOT NULL,
    mime       TEXT NOT NULL,
    size       INTEGER NOT NULL,
    inline     INTEGER NOT NULL,
    cid        TEXT NOT NULL,
    -- Doar imaginile mici din text; restul se cer serverului când e nevoie.
    data       BLOB,
    PRIMARY KEY (message_id, idx)
) STRICT;

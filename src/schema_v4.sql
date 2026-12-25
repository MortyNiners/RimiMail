-- Coloanele noi stau după `html`, dar listele nu trec prin el: NULL, 0 și 1 se citesc din
-- antetul rândului.

-- Mesaj amânat: ascuns din liste cât timp asleep = 1. După aceea snoozed_until rămâne și ține
-- mesajul sus în listă, la ora la care s-a întors. E doar local, legat de rând: dacă mesajul
-- pleacă din dosar, se termină și amânarea.
ALTER TABLE messages ADD COLUMN snoozed_until INTEGER;
ALTER TABLE messages ADD COLUMN asleep        INTEGER NOT NULL DEFAULT 0 CHECK (asleep IN (0, 1));
-- De câte ori s-a cerut începutul textului pentru `preview`; de la 2 nu se mai cere singur.
ALTER TABLE messages ADD COLUMN preview_tries INTEGER NOT NULL DEFAULT 0;
-- Unde se cere dezabonarea: https sau mailto. NULL = nu se poate sau nu se știe.
ALTER TABLE messages ADD COLUMN unsubscribe   TEXT;

ALTER TABLE accounts ADD COLUMN signature     TEXT NOT NULL DEFAULT '';

CREATE INDEX messages_asleep ON messages (snoozed_until) WHERE asleep;
-- Ordinea listelor: un mesaj întors din amânare stă la ora întoarcerii.
DROP INDEX messages_date;
CREATE INDEX messages_date ON messages (coalesce(snoozed_until, date) DESC, id DESC);
DROP INDEX messages_counts;
CREATE INDEX messages_counts ON messages (folder_id, target, asleep, want_seen, seen);

-- Mesajele pomenite în References, câte unul pe rând, pentru conversații. Se scrie odată cu
-- messages.refs; rândurile vechi le completează aplicația la trecerea pe această versiune.
CREATE TABLE links (
    ref     TEXT NOT NULL,
    message INTEGER NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
    PRIMARY KEY (ref, message)
) STRICT, WITHOUT ROWID;
CREATE INDEX links_message ON links (message);

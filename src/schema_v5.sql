-- De la cine vine fiecare mesaj (vezi kinds.rs). Separat de messages, fiindcă acolo coloanele noi ar
-- sta după html, iar scrierea lor ar rescrie tot mesajul. Fără rând, sau cu signals NULL, antetul nu
-- s-a citit încă, iar felul se bănuiește după adresă.
CREATE TABLE sorting (
    message  INTEGER PRIMARY KEY REFERENCES messages (id) ON DELETE CASCADE,
    -- Semnele din antet, câte un bit. Se păstrează pentru o regulă mai bună, fără o nouă descărcare.
    signals  INTEGER,
    -- Unde îl pune Gmail; NULL = neîntrebat.
    category INTEGER,
    -- 0 om, 1 notificare, 2 newsletter: ce iese din cele de mai sus.
    kind     INTEGER CHECK (kind IN (0, 1, 2)),
    -- De câte ori s-a cerut antetul fără răspuns; de la 2 nu se mai cere.
    tries    INTEGER NOT NULL DEFAULT 0
) STRICT;

-- Grupul ales de utilizator pentru un expeditor, la toate conturile. Adresele au litere mici.
CREATE TABLE senders (
    address TEXT PRIMARY KEY,
    kind    INTEGER NOT NULL CHECK (kind IN (0, 1, 2))
) STRICT, WITHOUT ROWID;

-- Cui i-a scris utilizatorul: oameni, orice ar spune antetul. Se umple din mesajele trimise.
CREATE TABLE contacts (
    address    TEXT NOT NULL,
    account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    PRIMARY KEY (address, account_id)
) STRICT, WITHOUT ROWID;

-- De câte ori s-a cerut lista destinatarilor din Trimise, unde dosarul nu a fost deschis niciodată;
-- de la 2 nu se mai cere.
ALTER TABLE accounts ADD COLUMN sent_tries INTEGER NOT NULL DEFAULT 0;

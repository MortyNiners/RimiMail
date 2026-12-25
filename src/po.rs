//! Citirea fișierelor .po. O folosesc `build.rs`, care le pune în program, și testele.

/// Ce desparte contextul de text într-o cheie, ca în fișierele .mo.
pub const CONTEXT: char = '\u{4}';

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Rândurile „# …”, scrise de traducători.
    pub notes: Vec<String>,
    pub fuzzy: bool,
    pub context: Option<String>,
    pub id: String,
    pub plural: Option<String>,
    /// Traducerea sau, la plural, toate formele.
    pub forms: Vec<String>,
}

impl Entry {
    pub fn key(&self) -> String {
        match &self.context {
            Some(context) => format!("{context}{CONTEXT}{}", self.id),
            None => self.id.clone(),
        }
    }

    pub fn done(&self) -> bool {
        !self.fuzzy && !self.forms.is_empty() && self.forms.iter().all(|form| !form.is_empty())
    }
}

/// Câmpul în care continuă un rând care începe cu ghilimele.
enum Field {
    None,
    Context,
    Id,
    Plural,
    Form,
}

/// Antetul e intrarea cu `id` gol. Intrările scoase din uz („#~”) se sar.
pub fn parse(text: &str) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    let mut entry = Entry::default();
    let mut field = Field::None;
    for (number, line) in (1..).zip(text.lines()) {
        let line = line.trim();
        let wrong = |what: &str| format!("rândul {number}: {what}");
        if line.is_empty() {
            continue;
        }
        // După o traducere, orice altceva decât încă o formă începe altă intrare.
        if matches!(field, Field::Form) && !line.starts_with('"') && !line.starts_with("msgstr") {
            entries.push(std::mem::take(&mut entry));
            field = Field::None;
        }
        if let Some(comment) = line.strip_prefix('#') {
            match comment.chars().next() {
                Some(',') => entry.fuzzy |= comment[1..].split(',').any(|flag| flag.trim() == "fuzzy"),
                Some('.' | ':' | '~' | '|') => {}
                _ => entry.notes.push(comment.trim().to_owned()),
            }
            continue;
        }
        let quoted = if line.starts_with('"') {
            line
        } else {
            let (word, rest) = line.split_once(char::is_whitespace).ok_or_else(|| wrong("lipsește textul"))?;
            field = match (word, &field) {
                ("msgctxt", Field::None) => {
                    entry.context = Some(String::new());
                    Field::Context
                }
                ("msgid", Field::None | Field::Context) => Field::Id,
                ("msgid_plural", Field::Id) => {
                    entry.plural = Some(String::new());
                    Field::Plural
                }
                ("msgid_plural", Field::None | Field::Context) => return Err(wrong("lipsește msgid")),
                ("msgctxt" | "msgid" | "msgid_plural", _) => return Err(wrong("intrarea dinainte nu are msgstr")),
                ("msgstr", Field::Id) => {
                    entry.forms.push(String::new());
                    Field::Form
                }
                (_, Field::Plural | Field::Form) if entry.plural.is_some() && word == format!("msgstr[{}]", entry.forms.len()) => {
                    entry.forms.push(String::new());
                    Field::Form
                }
                _ => return Err(wrong("cuvânt necunoscut sau în alt loc")),
            };
            rest.trim()
        };
        let part = unquote(quoted).ok_or_else(|| wrong("ghilimele greșite"))?;
        match field {
            Field::None => return Err(wrong("text fără loc")),
            Field::Context => entry.context.get_or_insert_default().push_str(&part),
            Field::Id => entry.id.push_str(&part),
            Field::Plural => entry.plural.get_or_insert_default().push_str(&part),
            Field::Form => entry.forms.last_mut().expect("are o formă").push_str(&part),
        }
    }
    match field {
        Field::Form => entries.push(entry),
        Field::None => {}
        _ => return Err("ultima intrare nu are traducere".to_owned()),
    }
    Ok(entries)
}

fn unquote(text: &str) -> Option<String> {
    let inside = text.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inside.len());
    let mut chars = inside.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next()? {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                c @ ('"' | '\\') => c,
                _ => return None,
            },
            '"' => return None,
            c => c,
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_read() {
        let text = concat!(
            "msgid \"\"\nmsgstr \"\"\n\"Language: de\\n\"\n\n",
            "# de la un traducător\n#. en: Move\n#: src/a.rs\n#, fuzzy, python-brace-format\nmsgctxt \"dosar\"\nmsgid \"Mută „{x}”\"\nmsgstr \"Ver\"\n\"schieben \\\"{x}\\\"\"\n\n",
            "msgid \"1 mesaj\"\nmsgid_plural \"{n} de mesaje\"\nmsgstr[0] \"1 Nachricht\"\nmsgstr[1] \"{n} Nachrichten\"\n",
            "msgid \"Gol\"\nmsgstr \"\"\n#~ msgid \"vechi\"\n",
        );
        let found = parse(text).unwrap();
        assert_eq!(found.len(), 4);
        assert_eq!((found[0].id.as_str(), found[0].forms[0].as_str()), ("", "Language: de\n"));
        assert_eq!((found[1].key().as_str(), found[1].forms[0].as_str()), ("dosar\u{4}Mută „{x}”", "Verschieben \"{x}\""));
        assert!(found[1].fuzzy && !found[1].done() && found[1].notes == ["de la un traducător"]);
        assert_eq!((found[2].plural.as_deref(), found[2].forms.len(), found[2].done()), (Some("{n} de mesaje"), 2, true));
        assert!(!found[3].done());
        for bad in [
            "msgid \"a\"", "\"a\"", "msgid \"a\nmsgstr \"\"", "msgid \"a\"\nmsgstr[1] \"\"", "msgid \"a\\q\"\nmsgstr \"\"", "altceva \"a\"",
            "msgid \"a\"\nmsgid \"b\"\nmsgstr \"x\"", "msgid \"a\"\nmsgctxt \"c\"\nmsgid \"b\"\nmsgstr \"x\"", "msgctxt \"c\"\nmsgstr \"x\"",
            "msgid \"a\"\nmsgid_plural \"b\"\nmsgid_plural \"c\"\nmsgstr[0] \"x\"", "msgid \"a\"\nmsgstr \"x\"\nmsgstr \"y\"",
            "msgid \"a\"\nmsgid_plural \"b\"\nmsgstr \"x\"",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}

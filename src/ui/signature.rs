//! Semnătura din textul unui mesaj: unde se pune, cum se schimbă odată cu contul și cum se
//! recunoaște, ca să nu apară niciodată de două ori.

use crate::{i18n, text};

/// Prima linie a unui mesaj redirecționat.
const FORWARDED: &str = mark!("---------- Mesaj redirecționat ----------");

pub fn forwarded() -> &'static str {
    i18n::of(FORWARDED)
}

fn clean(signature: &str) -> &str {
    signature.trim_end().trim_start_matches(['\n', '\r'])
}

/// Unde se termină textul propriu și începe citatul sau mesajul redirecționat.
fn own_end(body: &str) -> usize {
    let quote = match text::split_quote(body) {
        (own, Some(_)) => own.len(),
        _ => body.len(),
    };
    // Ciorna poate fi scrisă cât interfața era în altă limbă.
    let forwarded = i18n::every(FORWARDED)
        .flat_map(|mark| body.match_indices(mark))
        .map(|(at, _)| at)
        .filter(|at| *at == 0 || body[..*at].ends_with('\n'))
        .min();
    let end = forwarded.map_or(quote, |at| at.min(quote));
    // Rândurile goale dinaintea citatului rămân ale lui.
    if end < body.len() { body[..end].trim_end().len() } else { end }
}

/// Locul semnăturii, ca rânduri întregi, în textul propriu.
fn find(body: &str, signature: &str) -> Option<(usize, usize)> {
    let own = &body[..own_end(body)];
    let whole = |(at, _): &(usize, &str)| {
        let end = at + signature.len();
        (*at == 0 || own[..*at].ends_with('\n')) && (end == own.len() || own[end..].starts_with('\n'))
    };
    if signature.is_empty() {
        return None;
    }
    own.rmatch_indices(signature).find(whole).map(|(at, _)| (at, at + signature.len()))
}

/// Mesajul nou cu semnătura sub locul în care se scrie, deasupra citatului.
pub fn add(body: &str, signature: &str) -> String {
    match change(body, "", signature) {
        Some((start, end, new)) => format!("{}{new}{}", &body[..start], &body[end..]),
        None => body.to_owned(),
    }
}

/// Ce se înlocuiește când se schimbă contul: de unde, până unde (în octeți) și cu ce. None:
/// nimic, fiindcă semnătura veche a fost schimbată sau ștearsă chiar de utilizator.
pub fn change(body: &str, old: &str, new: &str) -> Option<(usize, usize, String)> {
    let (old, new) = (clean(old), clean(new));
    if old == new {
        return None;
    }
    if old.is_empty() {
        let end = body[..own_end(body)].trim_end().len();
        return find(body, new).is_none().then(|| (end, end, format!("\n\n{new}")));
    }
    let (start, end) = find(body, old)?;
    if !new.is_empty() {
        return Some((start, end, new.to_owned()));
    }
    let before = body[..start].strip_suffix('\n').unwrap_or(&body[..start]);
    let before = before.strip_suffix('\n').unwrap_or(before);
    Some((before.len(), end, String::new()))
}

/// Are mesajul această semnătură, neschimbată?
pub fn has(body: &str, signature: &str) -> bool {
    find(body, clean(signature)).is_some()
}

/// Ce a scris utilizatorul, fără semnătură: un mesaj doar cu ea e tot gol.
pub fn without(body: &str, signature: &str) -> String {
    match find(body, clean(signature)) {
        Some((start, end)) => format!("{}{}", &body[..start], &body[end..]),
        None => body.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SANDA: &str = "Sanda Vieru\n0740 000 000";
    const REPLY: &str = "\n\nPe 14 mar., Ana a scris:\n> Bună,\n> ne vedem?\n";

    fn swap(body: &str, old: &str, new: &str) -> String {
        let Some((start, end, text)) = change(body, old, new) else { return body.to_owned() };
        format!("{}{text}{}", &body[..start], &body[end..])
    }

    #[test]
    fn it_goes_above_the_quote() {
        assert_eq!(add("", SANDA), format!("\n\n{SANDA}"));
        assert_eq!(add("Bună,", SANDA), format!("Bună,\n\n{SANDA}"));
        assert_eq!(add(REPLY, SANDA), format!("\n\n{SANDA}{REPLY}"));
        let forward = format!("\n\n{FORWARDED}\nDe la: Ana\n\nBună\n> vechi\n");
        assert_eq!(add(&forward, SANDA), format!("\n\n{SANDA}{forward}"));
        for none in ["", " \n "] {
            assert_eq!(add(REPLY, none), REPLY);
        }
        assert_eq!(add("", &format!("\n{SANDA}\n\n")), format!("\n\n{SANDA}"));
    }

    #[test]
    fn drafts_from_any_language_split_right() {
        for language in &i18n::LANGUAGES {
            let forward = i18n::testing::with(language.code, || format!("\n\n{}\nDe la: Ana\n\nBună\n", forwarded()));
            let signed = add(&forward, SANDA);
            assert_eq!(signed, format!("\n\n{SANDA}{forward}"), "{}", language.code);
            assert_eq!(without(&signed, SANDA).trim(), forward.trim(), "{}", language.code);
        }
        // În mijlocul unui rând nu începe nimic, dar rândul adevărat de după el se găsește.
        let forward = format!("Vezi {FORWARDED}\n\n{FORWARDED}\nDe la: Ana\n");
        assert_eq!(add(&forward, SANDA), format!("Vezi {FORWARDED}\n\n{SANDA}\n\n{FORWARDED}\nDe la: Ana\n"));
    }

    #[test]
    fn it_is_never_there_twice() {
        let once = add(REPLY, SANDA);
        assert_eq!(add(&once, SANDA), once);
        assert_eq!(swap(&once, SANDA, SANDA), once);
        // Dus și întors între conturi, textul rămâne același.
        for between in ["Alt nume", "", "Sanda Vieru"] {
            assert_eq!(swap(&swap(&once, SANDA, between), between, SANDA), once, "{between:?}");
        }
        let written = add(REPLY, SANDA).replacen("\n\n", "Da, la 5.\n\n", 1);
        assert_eq!(swap(&written, SANDA, ""), format!("Da, la 5.{REPLY}"));
        assert_eq!(swap(&swap(&written, SANDA, "S. V."), "S. V.", SANDA), written);
    }

    #[test]
    fn a_changed_signature_belongs_to_the_user() {
        let edited = add(REPLY, SANDA).replace("0740", "0741");
        assert_eq!(change(&edited, SANDA, "Alt nume"), None);
        assert_eq!(change(REPLY, SANDA, "Alt nume"), None);
        // Aceleași cuvinte din citat sau din mijlocul unui rând nu sunt semnătura.
        assert!(!has(&format!("\n\nPe 14 mar., Sanda a scris:\n> {SANDA}"), SANDA));
        assert!(!has("Întreabă pe Sanda Vieru", "Sanda Vieru"));
        assert!(!has("", ""));
    }

    #[test]
    fn a_message_with_only_a_signature_is_empty() {
        assert!(without(&add("", SANDA), SANDA).trim().is_empty());
        assert_eq!(without("Bună", SANDA), "Bună");
        assert_eq!(without("Bună", ""), "Bună");
    }
}

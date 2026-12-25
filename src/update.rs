//! O dată pe zi, întreabă pagina versiunilor care e ultima. Doar anunță; nu descarcă nimic.

use std::path::Path;

use crate::web::{self, Answer, Request};

/// Pagina ultimei versiuni. Trimite mai departe la `…/releases/tag/<versiune>`.
pub const PAGE: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/latest");
const HOST: &str = "github.com";
const DAY: i64 = 24 * 60 * 60;

/// Flatpak și pachetele făcute cu `RIMIMAIL_UPDATES=off` sunt înnoite de magazinul lor.
pub fn possible() -> bool {
    option_env!("RIMIMAIL_UPDATES") != Some("off") && !Path::new("/.flatpak-info").exists()
}

/// A trecut o zi, sau ceasul a fost dat înapoi.
pub fn due(last: i64, now: i64) -> bool {
    !(0..DAY).contains(&now.saturating_sub(last))
}

/// Ultima versiune publicată. Orice problemă înseamnă doar că azi nu se află.
pub async fn newest() -> Option<String> {
    found(&web::fetch(&request()?).await.ok()?)
}

/// Fără versiunea noastră, limbă sau alt semn: serverul vede doar adresa IP și ce pagină se cere.
fn request() -> Option<Request<'static>> {
    let path = PAGE.strip_prefix("https://")?.strip_prefix(HOST)?;
    Some(Request { method: "HEAD", host: HOST, path, headers: &[], body: b"" })
}

/// Din răspuns rămân doar trei numere; textul serverului nu ajunge pe ecran.
fn found(answer: &Answer) -> Option<String> {
    if !matches!(answer.status, 301 | 302) {
        return None;
    }
    let tag = answer.header("location")?.strip_prefix(concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/tag/"))?;
    numbers(tag.strip_prefix('v').unwrap_or(tag)).map(|[a, b, c]| format!("{a}.{b}.{c}"))
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let number = |part: &str| part.bytes().all(|b| b.is_ascii_digit()).then(|| part.parse().ok())?;
    let parts: Vec<u32> = version.split('.').map(number).collect::<Option<_>>()?;
    parts.try_into().ok()
}

/// O versiune pe care n-o înțelegem nu e mai nouă.
fn is_newer(found: &str, own: &str) -> bool {
    matches!((numbers(found), numbers(own)), (Some(found), Some(own)) if found > own)
}

/// Mai nouă decât programul de acum?
pub fn is_news(found: &str) -> bool {
    is_newer(found, env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::testing::answered;

    async fn told(answer: &str) -> Option<String> {
        found(&answered(&request().unwrap(), &[answer.as_bytes()]).await.0.ok()?)
    }

    #[tokio::test]
    async fn the_newest_version_comes_from_the_redirect() {
        let redirect = |to: &str| format!("HTTP/1.1 302 Found\r\nDate: azi\r\nlocation: {to}\r\nContent-Length: 0\r\n\r\n");
        let ours = env!("CARGO_PKG_REPOSITORY");
        assert_eq!(told(&redirect(&format!("{ours}/releases/tag/v0.12.3"))).await.as_deref(), Some("0.12.3"));
        assert_eq!(told(&redirect(&format!("{ours}/releases/tag/1.0.0"))).await.as_deref(), Some("1.0.0"));
        for elsewhere in [
            // Nicio versiune publicată.
            format!("{ours}/releases"),
            format!("{ours}/releases/tag/"),
            format!("{ours}/releases/tag/v0.2.0-beta"),
            format!("{ours}/releases/tag/v0.2.0/../../x"),
            format!("{ours}2/releases/tag/v0.2.0"),
            format!("http://example.org/?{ours}/releases/tag/v0.2.0"),
        ] {
            assert_eq!(told(&redirect(&elsewhere)).await, None, "{elsewhere}");
        }
        let moved = redirect(&format!("{ours}/releases/tag/v0.2.0"));
        for broken in [moved.replace("302", "200"), moved.replace("302", "500"), moved.replace("location", "loc"), moved[..40].to_owned(), String::new()] {
            assert_eq!(told(&broken).await, None, "{broken:?}");
        }
    }

    #[tokio::test]
    async fn the_question_says_nothing_about_the_user() {
        let seen = answered(&request().unwrap(), &[b""]).await.1;
        let path = PAGE.strip_prefix("https://github.com").unwrap();
        assert_eq!(seen, format!("HEAD {path} HTTP/1.1\r\nHost: github.com\r\nConnection: close\r\n\r\n"));
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(is_newer("0.10.0", "0.9.9") && is_newer("1.0.0", "0.99.99") && is_newer("0.1.1", "0.1.0"));
        for (found, own) in [("0.1.0", "0.1.0"), ("0.1.0", "0.2.0"), ("v0.2.0", "0.1.0"), ("abc", "0.1.0"), ("", "0.1.0"),
            ("1.2", "0.1.0"), ("1.2.3.4", "0.1.0"), ("1..2", "0.1.0"), ("+1.0.0", "0.1.0"), ("99999999999.0.0", "0.1.0"), ("1.0.0", "x")] {
            assert!(!is_newer(found, own), "{found} {own}");
        }
        assert!(!is_news(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn once_a_day_even_if_the_clock_moves() {
        let now = 1_798_000_000;
        assert!(due(0, now) && due(now - DAY, now) && due(now + 1, now) && due(i64::MIN, now) && due(i64::MAX, now));
        assert!(!due(now, now) && !due(now - DAY + 1, now));
    }
}

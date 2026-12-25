//! Conectarea pe pagina furnizorului, în browserul utilizatorului: OAuth 2 cu PKCE și răspunsul
//! primit pe 127.0.0.1.
//!
//! Jetoanele, codurile și corpul cererilor nu ajung niciodată în jurnal sau în textul unei erori.

use std::net::Ipv4Addr;
use std::time::Duration;

use encodify::base64::URL_SAFE_NO_PAD;
use gtk::glib;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::rustls::crypto::aws_lc_rs;

use crate::engine::now;
use crate::imap::{self, MailError, Result};
use crate::provider::{self, Provider};
use crate::{i18n, text};

/// Cât așteptăm utilizatorul în browser.
const PATIENCE: Duration = Duration::from_secs(5 * 60);
/// Cât poate ține deschisă o conexiune cineva de pe acest calculator, și câte deodată.
const VISIT: Duration = Duration::from_secs(5);
const VISITORS: usize = 16;
/// Browserul trimite și cookie-urile altor pagini de pe `localhost`, deci antetul poate fi lung.
const MAX_REQUEST: u64 = 64 * 1024;
const EXCHANGE: Duration = Duration::from_secs(30);
const MAX_ANSWER: u64 = 64 * 1024;
/// Jetonul se înnoiește cu atâtea secunde înainte să expire.
const EARLY: i64 = 300;

/// Cum ne cunosc furnizorii. Se dau la compilare; fără ele, conectarea prin browser nu apare.
const MICROSOFT_ID: &str = given(option_env!("RIMIMAIL_MICROSOFT_ID"), "test-microsoft");
const GOOGLE_ID: &str = given(option_env!("RIMIMAIL_GOOGLE_ID"), "test-google");
/// La un program de pe calculator nu e un secret adevărat; se trimite doar dacă a fost dat.
const GOOGLE_SECRET: &str = given(option_env!("RIMIMAIL_GOOGLE_SECRET"), "");

const fn given(id: Option<&'static str>, test: &'static str) -> &'static str {
    match id {
        _ if cfg!(test) => test,
        Some(id) => id,
        None => "",
    }
}

/// RimiMail, așa cum e înscris la un furnizor.
pub struct App {
    provider: Provider,
    id: &'static str,
    secret: &'static str,
    page: &'static str,
    /// Serverul și calea de unde se iau jetoanele.
    tokens: (&'static str, &'static str),
    scope: &'static str,
    /// Numele calculatorului din adresa de întoarcere, așa cum îl cere furnizorul.
    here: &'static str,
    extra: &'static [(&'static str, &'static str)],
}

impl App {
    /// None când furnizorul nu are așa ceva sau programul a fost compilat fără identificator.
    pub fn of(provider: Provider) -> Option<Self> {
        match provider {
            Provider::Outlook => Self::with(provider, MICROSOFT_ID, ""),
            Provider::Gmail => Self::with(provider, GOOGLE_ID, GOOGLE_SECRET),
            _ => None,
        }
    }

    fn with(provider: Provider, id: &'static str, secret: &'static str) -> Option<Self> {
        if id.is_empty() {
            return None;
        }
        Some(match provider {
            Provider::Outlook => Self {
                provider,
                id,
                secret,
                page: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
                tokens: ("login.microsoftonline.com", "/common/oauth2/v2.0/token"),
                scope: "offline_access https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send",
                here: "localhost",
                extra: &[("response_mode", "query"), ("prompt", "select_account")],
            },
            Provider::Gmail => Self {
                provider,
                id,
                secret,
                page: "https://accounts.google.com/o/oauth2/v2/auth",
                tokens: ("oauth2.googleapis.com", "/token"),
                scope: "https://mail.google.com/",
                here: "127.0.0.1",
                // Altfel Google nu mai dă un jeton de reînnoire celui care s-a mai conectat.
                extra: &[("prompt", "consent")],
            },
            _ => return None,
        })
    }

    fn address(&self, email: &str, back: &str, state: &str, verifier: &str) -> String {
        let challenge = challenge(verifier);
        let mut fields = vec![
            ("client_id", self.id),
            ("response_type", "code"),
            ("redirect_uri", back),
            ("scope", self.scope),
            ("state", state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("login_hint", email),
        ];
        fields.extend(self.extra);
        format!("{}?{}", self.page, form(&fields))
    }

    /// Furnizorul sau utilizatorul nu a dat voie.
    fn refused(&self, email: &str, name: &str) -> MailError {
        let managed = name == "admin_policy_enforced" || is_managed(self.provider, email);
        let text = if managed {
            tr!("Conectarea a fost refuzată. La un cont de serviciu sau de școală, administratorul trebuie întâi să aprobe RimiMail.")
        } else {
            tr!("Conectarea a fost refuzată în browser.")
        };
        MailError::Refused(text.to_owned())
    }
}

/// Un cont Microsoft al unei organizații, unde accesul poate cere aprobarea administratorului.
pub fn is_managed(provider: Provider, email: &str) -> bool {
    provider == Provider::Outlook && !provider::is_personal(email)
}

/// Ce se arată serverelor de mail și până când e bun. Fără `Debug`, ca să nu ajungă în jurnal.
#[derive(Clone)]
pub struct Token {
    pub access: String,
    /// Secunde Unix. Nu un `Instant`: acela stă pe loc cât doarme calculatorul.
    pub until: i64,
}

/// Drumul până la serverele cu jetoane.
pub enum Web {
    Real,
    #[cfg(test)]
    Fake(std::rc::Rc<std::cell::RefCell<testing::Script>>),
}

impl Web {
    async fn post(&self, (host, path): (&str, &str), form: &str) -> Result<(u16, Vec<u8>)> {
        match self {
            Self::Real => {
                let stream = imap::open_tls(host, 443).await?;
                timeout(EXCHANGE, exchange(stream, host, path, form)).await.map_err(|_| MailError::Network)?
            }
            #[cfg(test)]
            Self::Fake(script) => testing::answer(script, form).await,
        }
    }
}

/// Dă lui `show` pagina de deschis și așteaptă răspunsul ei. Întoarce și jetonul de reînnoire.
pub async fn sign_in(web: &Web, app: &App, email: &str, show: impl FnOnce(String)) -> Result<(Token, String)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let back = format!("http://{}:{}", app.here, listener.local_addr()?.port());
    let (verifier, state) = (random::<32>(), random::<16>());
    show(app.address(email, &back, &state, &verifier));
    let Ok(answer) = timeout(PATIENCE, wait(listener, &state)).await else {
        let text = if is_managed(app.provider, email) {
            tr!("Conectarea nu s-a încheiat în browser. La un cont de serviciu sau de școală, administratorul trebuie întâi să aprobe RimiMail.")
        } else {
            tr!("Conectarea nu s-a încheiat în browser. Încearcă din nou.")
        };
        return Err(MailError::Refused(text.to_owned()));
    };
    let answer = answer?;
    let Some(code) = value(&answer, "code") else {
        let name = value(&answer, "error").unwrap_or_default();
        return Err(match failure(200, name, value(&answer, "error_description").unwrap_or_default()) {
            MailError::SignIn => app.refused(email, name),
            other => other,
        });
    };
    let fields = [("grant_type", "authorization_code"), ("code", code), ("redirect_uri", &back), ("code_verifier", &verifier)];
    match ask(web, app, &fields).await {
        Ok((token, Some(refresh))) => Ok((token, refresh)),
        // Fără el, contul ar cere o conectare la fiecare oră.
        Ok((_, None)) => Err(MailError::Server(tr!("Răspuns de neînțeles.").to_owned())),
        Err(MailError::SignIn) if is_managed(app.provider, email) => Err(app.refused(email, "")),
        Err(e) => Err(e),
    }
}

/// Un jeton nou, fără utilizator. Unii furnizori dau odată cu el și alt jeton de reînnoire.
pub async fn renew(web: &Web, app: &App, refresh: &str) -> Result<(Token, Option<String>)> {
    let mut fields = vec![("grant_type", "refresh_token"), ("refresh_token", refresh)];
    if app.provider == Provider::Outlook {
        fields.push(("scope", app.scope));
    }
    ask(web, app, &fields).await
}

async fn ask(web: &Web, app: &App, fields: &[(&str, &str)]) -> Result<(Token, Option<String>)> {
    let mut fields = fields.to_vec();
    fields.push(("client_id", app.id));
    if !app.secret.is_empty() {
        fields.push(("client_secret", app.secret));
    }
    let (status, body) = web.post(app.tokens, &form(&fields)).await?;
    let said: Value = serde_json::from_slice(&body).unwrap_or_default();
    let text = |name: &str| said.get(name).and_then(Value::as_str).unwrap_or_default();
    let access = text("access_token");
    if status != 200 || access.is_empty() {
        return Err(failure(status, text("error"), text("error_description")));
    }
    let lasts = said.get("expires_in").and_then(|n| n.as_i64().or_else(|| n.as_str()?.parse().ok())).unwrap_or(3600);
    let until = now() + (lasts.clamp(0, 24 * 3600) - EARLY).max(0);
    let refresh = Some(text("refresh_token").to_owned()).filter(|r| !r.is_empty());
    Ok((Token { access: access.to_owned(), until }, refresh))
}

/// Ce înseamnă o eroare din standard, pentru cont.
fn failure(status: u16, name: &str, about: &str) -> MailError {
    match name {
        "invalid_grant" | "interaction_required" | "consent_required" | "login_required" | "access_denied"
        | "admin_policy_enforced" => MailError::SignIn,
        // „UNAVAILABLE” spune că merită reîncercat.
        _ if status == 429 || status >= 500 || matches!(name, "temporarily_unavailable" | "server_error") => {
            MailError::Server(format!("[UNAVAILABLE] {}", if name.is_empty() { status.to_string() } else { text::header_line(name, 60) }))
        }
        "" => MailError::Server(tr!("Răspuns de neînțeles.").to_owned()),
        _ => {
            let about = text::header_line(about.lines().next().unwrap_or_default(), 200);
            MailError::Server(format!("{}: {about}", text::header_line(name, 60)))
        }
    }
}

fn random<const N: usize>() -> String {
    let mut bytes = [0; N];
    aws_lc_rs::default_provider().secure_random.fill(&mut bytes).expect("sistemul nu dă numere aleatoare");
    URL_SAFE_NO_PAD.encode(bytes)
}

fn challenge(verifier: &str) -> String {
    let mut sum = glib::Checksum::new(glib::ChecksumType::Sha256).expect("SHA-256 e mereu în GLib");
    sum.update(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(sum.digest())
}

fn form(fields: &[(&str, &str)]) -> String {
    let pairs = fields.iter().map(|(name, value)| format!("{name}={}", glib::Uri::escape_string(value, None, false)));
    pairs.collect::<Vec<_>>().join("&")
}

type Query = Vec<(String, String)>;

fn parse(query: &str) -> Query {
    let clear = |s: &str| glib::Uri::unescape_string(&s.replace('+', " "), None).map(String::from).unwrap_or_default();
    query.split('&').filter_map(|pair| pair.split_once('=')).map(|(name, value)| (clear(name), clear(value))).collect()
}

fn value<'a>(query: &'a Query, name: &str) -> Option<&'a str> {
    query.iter().find(|(n, v)| n == name && !v.is_empty()).map(|(_, v)| v.as_str())
}

// --- răspunsul din browser ---

/// Primul răspuns care poartă `state`. Browserele deschid și conexiuni pe care nu scriu nimic,
/// iar altă pagină de pe calculator nu are voie să încheie așteptarea.
async fn wait(listener: TcpListener, state: &str) -> Result<Query> {
    let mut visits = JoinSet::new();
    loop {
        tokio::select! {
            visit = listener.accept(), if visits.len() < VISITORS => {
                visits.spawn(timeout(VISIT, receive(visit?.0, state.to_owned())));
            }
            Some(visit) = visits.join_next(), if !visits.is_empty() => {
                if let Ok(Ok(Some(query))) = visit {
                    return Ok(query);
                }
            }
        }
    }
}

/// Citește o cerere, îi răspunde și o întoarce dacă e cea așteptată.
async fn receive<S: AsyncRead + AsyncWrite + Unpin>(stream: S, state: String) -> Option<Query> {
    let mut input = BufReader::new(stream).take(MAX_REQUEST);
    let mut first = Vec::new();
    input.read_until(b'\n', &mut first).await.ok()?;
    // Cu antetul necitit, sistemul ar rupe conexiunea înainte ca browserul să vadă răspunsul.
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line).await.ok()? > 2 {
        line.clear();
    }
    let first = String::from_utf8_lossy(&first);
    let query = first.strip_prefix("GET /?").and_then(|rest| rest.split(' ').next()).map(parse);
    let asked = query.is_some();
    let ours = |q: &Query| value(q, "state") == Some(&state) && (value(q, "code").is_some() || value(q, "error").is_some());
    let query = query.filter(ours);
    let (status, page) = match (&query, asked) {
        (Some(_), _) => {
            // Nu spune că a reușit: jetoanele abia se cer.
            let words = tr!("Te poți întoarce la RimiMail.");
            let head = r#"<meta charset="utf-8"><meta name="color-scheme" content="light dark"><title>RimiMail</title>"#;
            ("200 OK", format!(r#"<!doctype html><html lang="{}">{head}<p>{words}</p></html>"#, i18n::language().code.replace('_', "-")))
        }
        (None, true) => ("400 Bad Request", String::new()),
        (None, false) => ("404 Not Found", String::new()),
    };
    let answer = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    let mut stream = input.into_inner();
    // Răspunsul e doar politețe: codul a sosit deja.
    let _ = stream.write_all(answer.as_bytes()).await;
    let _ = stream.shutdown().await;
    query
}

// --- HTTP, cât trebuie pentru o cerere ---

async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(stream: S, host: &str, path: &str, form: &str) -> Result<(u16, Vec<u8>)> {
    let mut stream = BufReader::new(stream);
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/x-www-form-urlencoded\r\nAccept: application/json\r\n\
         Connection: close\r\nContent-Length: {}\r\n\r\n{form}",
        form.len()
    );
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;

    // Peste limită, citirea se termină ca la o conexiune căzută.
    let mut input = stream.take(MAX_ANSWER);
    let unclear = || MailError::Server(tr!("Răspuns de neînțeles.").to_owned());
    let first = line(&mut input).await?;
    let status = first.strip_prefix("HTTP/1.").and_then(|s| s.split(' ').nth(1)?.parse().ok()).ok_or_else(unclear)?;
    let (mut length, mut chunked) = (None, false);
    loop {
        let header = line(&mut input).await?;
        if header.is_empty() {
            break;
        }
        let Some((name, value)) = header.split_once(':') else { continue };
        if name.eq_ignore_ascii_case("content-length") {
            length = Some(value.trim().parse::<u64>().map_err(|_| unclear())?);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.trim().eq_ignore_ascii_case("chunked");
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            let size = line(&mut input).await?;
            let size = size.split(';').next().unwrap_or_default().trim();
            let size = u64::from_str_radix(size, 16).map_err(|_| unclear())?;
            if size == 0 {
                break;
            }
            read_exactly(&mut input, size, &mut body).await?;
            line(&mut input).await?;
        }
    } else if let Some(length) = length {
        read_exactly(&mut input, length, &mut body).await?;
    } else {
        input.read_to_end(&mut body).await?;
    }
    Ok((status, body))
}

/// Un rând întreg, fără sfârșitul lui.
async fn line(input: &mut (impl AsyncBufReadExt + Unpin)) -> Result<String> {
    let mut line = Vec::new();
    input.read_until(b'\n', &mut line).await?;
    let line = line.strip_suffix(b"\n").ok_or(MailError::Network)?;
    Ok(String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line)).into_owned())
}

async fn read_exactly(input: &mut (impl AsyncRead + Unpin), size: u64, body: &mut Vec<u8>) -> Result<()> {
    let read = input.take(size).read_to_end(body).await?;
    if read as u64 == size { Ok(()) } else { Err(MailError::Network) }
}

#[cfg(test)]
pub mod testing {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use super::*;

    /// Un server de jetoane fals: răspunsurile lui, pe rând, și cererile primite.
    #[derive(Default)]
    pub struct Script {
        pub answers: VecDeque<Result<(u16, String)>>,
        pub asked: Vec<Query>,
    }

    impl Script {
        /// Un răspuns bun; `refresh` gol: fără alt jeton de reînnoire.
        pub fn give(&mut self, access: &str, refresh: &str) {
            let refresh = if refresh.is_empty() { String::new() } else { format!(r#","refresh_token":"{refresh}""#) };
            self.answers.push_back(Ok((200, format!(r#"{{"access_token":"{access}","expires_in":3600{refresh}}}"#))));
        }

        pub fn refuse(&mut self, status: u16, error: &str) {
            self.answers.push_back(Ok((status, format!(r#"{{"error":"{error}","error_description":"AADSTS1: x\r\nTrace"}}"#))));
        }

        pub fn sent(&self, at: usize, name: &str) -> &str {
            value(&self.asked[at], name).unwrap_or_default()
        }
    }

    pub async fn answer(script: &Rc<RefCell<Script>>, form: &str) -> Result<(u16, Vec<u8>)> {
        // Un drum adevărat îi lasă și pe ceilalți să lucreze.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let mut script = script.borrow_mut();
        script.asked.push(parse(form));
        let answer = script.answers.pop_front().expect("o cerere de jetoane neașteptată");
        answer.map(|(status, body)| (status, body.into_bytes()))
    }

    /// Ce face browserul: cere pagina de întoarcere cu acest răspuns.
    pub async fn browse(address: &str, answer: &str) -> String {
        let query = parse(address.split_once('?').unwrap().1);
        let back = value(&query, "redirect_uri").unwrap().rsplit(':').next().unwrap().parse().unwrap();
        visit(back, &format!("/?state={}&{answer}", value(&query, "state").unwrap())).await
    }

    pub async fn visit(port: u16, path: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.unwrap();
        stream.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\nCookie: a=b\r\n\r\n").as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        answer
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::testing::{Script, browse, visit};
    use super::*;

    #[test]
    fn pkce_follows_the_standard() {
        // RFC 7636, anexa B.
        assert_eq!(challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        let (a, b) = (random::<32>(), random::<32>());
        assert!(a.len() == 43 && a != b);
    }

    #[test]
    fn without_an_id_there_is_no_browser() {
        assert!(App::with(Provider::Outlook, "", "").is_none());
        assert!(App::with(Provider::Gmail, "", "x").is_none());
        assert!(App::with(Provider::Yahoo, "x", "").is_none());
        for provider in Provider::ALL {
            assert_eq!(App::of(provider).is_some(), matches!(provider, Provider::Outlook | Provider::Gmail));
        }
    }

    #[test]
    fn the_address_says_everything() {
        let app = App::of(Provider::Outlook).unwrap();
        let address = app.address("ana+x@outlook.com", "http://localhost:81", "s", "v");
        let (page, query) = address.split_once('?').unwrap();
        assert_eq!(page, "https://login.microsoftonline.com/common/oauth2/v2.0/authorize");
        assert!(query.is_ascii() && !query.contains(' '));
        let query = parse(query);
        for (name, wanted) in [
            ("client_id", "test-microsoft"),
            ("login_hint", "ana+x@outlook.com"),
            ("redirect_uri", "http://localhost:81"),
            ("scope", app.scope),
            ("code_challenge", challenge("v").as_str()),
        ] {
            assert_eq!(value(&query, name), Some(wanted));
        }
        assert!(!address.contains("secret") && value(&query, "code_verifier").is_none());
    }

    /// Răspunsul dat în bucăți de câte `step` octeți; `close`: apoi conexiunea se închide.
    async fn posted(answer: &str, step: usize, close: bool) -> Result<(u16, Vec<u8>)> {
        let (client, mut server) = tokio::io::duplex(256);
        let serve = async {
            let mut raw = Vec::new();
            while !raw.ends_with(b"a=b") {
                assert!(server.read_buf(&mut raw).await.unwrap() > 0);
            }
            let raw = String::from_utf8(raw).unwrap();
            assert!(raw.starts_with("POST /token HTTP/1.1\r\nHost: x.test\r\n") && raw.contains("\r\nContent-Length: 3\r\n\r\na=b"));
            for part in answer.as_bytes().chunks(step) {
                if server.write_all(part).await.is_err() {
                    return;
                }
                tokio::task::yield_now().await;
            }
            if !close {
                std::future::pending::<()>().await;
            }
            drop(server);
        };
        let post = timeout(Duration::from_secs(5), exchange(client, "x.test", "/token", "a=b"));
        tokio::select! {
            biased;
            answer = post => answer.expect("așteaptă după sfârșitul răspunsului"),
            () = async { serve.await; std::future::pending().await } => unreachable!(),
        }
    }

    #[tokio::test]
    async fn answers_come_whole_or_not_at_all() {
        let plain = "HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nsalut";
        let chunks = "HTTP/1.1 400 Bad\r\nTransfer-Encoding: chunked\r\n\r\n3;x=y\r\nsal\r\n2\r\nut\r\n0\r\n\r\n";
        for step in [1, 7, 1000] {
            // Conexiunea rămasă deschisă nu ține răspunsul pe loc.
            for close in [false, true] {
                assert_eq!(posted(plain, step, close).await, Ok((200, b"salut".to_vec())));
                assert_eq!(posted(chunks, step, close).await, Ok((400, b"salut".to_vec())));
            }
        }
        assert_eq!(posted("HTTP/1.0 200 OK\r\n\r\nsalut", 3, true).await, Ok((200, b"salut".to_vec())));
        assert_eq!(posted("HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nsalut", 9, true).await, Err(MailError::Network));
        assert_eq!(posted(&chunks[..chunks.len() - 9], 9, true).await, Err(MailError::Network));
        assert_eq!(posted("HTTP/1.1 200 OK\r\nX: ", 9, true).await, Err(MailError::Network));
        let long = format!("HTTP/1.1 200 OK\r\nContent-Length: 70000\r\n\r\n{}", "x".repeat(70_000));
        assert_eq!(posted(&long, 1000, true).await, Err(MailError::Network));
        let endless = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n{}", "x".repeat(70_000));
        assert_eq!(posted(&endless, 1000, false).await, Err(MailError::Network));
        assert!(matches!(posted("SSH-2.0\r\n", 9, true).await, Err(MailError::Server(_))));
    }

    #[test]
    fn failures_are_told_apart() {
        for name in ["invalid_grant", "interaction_required", "consent_required", "admin_policy_enforced"] {
            assert_eq!(failure(400, name, "x"), MailError::SignIn);
        }
        for (status, name) in [(429, ""), (503, ""), (500, "invalid_request"), (400, "temporarily_unavailable")] {
            assert!(failure(status, name, "").is_temporary(), "{status} {name}");
        }
        let wrong = failure(401, "invalid_client", "AADSTS7000218: nu\r\nTrace ID: 1");
        assert_eq!(wrong, MailError::Server("invalid_client: AADSTS7000218: nu".into()));
        assert!(!wrong.is_temporary() && !failure(200, "", "").is_temporary());
        assert!(failure(400, "x", &"y".repeat(900)).to_string().chars().count() < 260);
    }

    struct Signed {
        result: Result<(Token, String)>,
        address: String,
        script: Rc<RefCell<Script>>,
    }

    /// O conectare întreagă, cu testul în locul browserului.
    async fn signed(email: &str, script: Script, browser: impl AsyncFn(&str)) -> Signed {
        let script = Rc::new(RefCell::new(script));
        let web = Web::Fake(script.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        let app = App::of(Provider::Outlook).unwrap();
        let show = |address: String| tx.send(address).unwrap();
        let (result, address) = tokio::join!(sign_in(&web, &app, email, show), async {
            let address = rx.await.unwrap();
            browser(&address).await;
            address
        });
        Signed { result, address, script }
    }

    #[tokio::test]
    async fn the_browser_brings_the_code() {
        let mut script = Script::default();
        script.give("acces", "reînnoire");
        let s = signed("ana@outlook.com", script, async |address| {
            let query = parse(address.split_once('?').unwrap().1);
            let port = value(&query, "redirect_uri").unwrap().strip_prefix("http://localhost:").unwrap().parse().unwrap();
            // Întâi o conexiune goală, iconița paginii și încercări ale altcuiva.
            let _idle = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.unwrap();
            assert!(visit(port, "/favicon.ico").await.starts_with("HTTP/1.1 404"));
            assert!(visit(port, "/?code=rau&state=altul").await.starts_with("HTTP/1.1 400"));
            assert!(visit(port, "/?error=access_denied").await.starts_with("HTTP/1.1 400"));
            let page = browse(address, "code=a%2Fb%2Bc").await;
            assert!(page.starts_with("HTTP/1.1 200") && page.contains("Te poți întoarce la RimiMail."));
            assert!(page.contains("no-store") && !page.contains("a/b"));
        })
        .await;
        let (token, refresh) = s.result.ok().unwrap();
        assert_eq!((token.access.as_str(), refresh.as_str()), ("acces", "reînnoire"));
        assert!((now() + 3290..=now() + 3300).contains(&token.until));
        let address = parse(s.address.split_once('?').unwrap().1);
        let script = s.script.borrow();
        assert_eq!(script.asked.len(), 1);
        assert_eq!((script.sent(0, "code"), script.sent(0, "client_id")), ("a/b+c", "test-microsoft"));
        assert_eq!(Some(script.sent(0, "redirect_uri")), value(&address, "redirect_uri"));
        assert_eq!(Some(challenge(script.sent(0, "code_verifier")).as_str()), value(&address, "code_challenge"));
        assert_eq!(script.sent(0, "client_secret"), "");
    }

    #[tokio::test]
    async fn a_refusal_names_the_administrator_only_at_work() {
        for (email, managed) in [("ana@hotmail.com", false), ("ana@firma.ro", true)] {
            let s = signed(email, Script::default(), async |address| {
                browse(address, "error=access_denied&error_description=AADSTS65004").await;
            })
            .await;
            let Err(MailError::Refused(text)) = s.result else { panic!("{email}") };
            assert_eq!(text.contains("administratorul"), managed, "{text}");
            assert!(s.script.borrow().asked.is_empty());
            // Refuzul poate veni și abia la cererea jetoanelor.
            let mut script = Script::default();
            script.refuse(400, "consent_required");
            let s = signed(email, script, async |address| drop(browse(address, "code=x").await)).await;
            assert_eq!(matches!(s.result, Err(MailError::Refused(_))), managed);
        }
    }

    #[tokio::test]
    async fn an_answer_without_renewal_is_not_enough() {
        let mut script = Script::default();
        script.give("acces", "");
        let s = signed("ana@outlook.com", script, async |address| drop(browse(address, "code=x").await)).await;
        assert!(matches!(s.result, Err(MailError::Server(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn the_browser_is_not_awaited_forever() {
        let start = tokio::time::Instant::now();
        let s = signed("ana@outlook.com", Script::default(), async |_| ()).await;
        assert!(matches!(s.result, Err(MailError::Refused(_))));
        assert_eq!(start.elapsed().as_secs(), PATIENCE.as_secs());
    }
}

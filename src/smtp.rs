//! Trimiterea prin SMTP. Tot ce iese din modul trece printr-o conexiune TLS.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use encodify::base64;
use rustls_platform_verifier::BuilderVerifierExt;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::{ClientConfig, crypto::aws_lc_rs, pki_types::ServerName};

use crate::compose::Outgoing;
use crate::imap;
use crate::login::{self, Proof};

const CONNECT: Duration = Duration::from_secs(30);
const COMMAND: Duration = Duration::from_secs(60);
/// Limită pentru fiecare bucată trimisă, nu pentru tot mesajul: un atașament
/// mare pe o legătură lentă nu trebuie întrerupt.
const CHUNK: Duration = Duration::from_secs(180);
/// După ultimul punct serverul poate verifica mesajul minute întregi.
const FINAL_REPLY: Duration = Duration::from_secs(600);
const QUIT: Duration = Duration::from_secs(3);
const CHUNK_SIZE: usize = 16 * 1024;
const MAX_REPLY: u64 = 64 * 1024;

/// Numele spus serverului. RFC 5321 permite o adresă în locul numelui, iar
/// aceasta nu dezvăluie nici calculatorul, nici rețeaua. Apare în `Received`.
const EHLO: &str = "[127.0.0.1]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    /// TLS de la primul octet, de obicei pe 465.
    Tls,
    /// STARTTLS obligatoriu, de obicei pe 587.
    StartTls,
}

impl Security {
    pub fn for_port(port: u16) -> Self {
        if port == 465 {
            Self::Tls
        } else {
            Self::StartTls
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// Utilizatorul, parola sau jetonul nu sunt acceptate.
    Auth(String),
    /// Mesajul sigur nu a plecat.
    Network,
    Certificate,
    /// Serverul nu oferă STARTTLS. Nu s-a trimis nimic în clar.
    NoTls,
    /// Adrese refuzate definitiv, cu răspunsul serverului. Nu a primit nimeni
    /// mesajul.
    Recipients(Vec<(String, String)>),
    TooLarge {
        limit: Option<u64>,
    },
    /// Orice alt răspuns. `temporary` înseamnă că merită reîncercat mai târziu.
    Server {
        text: String,
        temporary: bool,
    },
    /// Legătura a căzut după ce mesajul a fost predat, înainte de confirmare.
    /// Poate a plecat, deci nu se retrimite automat.
    Unconfirmed,
}

type Result<T> = std::result::Result<T, SendError>;

/// Un `TlsConnector` care verifică certificatele cu cele ale sistemului.
pub fn connector() -> Result<TlsConnector> {
    let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .and_then(|b| b.with_platform_verifier())
        .map_err(|_| SendError::Certificate)?
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

/// Trimite mesajul. `usernames` se încearcă pe rând, pe aceeași conexiune.
pub async fn send(
    tls: &TlsConnector,
    host: &str,
    port: u16,
    security: Security,
    usernames: &[String],
    proof: &Proof,
    mail: &Outgoing,
) -> Result<()> {
    let tcp = timeout(CONNECT, imap::open_tcp(host, port))
        .await
        .map_err(|_| SendError::Network)?
        .map_err(|_| SendError::Network)?;
    let tcp = match security {
        Security::Tls => tcp,
        Security::StartTls => start_tls(tcp).await?,
    };
    let stream = handshake(tls, host, tcp).await?;
    deliver(stream, security == Security::Tls, usernames, proof, mail).await
}

async fn handshake(tls: &TlsConnector, host: &str, tcp: TcpStream) -> Result<TlsStream<TcpStream>> {
    let name = ServerName::try_from(host.to_owned()).map_err(|_| SendError::Network)?;
    match timeout(CONNECT, tls.connect(name, tcp)).await {
        Ok(Ok(stream)) => Ok(stream),
        // rustls își împachetează erorile într-un io::Error de tip InvalidData.
        Ok(Err(e)) if e.kind() == io::ErrorKind::InvalidData => Err(SendError::Certificate),
        _ => Err(SendError::Network),
    }
}

/// Partea necriptată de pe 587: salut, EHLO, STARTTLS. Atât.
async fn start_tls<S: AsyncRead + AsyncWrite + Unpin>(stream: S) -> Result<S> {
    let mut c = Client::new(stream);
    c.greeting().await?;
    if !c.ehlo().await?.starttls {
        return Err(SendError::NoTls);
    }
    c.command("STARTTLS").await?.ok()?;
    // Ce a sosit deja în clar ar fi citit apoi ca și cum ar fi venit criptat.
    if !c.stream.buffer().is_empty() {
        return Err(SendError::NoTls);
    }
    Ok(c.stream.into_inner())
}

/// Restul dialogului, peste o conexiune deja criptată.
async fn deliver<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    greeting: bool,
    usernames: &[String],
    proof: &Proof,
    mail: &Outgoing,
) -> Result<()> {
    let mut c = Client::new(stream);
    if greeting {
        c.greeting().await?;
    }
    let result = c.session(usernames, proof, mail).await;
    // La erori de rețea nu mai are cine răspunde.
    if !matches!(result, Err(SendError::Network | SendError::Unconfirmed)) {
        let _ = timeout(QUIT, async {
            let _ = c.command("QUIT").await;
            let _ = c.stream.shutdown().await;
        })
        .await;
    }
    result
}

#[derive(Default)]
struct Caps {
    starttls: bool,
    plain: bool,
    login: bool,
    xoauth2: bool,
    /// Zero înseamnă fără limită declarată.
    size: Option<u64>,
}

struct Reply {
    code: u16,
    lines: Vec<String>,
}

impl Reply {
    /// Codul de forma 5.7.8, dacă serverul îl dă.
    fn enhanced(&self) -> Option<&str> {
        let word = self.lines.first()?.split(' ').next()?;
        let mut parts = word.split('.');
        let number = |p: Option<&str>| {
            p.is_some_and(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
        };
        let valid = matches!(parts.next(), Some("2" | "4" | "5"))
            && number(parts.next())
            && number(parts.next())
            && parts.next().is_none();
        valid.then_some(word)
    }

    /// Textul pentru utilizator, cu codul în față, pe un singur rând.
    fn text(&self) -> String {
        let enhanced = self.enhanced();
        let mut out = self.code.to_string();
        if let Some(e) = enhanced {
            out.push(' ');
            out.push_str(e);
        }
        for line in &self.lines {
            // Multe servere repetă codul la începutul fiecărui rând.
            let line = enhanced
                .and_then(|e| line.strip_prefix(e))
                .unwrap_or(line)
                .trim();
            if !line.is_empty() {
                out.push(' ');
                out.extend(line.chars().filter(|c| !c.is_control()));
            }
        }
        if let Some((end, _)) = out.char_indices().nth(300) {
            out.truncate(end);
            out.push('…');
        }
        out
    }

    fn too_large(&self) -> bool {
        match self.enhanced() {
            Some(e) => matches!(e, "5.3.4" | "5.2.3"),
            // Gmail dă 552 5.7.0 pentru conținut blocat, care nu e o problemă de mărime.
            None => self.code == 552,
        }
    }

    fn error(&self) -> SendError {
        match self.code {
            530 | 534 | 535 | 538 => SendError::Auth(self.text()),
            500.. if self.too_large() => SendError::TooLarge { limit: None },
            code => SendError::Server {
                text: self.text(),
                temporary: (400..500).contains(&code),
            },
        }
    }

    fn ok(self) -> Result<Self> {
        if (200..300).contains(&self.code) {
            Ok(self)
        } else {
            Err(self.error())
        }
    }
}

struct Client<S> {
    stream: BufReader<S>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Client<S> {
    fn new(stream: S) -> Self {
        Self {
            stream: BufReader::with_capacity(4096, stream),
        }
    }

    async fn reply(&mut self, limit: Duration) -> Result<Reply> {
        timeout(limit, self.read_reply())
            .await
            .map_err(|_| SendError::Network)?
    }

    async fn read_reply(&mut self) -> Result<Reply> {
        let mut lines = Vec::new();
        let mut left = MAX_REPLY;
        loop {
            let mut line = Vec::new();
            let n = (&mut self.stream)
                .take(left)
                .read_until(b'\n', &mut line)
                .await
                .map_err(|_| SendError::Network)?;
            left -= n as u64;
            if !line.ends_with(b"\n") {
                return Err(SendError::Network);
            }
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            let malformed = || SendError::Server {
                text: tr!("RimiMail nu a înțeles răspunsul serverului. Încearcă din nou.").to_owned(),
                temporary: false,
            };
            let code: u16 = line
                .get(..3)
                .filter(|c| c.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|c| c.parse().ok())
                .filter(|c| (200..600).contains(c))
                .ok_or_else(malformed)?;
            lines.push(line.get(4..).unwrap_or_default().to_owned());
            match line.as_bytes().get(3) {
                Some(b'-') => {}
                None | Some(b' ') => return Ok(Reply { code, lines }),
                _ => return Err(malformed()),
            }
        }
    }

    async fn write(&mut self, bytes: &[u8], limit: Duration) -> Result<()> {
        match timeout(limit, self.stream.write_all(bytes)).await {
            Ok(Ok(())) => Ok(()),
            _ => Err(SendError::Network),
        }
    }

    async fn flush(&mut self) -> Result<()> {
        match timeout(CHUNK, self.stream.flush()).await {
            Ok(Ok(())) => Ok(()),
            _ => Err(SendError::Network),
        }
    }

    async fn command(&mut self, line: &str) -> Result<Reply> {
        // Ultima barieră împotriva comenzilor strecurate prin date.
        if line.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
            return Err(SendError::Server {
                text: tr!("Comandă nevalidă.").to_owned(),
                temporary: false,
            });
        }
        self.write(format!("{line}\r\n").as_bytes(), COMMAND)
            .await?;
        self.flush().await?;
        self.reply(COMMAND).await
    }

    async fn greeting(&mut self) -> Result<()> {
        self.reply(COMMAND).await?.ok().map(drop)
    }

    async fn ehlo(&mut self) -> Result<Caps> {
        let reply = self.command(&format!("EHLO {EHLO}")).await?.ok()?;
        let mut caps = Caps::default();
        for line in reply.lines.iter().skip(1) {
            let line = line.to_ascii_uppercase();
            // Unele servere vechi scriu „AUTH=PLAIN”.
            let mut words = line.split([' ', '=']);
            match words.next() {
                Some("STARTTLS") => caps.starttls = true,
                Some("SIZE") => {
                    caps.size = Some(words.next().and_then(|n| n.parse().ok()).unwrap_or(0));
                }
                Some("AUTH") => {
                    for w in words {
                        caps.plain |= w == "PLAIN";
                        caps.login |= w == "LOGIN";
                        caps.xoauth2 |= w == "XOAUTH2";
                    }
                }
                _ => {}
            }
        }
        Ok(caps)
    }

    async fn auth(&mut self, caps: &Caps, username: &str, proof: &Proof) -> Result<()> {
        let b64 = |s: &str| base64::STANDARD.encode(s);
        let reply = match proof {
            Proof::Password(password) => self.auth_password(caps, username, password).await?,
            Proof::Token(token) if caps.xoauth2 => {
                let mut reply = self.command(&format!("AUTH XOAUTH2 {}", b64(&login::xoauth2(username, token)))).await?;
                // Explicația refuzului; codul lui vine după un rând gol.
                if reply.code == 334 {
                    reply = self.command("").await?;
                }
                reply
            }
            // Niciodată altfel: jetonul nu e o parolă.
            Proof::Token(_) => {
                return Err(SendError::Server {
                    text: tr!("Serverul nu acceptă conectarea prin browser.").to_owned(),
                    temporary: false,
                });
            }
        };
        match reply.code {
            235 => Ok(()),
            // 4xx e un server ocupat, iar 500-504 o comandă pe care nu o știe.
            505.. => Err(SendError::Auth(reply.text())),
            _ => Err(reply.error()),
        }
    }

    async fn auth_password(&mut self, caps: &Caps, username: &str, password: &str) -> Result<Reply> {
        let b64 = |s: &str| base64::STANDARD.encode(s);
        if caps.plain {
            self.command(&format!(
                "AUTH PLAIN {}",
                b64(&format!("\0{username}\0{password}"))
            ))
            .await
        } else if caps.login {
            let mut reply = self.command("AUTH LOGIN").await?;
            for answer in [username, password] {
                if reply.code == 334 {
                    reply = self.command(&b64(answer)).await?;
                }
            }
            Ok(reply)
        } else {
            Err(SendError::Server {
                text: tr!("Serverul nu acceptă autentificarea cu parolă.").to_owned(),
                temporary: false,
            })
        }
    }

    async fn login(&mut self, caps: &Caps, usernames: &[String], proof: &Proof) -> Result<()> {
        let mut refused = None;
        for username in usernames {
            match (self.auth(caps, username, proof).await, refused.take()) {
                (Ok(()), _) => return Ok(()),
                (Err(SendError::Auth(text)), _) => refused = Some(SendError::Auth(text)),
                // Serverul a închis după primul refuz: motivul rămâne refuzul.
                (Err(SendError::Network), Some(earlier)) => return Err(earlier),
                (Err(e), _) => return Err(e),
            }
        }
        Err(refused.unwrap_or(SendError::Auth(String::new())))
    }

    async fn session(
        &mut self,
        usernames: &[String],
        proof: &Proof,
        mail: &Outgoing,
    ) -> Result<()> {
        let caps = self.ehlo().await?;
        self.login(&caps, usernames, proof).await?;

        let size = mail.raw.len() as u64;
        let limit = caps.size.filter(|&n| n > 0);
        if limit.is_some_and(|n| size > n) {
            return Err(SendError::TooLarge { limit });
        }
        let with_limit = |e| match e {
            SendError::TooLarge { .. } => SendError::TooLarge { limit },
            other => other,
        };

        let mut from = format!("MAIL FROM:<{}>", mail.from);
        if caps.size.is_some() {
            from.push_str(&format!(" SIZE={size}"));
        }
        self.command(&from).await?.ok().map_err(with_limit)?;

        let mut refused = Vec::new();
        for address in &mail.recipients {
            let reply = self.command(&format!("RCPT TO:<{address}>")).await?;
            match reply.code {
                200..300 => {}
                530 | 534 | 535 | 538 => return Err(reply.error()),
                500.. if !reply.too_large() => refused.push((address.clone(), reply.text())),
                _ => return Err(with_limit(reply.error())),
            }
        }
        // Mai bine nimeni decât doar o parte: utilizatorul corectează și retrimite.
        if !refused.is_empty() {
            return Err(SendError::Recipients(refused));
        }

        let reply = self.command("DATA").await?;
        if reply.code != 354 {
            return Err(with_limit(reply.error()));
        }
        if self.data(&mail.raw).await.is_err() {
            // Unele servere refuză un mesaj prea mare în mijlocul lui și închid.
            return Err(match self.reply(QUIT).await {
                Ok(reply) if reply.code >= 400 => with_limit(reply.error()),
                _ => SendError::Network,
            });
        }
        // De aici mesajul poate fi la server, chiar dacă răspunsul nu mai ajunge.
        let end = async {
            self.write(b".\r\n", CHUNK).await?;
            self.flush().await?;
            self.reply(FINAL_REPLY).await
        };
        match end.await {
            Ok(reply) => reply.ok().map(drop).map_err(with_limit),
            Err(_) => Err(SendError::Unconfirmed),
        }
    }

    /// Conținutul, cu punctele de la început de rând dublate. Fără punctul final.
    async fn data(&mut self, raw: &[u8]) -> Result<()> {
        let mut out = Vec::with_capacity(CHUNK_SIZE * 2);
        let mut line_start = true;
        for chunk in raw.chunks(CHUNK_SIZE) {
            out.clear();
            for &b in chunk {
                if line_start && b == b'.' {
                    out.push(b'.');
                }
                line_start = b == b'\n';
                out.push(b);
            }
            self.write(&out, CHUNK).await?;
        }
        if !raw.ends_with(b"\r\n") {
            self.write(b"\r\n", CHUNK).await?;
        }
        self.flush().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::DuplexStream;

    /// Un server SMTP minimal. `rules` sunt perechi (început de comandă, răspuns);
    /// prima potrivire câștigă, altfel răspunde el. Răspunsul gol închide legătura.
    #[derive(Default)]
    struct Fake {
        caps: &'static str,
        rules: Vec<(&'static str, &'static str)>,
        seen: Arc<Mutex<Vec<String>>>,
        data: Arc<Mutex<Vec<u8>>>,
    }

    impl Fake {
        async fn run(self, stream: DuplexStream, greet: bool) {
            let mut s = BufReader::new(stream);
            if greet {
                s.write_all(b"220-salut\r\n220 fals ESMTP\r\n")
                    .await
                    .unwrap();
            }
            loop {
                let mut line = String::new();
                if s.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let line = line.trim_end().to_owned();
                self.seen.lock().unwrap().push(line.clone());
                let rule = self
                    .rules
                    .iter()
                    .find(|r| line.starts_with(r.0))
                    .map(|r| r.1.to_owned());
                let reply = rule.unwrap_or_else(|| match line.split([' ', ':']).next().unwrap() {
                    "EHLO" => format!("250-fals\r\n{}250 HELP", self.caps),
                    "AUTH" => "235 2.7.0 ok".into(),
                    "DATA" => "354 go".into(),
                    "QUIT" => "221 pa".into(),
                    "STARTTLS" => "220 go".into(),
                    _ => "250 ok".into(),
                });
                if reply.is_empty() {
                    return;
                }
                s.write_all(format!("{reply}\r\n").as_bytes())
                    .await
                    .unwrap();
                if line == "DATA" && reply.starts_with("354") {
                    let mut raw = Vec::new();
                    while !raw.ends_with(b"\r\n.\r\n") {
                        if s.read_until(b'\n', &mut raw).await.unwrap_or(0) == 0 {
                            return;
                        }
                    }
                    let mut out = Vec::new();
                    for l in raw[..raw.len() - 3].split_inclusive(|&b| b == b'\n') {
                        out.extend_from_slice(l.strip_prefix(b".").unwrap_or(l));
                    }
                    *self.data.lock().unwrap() = out;
                    let end = self
                        .rules
                        .iter()
                        .find(|r| r.0 == "<end>")
                        .map_or("250 2.0.0 queued", |r| r.1);
                    if end.is_empty() {
                        return;
                    }
                    s.write_all(format!("{end}\r\n").as_bytes()).await.unwrap();
                }
            }
        }
    }

    const CAPS: &str = "250-SIZE 100000\r\n250-AUTH LOGIN PLAIN XOAUTH2\r\n";

    fn mail(raw: &[u8]) -> Outgoing {
        Outgoing {
            from: "eu@example.org".into(),
            recipients: vec!["a@example.com".into(), "b@example.com".into()],
            message_id: "x@example.org".into(),
            raw: raw.to_vec(),
        }
    }

    async fn talk(
        caps: &'static str,
        rules: Vec<(&'static str, &'static str)>,
        mail: &Outgoing,
    ) -> (Result<()>, Vec<String>, Vec<u8>) {
        talk_as(&Proof::Password("parolă".into()), caps, rules, mail).await
    }

    async fn talk_as(
        proof: &Proof,
        caps: &'static str,
        rules: Vec<(&'static str, &'static str)>,
        mail: &Outgoing,
    ) -> (Result<()>, Vec<String>, Vec<u8>) {
        let fake = Fake {
            caps,
            rules,
            ..Fake::default()
        };
        let (seen, data) = (fake.seen.clone(), fake.data.clone());
        let (client, server) = tokio::io::duplex(1024);
        let users = ["eu".to_owned(), "eu@example.org".to_owned()];
        let (result, ()) = tokio::join!(
            deliver(client, true, &users, proof, mail),
            fake.run(server, true)
        );
        let seen = seen.lock().unwrap().clone();
        let data = data.lock().unwrap().clone();
        (result, seen, data)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn delivers_exact_bytes() {
        let mut raw = b".start\r\n..\r\n.\r\nmijloc\r\n".to_vec();
        raw.extend(b".x\r\n".repeat(15_000));
        let m = mail(&raw);
        let (r, seen, data) = talk(CAPS, vec![], &m).await;
        assert_eq!(r, Ok(()));
        assert_eq!(data, raw);
        assert_eq!(
            seen,
            [
                "EHLO [127.0.0.1]",
                &format!("AUTH PLAIN {}", base64::STANDARD.encode("\0eu\0parolă")),
                &format!("MAIL FROM:<eu@example.org> SIZE={}", raw.len()),
                "RCPT TO:<a@example.com>",
                "RCPT TO:<b@example.com>",
                "DATA",
                "QUIT"
            ]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn auth() {
        let m = mail(b"x\r\n");
        // LOGIN, cu primul nume refuzat.
        let (r, seen, _) = talk(
            "250-AUTH=LOGIN\r\n",
            vec![
                ("AUTH LOGIN", "334 VXNlcm5hbWU6"),
                ("ZXU=", "535 5.7.8 nu"),
                ("ZXVA", "334 UGFzc3dvcmQ6"),
                ("cGFy", "235 ok"),
            ],
            &m,
        )
        .await;
        assert_eq!(r, Ok(()), "{seen:?}");
        let (r, seen, _) = talk(
            CAPS,
            vec![(
                "AUTH",
                "534-5.7.9 Application-specific password required.\r\n534 5.7.9  more",
            )],
            &m,
        )
        .await;
        assert_eq!(
            r,
            Err(SendError::Auth(
                "534 5.7.9 Application-specific password required. more".into()
            ))
        );
        assert!(!seen.iter().any(|l| l.starts_with("MAIL")));
        let (r, ..) = talk(
            CAPS,
            vec![("AUTH", "454 4.7.0 Too many login attempts")],
            &m,
        )
        .await;
        assert!(matches!(
            r,
            Err(SendError::Server {
                temporary: true,
                ..
            })
        ));
        let (r, ..) = talk("", vec![], &m).await;
        assert!(matches!(
            r,
            Err(SendError::Server {
                temporary: false,
                ..
            })
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_token_never_passes_for_a_password() {
        let (m, token) = (mail(b"x\r\n"), Proof::Token("jeton".into()));
        let line = format!("AUTH XOAUTH2 {}", base64::STANDARD.encode("user=eu\x01auth=Bearer jeton\x01\x01"));
        let (r, seen, _) = talk_as(&token, CAPS, vec![], &m).await;
        assert_eq!((r, &seen[1]), (Ok(()), &line));
        // Refuzul vine după explicația lui și un rând gol, pentru fiecare nume.
        let rules = vec![("AUTH", "334 eyJzdGF0dXMiOiI0MDEifQ=="), ("", "535 5.7.8 nu")];
        let rules = [vec![("EHLO", "250-fals\r\n250 AUTH XOAUTH2"), ("QUIT", "221 pa")], rules].concat();
        let (r, seen, _) = talk_as(&token, "", rules, &m).await;
        assert_eq!(r, Err(SendError::Auth("535 5.7.8 nu".into())));
        assert_eq!((&seen[1], seen[2].as_str(), seen.last().unwrap().as_str()), (&line, "", "QUIT"));
        let (r, seen, _) = talk_as(&token, "250-AUTH LOGIN PLAIN\r\n", vec![], &m).await;
        assert!(matches!(r, Err(SendError::Server { temporary: false, .. })));
        assert_eq!(seen, ["EHLO [127.0.0.1]", "QUIT"]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn refused_recipients() {
        let m = mail(b"x\r\n");
        let (r, seen, _) = talk(CAPS, vec![("RCPT TO:<b@", "550 5.1.1 No such user")], &m).await;
        assert_eq!(
            r,
            Err(SendError::Recipients(vec![(
                "b@example.com".into(),
                "550 5.1.1 No such user".into()
            )]))
        );
        assert!(!seen.contains(&"DATA".to_owned()));
        let (r, ..) = talk(CAPS, vec![("RCPT TO:<b@", "552 5.2.2 Mailbox full")], &m).await;
        assert!(matches!(r, Err(SendError::Recipients(_))));
        let (r, ..) = talk(CAPS, vec![("RCPT TO:<b@", "450 4.2.1 later")], &m).await;
        assert!(matches!(
            r,
            Err(SendError::Server {
                temporary: true,
                ..
            })
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn too_large_and_other() {
        let (r, seen, _) = talk(CAPS, vec![], &mail(&b"x\r\n".repeat(50_000))).await;
        assert_eq!(
            r,
            Err(SendError::TooLarge {
                limit: Some(100_000)
            })
        );
        assert!(!seen.iter().any(|l| l.starts_with("MAIL")));
        let m = mail(b"x\r\n");
        for rule in [
            ("MAIL", "552 too big"),
            ("<end>", "552 5.3.4 too big"),
            ("DATA", "554 5.3.4 big"),
        ] {
            let (r, ..) = talk("250-AUTH PLAIN\r\n", vec![rule], &m).await;
            assert_eq!(r, Err(SendError::TooLarge { limit: None }), "{rule:?}");
        }
        let (r, ..) = talk(
            CAPS,
            vec![("<end>", "552-5.7.0 blocked:\r\n552 5.7.0 content")],
            &m,
        )
        .await;
        assert_eq!(
            r,
            Err(SendError::Server {
                text: "552 5.7.0 blocked: content".into(),
                temporary: false
            })
        );
        let (r, ..) = talk(CAPS, vec![("MAIL", "")], &m).await;
        assert_eq!(r, Err(SendError::Network));
        let (r, ..) = talk(CAPS, vec![("<end>", "")], &m).await;
        assert_eq!(r, Err(SendError::Unconfirmed));
        let (r, ..) = talk(CAPS, vec![("MAIL", "zzz")], &m).await;
        assert!(matches!(r, Err(SendError::Server { .. })));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn starttls_is_required() {
        for (caps, rules, want) in [
            ("250-STARTTLS\r\n", vec![], None),
            (CAPS, vec![], Some(SendError::NoTls)),
            // Răspuns strecurat în clar după STARTTLS.
            (
                "250-STARTTLS\r\n",
                vec![("STARTTLS", "220 go\r\n250-AUTH PLAIN")],
                Some(SendError::NoTls),
            ),
        ] {
            let fake = Fake {
                caps,
                rules,
                ..Fake::default()
            };
            let seen = fake.seen.clone();
            let (client, server) = tokio::io::duplex(1024);
            let ((), got) = tokio::join!(fake.run(server, true), async {
                start_tls(client).await.map(drop).err()
            });
            assert_eq!(got, want);
            assert!(
                seen.lock()
                    .unwrap()
                    .iter()
                    .all(|l| l.starts_with("EHLO") || l == "STARTTLS")
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn no_command_injection() {
        let mut m = mail(b"x\r\n");
        m.recipients[0] = "a@b>\r\nRCPT TO:<rau@evil.test".into();
        let (r, seen, _) = talk(CAPS, vec![], &m).await;
        assert!(matches!(r, Err(SendError::Server { .. })));
        assert!(!seen.iter().any(|l| l.contains("evil")));
    }
}

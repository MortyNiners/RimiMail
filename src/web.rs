//! Un client HTTPS cât ne trebuie: o cerere, un răspuns mic, apoi conexiunea se închide.
//! Nu urmează redirecționări, nu ține cookie-uri și nu spune cine întreabă.

use std::io;
use std::time::Duration;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::imap::{self, MailError};

/// Pentru tot schimbul, de la conectare.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Rândurile din jurul conținutului, cu tot cu mărimile bucăților.
const MAX_HEAD: usize = 32 * 1024;
const MAX_BODY: usize = 64 * 1024;

pub struct Request<'a> {
    pub method: &'a str,
    pub host: &'a str,
    /// Cu tot cu parametri, deja codificați.
    pub path: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub body: &'a [u8],
}

#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(own, _)| own.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

/// Cere prin TLS, cu certificatul verificat.
pub async fn fetch(request: &Request<'_>) -> imap::Result<Answer> {
    let work = async { Ok(exchange(imap::open_tls(request.host, 443).await?, request).await?) };
    tokio::time::timeout(TIMEOUT, work).await.map_err(|_| MailError::Network)?
}

/// Pe orice conexiune deja deschisă.
pub async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(stream: S, request: &Request<'_>) -> io::Result<Answer> {
    let Request { method, host, path, headers, body } = request;
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    for (name, value) in *headers {
        head += &format!("{name}: {value}\r\n");
    }
    if !body.is_empty() {
        head += &format!("Content-Length: {}\r\n", body.len());
    }
    head += "\r\n";
    let mut stream = BufReader::new(stream);
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;

    let mut left = MAX_HEAD;
    let (status, headers) = loop {
        let (status, headers) = read_head(&mut stream, &mut left).await?;
        // Cele cu 1xx doar anunță răspunsul adevărat.
        if status >= 200 {
            break (status, headers);
        }
    };
    let mut answer = Answer { status, headers, body: Vec::new() };
    if *method != "HEAD" && !matches!(status, 204 | 304) {
        answer.body = read_body(&mut stream, &answer, &mut left).await?;
    }
    Ok(answer)
}

fn wrong() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

/// Un rând întreg, fără sfârșitul lui. `left`: cât mai are voie să trimită serverul.
async fn read_line(stream: &mut (impl AsyncBufRead + Unpin), left: &mut usize) -> io::Result<String> {
    let mut line = Vec::new();
    *left -= stream.take(*left as u64).read_until(b'\n', &mut line).await?;
    let line = line.strip_suffix(b"\n").ok_or_else(wrong)?;
    Ok(String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line)).into_owned())
}

async fn read_head(stream: &mut (impl AsyncBufRead + Unpin), left: &mut usize) -> io::Result<(u16, Vec<(String, String)>)> {
    let first = read_line(stream, left).await?;
    let status = first.strip_prefix("HTTP/1.").and_then(|rest| rest.split(' ').nth(1)?.parse().ok()).ok_or_else(wrong)?;
    let mut headers = Vec::new();
    loop {
        let line = read_line(stream, left).await?;
        if line.is_empty() {
            return Ok((status, headers));
        }
        let (name, value) = line.split_once(':').ok_or_else(wrong)?;
        headers.push((name.to_owned(), value.trim().to_owned()));
    }
}

/// Un conținut tăiat e o eroare. După el nu se mai așteaptă nimic: unele servere închid fără să anunțe.
async fn read_body(stream: &mut (impl AsyncBufRead + Unpin), answer: &Answer, left: &mut usize) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    if let Some(coding) = answer.header("Transfer-Encoding") {
        if !coding.eq_ignore_ascii_case("chunked") {
            return Err(wrong());
        }
        loop {
            let line = read_line(stream, left).await?;
            let size = line.split(';').next().unwrap_or_default().trim();
            let size = usize::from_str_radix(size, 16).map_err(|_| wrong())?;
            if size == 0 {
                return Ok(body);
            }
            read_more(stream, &mut body, size).await?;
            if !read_line(stream, left).await?.is_empty() {
                return Err(wrong());
            }
        }
    }
    match answer.header("Content-Length") {
        Some(size) => read_more(stream, &mut body, size.parse().map_err(|_| wrong())?).await?,
        None => {
            stream.take(MAX_BODY as u64 + 1).read_to_end(&mut body).await?;
            if body.len() > MAX_BODY {
                return Err(wrong());
            }
        }
    }
    Ok(body)
}

async fn read_more(stream: &mut (impl AsyncRead + Unpin), body: &mut Vec<u8>, size: usize) -> io::Result<()> {
    let from = body.len();
    if size > MAX_BODY - from {
        return Err(wrong());
    }
    body.resize(from + size, 0);
    stream.read_exact(&mut body[from..]).await?;
    Ok(())
}

#[cfg(test)]
pub mod testing {
    use super::*;

    /// Trimite cererea unui server care răspunde cu bucățile date, una câte una, apoi închide.
    /// Întoarce și ce a primit serverul.
    pub async fn answered(request: &Request<'_>, pieces: &[&[u8]]) -> (io::Result<Answer>, String) {
        let (ours, mut theirs) = tokio::io::duplex(1024);
        let server = async move {
            let mut seen = Vec::new();
            while !seen.windows(4).any(|end| end == b"\r\n\r\n") || !seen.ends_with(request.body) {
                assert!(theirs.read_buf(&mut seen).await.unwrap() > 0);
            }
            for piece in pieces {
                // Clientul poate renunța înainte de sfârșit.
                if theirs.write_all(piece).await.is_err() {
                    break;
                }
                tokio::task::yield_now().await;
            }
            String::from_utf8(seen).unwrap()
        };
        tokio::join!(exchange(ours, request), server)
    }
}

#[cfg(test)]
mod tests {
    use super::testing::answered;
    use super::*;

    const GET: Request = Request { method: "GET", host: "example.org", path: "/a?b=c", headers: &[], body: b"" };

    async fn body(pieces: &[&[u8]]) -> io::Result<String> {
        answered(&GET, pieces).await.0.map(|answer| String::from_utf8(answer.body).unwrap())
    }

    #[tokio::test]
    async fn requests_say_only_what_is_needed() {
        let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        assert_eq!(answered(&GET, &[answer]).await.1, "GET /a?b=c HTTP/1.1\r\nHost: example.org\r\nConnection: close\r\n\r\n");
        let post = Request { method: "POST", headers: &[("Accept", "application/json")], body: b"x=1", ..GET };
        assert_eq!(
            answered(&post, &[answer]).await.1,
            "POST /a?b=c HTTP/1.1\r\nHost: example.org\r\nConnection: close\r\nAccept: application/json\r\nContent-Length: 3\r\n\r\nx=1"
        );
    }

    #[tokio::test]
    async fn every_kind_of_body_is_read() {
        // Ce vine după mărimea anunțată nu ne privește.
        assert_eq!(body(&[b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nsal", b"utXX"]).await.unwrap(), "salut");
        let chunked: &[&[u8]] = &[b"HTTP/1.1 200 OK\r\nTransfer-Encoding: Chunked\r\n\r\n4\r", b"\nsalu\r\nA;x=y\r\nt, ce ", b"faci\r\n0\r\n\r\n"];
        assert_eq!(body(chunked).await.unwrap(), "salut, ce faci");
        assert_eq!(body(&[b"HTTP/1.0 200 OK\n\npana la capat"]).await.unwrap(), "pana la capat");
        assert_eq!(body(&[b"HTTP/1.1 103 Early Hints\r\nLink: x\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nda"]).await.unwrap(), "da");
        // Fără conținut, oricât s-ar anunța.
        assert_eq!(body(&[b"HTTP/1.1 204 No Content\r\nContent-Length: 9\r\n\r\n"]).await.unwrap(), "");
        let head = Request { method: "HEAD", ..GET };
        let answer = answered(&head, &[b"HTTP/1.1 404 Not Found\r\nX-One:  unu \r\nContent-Length: 9\r\n\r\n"]).await.0.unwrap();
        assert_eq!((answer.status, answer.header("x-one"), answer.header("x-two")), (404, Some("unu"), None));
    }

    #[tokio::test]
    async fn an_open_connection_does_not_hold_the_answer() {
        for text in ["Content-Length: 5\r\n\r\nsalut", "Transfer-Encoding: chunked\r\n\r\n5\r\nsalut\r\n0\r\n\r\n"] {
            let (ours, mut theirs) = tokio::io::duplex(1024);
            theirs.write_all(format!("HTTP/1.1 200 OK\r\n{text}").as_bytes()).await.unwrap();
            let answer = tokio::time::timeout(Duration::from_secs(5), exchange(ours, &GET)).await.expect("așteaptă după sfârșitul răspunsului");
            assert_eq!(answer.unwrap().body, b"salut");
        }
    }

    #[tokio::test]
    async fn damaged_answers_are_refused() {
        let start = "HTTP/1.1 200 OK\r\n";
        for rest in [
            "Content-Length: 5\r\n\r\nsal",
            "Content-Length: mult\r\n\r\n",
            "Content-Length: 65537\r\n\r\n",
            "Content-Length: 99999999999999999999\r\n\r\n",
            "Transfer-Encoding: gzip\r\n\r\n",
            "Transfer-Encoding: chunked\r\n\r\n4\r\nsal",
            "Transfer-Encoding: chunked\r\n\r\n4\r\nsalut\r\n0\r\n\r\n",
            "Transfer-Encoding: chunked\r\n\r\n10001\r\n",
            "Transfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n",
            "Transfer-Encoding: chunked\r\n\r\nx\r\n",
            "fara doua puncte\r\n\r\n",
            "X: y\r\n",
        ] {
            assert!(body(&[start.as_bytes(), rest.as_bytes()]).await.is_err(), "{rest:?}");
        }
        for whole in ["", "salut", "SSH-2.0-x\r\n\r\n", "HTTP/1.1 mere\r\n\r\n"] {
            assert!(body(&[whole.as_bytes()]).await.is_err(), "{whole:?}");
        }
    }

    #[tokio::test]
    async fn endless_answers_stop() {
        let filler = "X: y\r\n".repeat(200);
        let mut pieces: Vec<&[u8]> = vec![b"HTTP/1.1 200 OK\r\n"];
        pieces.resize(100, filler.as_bytes());
        assert!(body(&pieces).await.is_err());
        let filler = [b'x'; 1000];
        let mut pieces: Vec<&[u8]> = vec![b"HTTP/1.1 200 OK\r\n\r\n"];
        pieces.resize(100, &filler);
        assert!(body(&pieces).await.is_err());
    }
}

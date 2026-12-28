//! Protocolul prin care un program de AI cheamă unelte (Model Context Protocol): câte un mesaj JSON pe rând,
//! la intrare și la ieșire. Nu știe nimic despre mailuri.

use std::io::{BufRead, Read, Write};
use std::os::fd::AsFd;
use std::sync::{Mutex, PoisonError};

use serde_json::{Map, Value, json};

/// Versiunea fără salut: fiecare cerere spune singură ce vorbește.
const MODERN: &str = "2026-07-28";
/// Cele care încep cu `initialize`, de la cea mai nouă.
const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER: &str = "io.modelcontextprotocol/serverInfo";

const MAX_LINE: usize = 1 << 20;

/// Ce află programul de AI despre noi. Textele sunt pentru model, deci în engleză.
pub struct Offer {
    pub instructions: &'static str,
    /// Lista din `tools/list`: `name`, `description`, `inputSchema`, `annotations`.
    pub tools: Vec<Value>,
}

/// Ce răspunde o unealtă: textul, sau ce n-a mers, scris pentru model.
pub type Answer = Result<String, String>;

/// Răspunde până se închide intrarea sau ieșirea. `call` primește numai nume din `offer`.
pub fn serve(mut input: impl BufRead, mut output: impl Write, offer: &Offer, call: impl FnMut(&str, &Map<String, Value>) -> Answer) {
    let mut server = Server { offer, call, greeted: false };
    let mut line = Vec::new();
    loop {
        line.clear();
        match (&mut input).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(n) if n > MAX_LINE => return complain("mcp: un mesaj prea lung"),
            Ok(_) => {}
        }
        let Some(mut answer) = server.answer(&line) else { continue };
        answer.push('\n');
        if output.write_all(answer.as_bytes()).and_then(|()| output.flush()).is_err() {
            return;
        }
    }
}

struct Refusal {
    code: i32,
    message: &'static str,
    data: Option<Value>,
}

fn refuse<T>(code: i32, message: &'static str) -> Result<T, Refusal> {
    Err(Refusal { code, message, data: None })
}

struct Server<'a, F> {
    offer: &'a Offer,
    call: F,
    /// A venit `initialize`.
    greeted: bool,
}

impl<F: FnMut(&str, &Map<String, Value>) -> Answer> Server<'_, F> {
    /// None: nu e o cerere, deci nu are răspuns.
    fn answer(&mut self, line: &[u8]) -> Option<String> {
        if line.trim_ascii().is_empty() {
            return None;
        }
        let Ok(message) = serde_json::from_slice::<Value>(line).or_else(|_| serde_json::from_slice(&mended(line))) else {
            return Some(reply(None, refuse(-32700, "Parse error")));
        };
        let id = message.get("id").filter(|id| id.is_string() || id.is_number());
        let method = message.get("method").and_then(Value::as_str).filter(|_| message["jsonrpc"] == "2.0");
        let Some(method) = method else {
            // Un răspuns, deși nu întrebăm nimic.
            let response = message.get("method").is_none() && (message.get("result").is_some() || message.get("error").is_some());
            return (!response).then(|| reply(id, refuse(-32600, "Invalid request")));
        };
        message.get("id")?; // un anunț
        let Some(id) = id else { return Some(reply(None, refuse(-32600, "Invalid request: id must be a string or a number"))) };
        *current() = Some(id.clone());
        let result = self.result(method, message.get("params").unwrap_or(&Value::Null));
        *current() = None;
        Some(reply(Some(id), result))
    }

    fn result(&mut self, method: &str, params: &Value) -> Result<Value, Refusal> {
        if !params.is_object() && !params.is_null() {
            return refuse(-32602, "Invalid params: an object is expected");
        }
        if method == "initialize" {
            self.greeted = true;
            let wanted = params["protocolVersion"].as_str();
            let version = LEGACY.into_iter().find(|v| Some(*v) == wanted).unwrap_or(LEGACY[0]);
            return Ok(json!({
                "protocolVersion": version, "capabilities": {"tools": {}}, "serverInfo": who(), "instructions": self.offer.instructions,
            }));
        }
        let meta = &params["_meta"];
        let modern = match meta.get(VERSION) {
            Some(Value::String(version)) if version == MODERN => {
                if !meta[CAPABILITIES].is_object() {
                    return refuse(-32602, "Invalid params: _meta has no client capabilities");
                }
                true
            }
            Some(Value::String(version)) => {
                let supported: Vec<&str> = [MODERN].into_iter().chain(LEGACY).collect();
                let data = Some(json!({"supported": supported, "requested": version}));
                return Err(Refusal { code: -32022, message: "Unsupported protocol version", data });
            }
            Some(_) => return refuse(-32602, "Invalid params: the protocol version must be a string"),
            None if self.greeted || method == "ping" => false,
            None => return refuse(-32602, "Invalid params: _meta has no protocol version, and initialize was not called"),
        };
        let mut result = match method {
            "ping" if !modern => json!({}),
            "server/discover" if modern => json!({
                "supportedVersions": [MODERN], "capabilities": {"tools": {}}, "instructions": self.offer.instructions,
            }),
            "tools/list" if params["cursor"].is_null() => json!({"tools": self.offer.tools}),
            "tools/list" => return refuse(-32602, "Invalid params: unknown cursor"),
            "tools/call" => self.call(params)?,
            _ => return refuse(-32601, "Method not found"),
        };
        if modern {
            result["resultType"] = json!("complete");
            result["_meta"] = json!({SERVER: who()});
            if method != "tools/call" {
                // Lista poate fi alta după o actualizare.
                result["ttlMs"] = json!(0);
                result["cacheScope"] = json!("private");
            }
        }
        Ok(result)
    }

    fn call(&mut self, params: &Value) -> Result<Value, Refusal> {
        let nothing = Map::new();
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => &nothing,
            Some(Value::Object(arguments)) => arguments,
            Some(_) => return refuse(-32602, "Invalid params: arguments must be an object"),
        };
        let name = params["name"].as_str().unwrap_or_default();
        if !self.offer.tools.iter().any(|tool| tool["name"] == name) {
            return refuse(-32602, "Unknown tool");
        }
        let answer = (self.call)(name, arguments);
        let failed = answer.is_err();
        let text = answer.unwrap_or_else(|why| why);
        Ok(json!({"content": [{"type": "text", "text": text}], "isError": failed}))
    }
}

/// JavaScript scrie și jumătatea rămasă dintr-un emoji tăiat, ca `\ud83c`, iar `serde_json` n-o primește: în locul ei
/// se pune `\ufffd`.
fn mended(line: &[u8]) -> Vec<u8> {
    let half = |at: usize, kinds: &[u8]| {
        line.get(at..at + 6).is_some_and(|c| c.starts_with(b"\\u") && c[2].eq_ignore_ascii_case(&b'd') && kinds.contains(&c[3].to_ascii_lowercase()))
    };
    let (mut out, mut at) = (line.to_vec(), 0);
    while at < line.len() {
        at += match line[at] {
            b'\\' if half(at, b"89ab") && half(at + 6, b"cdef") => 12,
            b'\\' => {
                if half(at, b"89abcdef") {
                    out[at + 2..at + 6].copy_from_slice(b"fffd");
                }
                2
            }
            _ => 1,
        };
    }
    out
}

fn who() -> Value {
    json!({"name": "rimimail", "title": "RimiMail", "version": env!("CARGO_PKG_VERSION")})
}

/// Un singur rând: JSON-ul scris așa nu are `\n` în el.
fn reply(id: Option<&Value>, result: Result<Value, Refusal>) -> String {
    let mut message = json!({"jsonrpc": "2.0"});
    if let Some(id) = id {
        message["id"] = id.clone();
    }
    match result {
        Ok(result) => message["result"] = result,
        Err(refusal) => {
            message["error"] = json!({"code": refusal.code, "message": refusal.message});
            if let Some(data) = refusal.data {
                message["error"]["data"] = data;
            }
        }
    }
    message.to_string()
}

// --- când ceva se strică ---

/// Cererea la care se lucrează; o vede și cârligul de panică.
static CURRENT: Mutex<Option<Value>> = Mutex::new(None);

fn current() -> std::sync::MutexGuard<'static, Option<Value>> {
    CURRENT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// O panică închide programul, dar cererea primește răspuns, iar în jurnal ajunge numai locul: mesajul panicii
/// poate avea text din mailuri. Ieșirea obișnuită nu lasă în urmă o copie a memoriei, ca `abort`.
pub fn answer_panics() {
    std::panic::set_hook(Box::new(|panic| {
        if let Some(place) = panic.location() {
            complain(&format!("mcp: {}:{}", place.file(), place.line()));
        }
        if let Some(id) = current().take() {
            // Pe lângă `stdout()`, pe care o ține încuiată `serve`.
            let answer = reply(Some(&id), refuse(-32603, "Internal error")) + "\n";
            let _ = std::io::stdout().as_fd().try_clone_to_owned().and_then(|fd| std::fs::File::from(fd).write_all(answer.as_bytes()));
        }
        std::process::exit(101);
    }));
}

/// `eprintln!` se oprește cu panică dacă nu mai ascultă nimeni.
fn complain(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un text tăiat în mijlocul unui emoji; fără răspuns, programul de AI ar aștepta un minut.
    #[test]
    fn half_an_emoji_is_answered() {
        for (sent, got) in [
            (r"a\ud83c", "a\u{FFFD}"), (r"\uDF55b", "\u{FFFD}b"), (r"\ud83c\ud83c\udf55", "\u{FFFD}🍕"), (r"\\ud83c \ud83c\n", "\\ud83c \u{FFFD}\n"),
        ] {
            let call = format!(r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"echo","arguments":{{"q":"{sent}"}}}}}}"#);
            let answers = session(lines(&[hello("2025-11-25")]) + &call + "\n");
            let text = answers[1]["result"]["content"][0]["text"].as_str().unwrap();
            assert_eq!((&answers[1]["id"], serde_json::from_str::<Value>(text).unwrap()), (&json!(7), json!({"q": got})), "{sent}");
        }
    }

    fn offer() -> Offer {
        Offer { instructions: "Read only.", tools: vec![json!({"name": "echo", "inputSchema": {"type": "object"}})] }
    }

    /// Răspunsurile la rândurile primite, prin aceeași ușă ca în program.
    fn session(input: impl AsRef<[u8]>) -> Vec<Value> {
        let mut output = Vec::new();
        serve(input.as_ref(), &mut output, &offer(), |name, arguments| {
            assert_eq!(name, "echo");
            match arguments.get("fail") {
                Some(_) => Err("No such message.".to_owned()),
                None => Ok(Value::Object(arguments.clone()).to_string()),
            }
        });
        let text = String::from_utf8(output).unwrap();
        assert!(text.is_empty() || text.ends_with('\n'));
        text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    fn lines(messages: &[Value]) -> String {
        messages.iter().map(|m| m.to_string() + "\n").collect()
    }

    fn hello(version: &str) -> Value {
        json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": version, "capabilities": {}, "clientInfo": {"name": "x", "version": "1"}}})
    }

    fn modern(id: i32, method: &str, version: &str) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": {"_meta": {VERSION: version, CAPABILITIES: {}}}})
    }

    fn codes(answers: &[Value]) -> Vec<i64> {
        answers.iter().map(|a| a["error"]["code"].as_i64().unwrap_or_default()).collect()
    }

    #[test]
    fn legacy_session() {
        for version in LEGACY {
            let answers = session(lines(&[
                hello(version),
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                json!({"jsonrpc": "2.0", "id": "a", "method": "ping"}),
                json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {"_meta": {"progressToken": 1}}}),
                json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "echo", "arguments": {"q": "ș\n"}}}),
                json!({"jsonrpc": "2.0", "id": 4, "method": "server/discover"}),
            ]));
            assert_eq!(answers[0]["result"], json!({
                "protocolVersion": version, "capabilities": {"tools": {}}, "instructions": "Read only.",
                "serverInfo": {"name": "rimimail", "title": "RimiMail", "version": env!("CARGO_PKG_VERSION")},
            }));
            // Fără câmpurile versiunii noi.
            assert_eq!(answers[1], json!({"jsonrpc": "2.0", "id": "a", "result": {}}));
            assert_eq!(answers[2], json!({"jsonrpc": "2.0", "id": 2, "result": {"tools": offer().tools}}));
            assert_eq!(answers[3], json!({"jsonrpc": "2.0", "id": 3, "result": {"content": [{"type": "text", "text": "{\"q\":\"ș\\n\"}"}], "isError": false}}));
            assert_eq!(codes(&answers[4..]), [-32601]);
        }
        // O versiune necunoscută primește cea mai nouă dintre cele cu salut, niciodată pe cea fără.
        for unknown in ["2099-01-01", MODERN, ""] {
            assert_eq!(session(lines(&[hello(unknown)]))[0]["result"]["protocolVersion"], "2025-11-25");
        }
    }

    #[test]
    fn modern_session() {
        let mut call = modern(3, "tools/call", MODERN);
        call["params"]["name"] = json!("echo");
        let answers = session(lines(&[
            modern(1, "server/discover", MODERN), modern(2, "tools/list", MODERN), call, modern(4, "ping", MODERN),
            modern(5, "subscriptions/listen", MODERN), hello("2025-06-18"), json!({"jsonrpc": "2.0", "id": 6, "method": "ping"}), modern(7, "tools/list", MODERN),
        ]));
        let who = json!({SERVER: who()});
        assert_eq!(answers[0]["result"], json!({
            "resultType": "complete", "supportedVersions": [MODERN], "capabilities": {"tools": {}}, "instructions": "Read only.",
            "ttlMs": 0, "cacheScope": "private", "_meta": who,
        }));
        assert_eq!(answers[1]["result"], json!({"resultType": "complete", "tools": offer().tools, "ttlMs": 0, "cacheScope": "private", "_meta": who}));
        assert_eq!(answers[2]["result"], json!({"resultType": "complete", "content": [{"type": "text", "text": "{}"}], "isError": false, "_meta": who}));
        assert_eq!(codes(&answers[3..5]), [-32601, -32601]);
        // Amândouă felurile, în același proces.
        assert_eq!(answers[5]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(answers[6]["result"], json!({}));
        assert_eq!(answers[7]["result"]["resultType"], "complete");
    }

    #[test]
    fn versions_are_checked() {
        let answers = session(lines(&[modern(1, "server/discover", "2027-01-01")]));
        assert_eq!(answers[0]["error"]["code"], -32022);
        assert_eq!(answers[0]["error"]["data"], json!({"supported": [MODERN, "2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"], "requested": "2027-01-01"}));
        let answers = session(lines(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "server/discover", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {"_meta": {VERSION: MODERN}}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": {"_meta": {VERSION: 7, CAPABILITIES: {}}}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "ping"}),
        ]));
        assert_eq!(codes(&answers), [-32602, -32602, -32602, -32602, 0]);
    }

    #[test]
    fn calls_are_checked() {
        let call = |params: Value| json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params});
        let answers = session(lines(&[
            hello("2025-11-25"),
            call(json!({"name": "echo"})),
            call(json!({"name": "echo", "arguments": null})),
            call(json!({"name": "echo", "arguments": {"fail": 1}})),
            call(json!({"name": "echo", "arguments": [1]})),
            call(json!({"name": "rm"})),
            call(json!({})),
            call(json!([1])),
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"cursor": "x"}}),
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"cursor": null}}),
            json!({"jsonrpc": "2.0", "id": 1, "method": "prompts/list"}),
        ]));
        assert_eq!(answers[1], answers[2]);
        assert_eq!(answers[3]["result"], json!({"content": [{"type": "text", "text": "No such message."}], "isError": true}));
        assert_eq!(codes(&answers), [0, 0, 0, 0, -32602, -32602, -32602, -32602, -32602, 0, -32601]);
    }

    #[test]
    fn broken_messages() {
        let input = [
            b"\n  \r\n".as_slice(),
            b"{\"jsonrpc\":\n", b"\xFF\xFE\n", &[b"[".repeat(100_000).as_slice(), b"\n"].concat(),
            b"[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}]\n", b"7\n", b"{}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"ping\"}\n",
            b"{\"id\":8,\"method\":\"ping\"}\n",
            // Fără răspuns: anunțuri, chiar și necunoscute, și răspunsuri.
            b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":3}}\n",
            b"{\"jsonrpc\":\"2.0\",\"method\":\"tools/call\"}\n", b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":9.5,\"method\":\"ping\"}\r\n",
            b"{\"jsonrpc\":\"2.0\",\"id\":\"\\u0219\\\"\",\"method\":\"ping\"}", // ultimul rând, fără `\n`
        ].concat();
        let answers = session(input);
        assert_eq!(codes(&answers), [-32700, -32700, -32700, -32600, -32600, -32600, -32600, -32600, 0, 0]);
        let ids: Vec<_> = answers.iter().map(|a| a.get("id").cloned()).collect();
        assert_eq!(ids[..7], vec![None; 7]);
        assert_eq!(ids[7..], [Some(json!(8)), Some(json!(9.5)), Some(json!("ș\""))]);
    }

    #[test]
    fn the_session_ends() {
        assert!(session("").is_empty());
        let ping = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}";
        // Cât încape, trece; peste atât, nu se mai citește nimic.
        let padded = |length: usize| format!("{ping}{}\n{ping}\n", " ".repeat(length - ping.len() - 1));
        assert_eq!(session(padded(MAX_LINE)).len(), 2);
        assert!(session(padded(MAX_LINE + 1)).is_empty());
        // Nu mai ascultă nimeni: se termină, fără panică.
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        serve(format!("{ping}\n{ping}\n").as_bytes(), Closed, &offer(), |_, _| unreachable!());
    }

    /// Se cheamă pe sine: cârligul închide tot procesul.
    #[test]
    fn a_panic_is_answered() {
        const CHILD: &str = "RIMIMAIL_TEST_PANIC";
        let request = lines(&[hello("2025-11-25"), json!({"jsonrpc": "2.0", "id": "ș7", "method": "tools/call", "params": {"name": "echo"}})]);
        if std::env::var_os(CHILD).is_some() {
            answer_panics();
            serve(request.as_bytes(), std::io::stdout().lock(), &offer(), |_, _| panic!("text SECRET"));
            return;
        }
        let test = "ai::mcp::tests::a_panic_is_answered";
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([test, "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let (out, err) = (String::from_utf8(output.stdout).unwrap(), String::from_utf8(output.stderr).unwrap());
        assert_eq!(output.status.code(), Some(101), "{out}\n{err}");
        let last: Value = serde_json::from_str(out.lines().last().unwrap()).unwrap();
        assert_eq!(last, json!({"jsonrpc": "2.0", "id": "ș7", "error": {"code": -32603, "message": "Internal error"}}));
        assert!(err.contains("mcp: src/ai/mcp.rs:"), "{err}");
        assert!(!out.contains("SECRET") && !err.contains("SECRET"), "{out}\n{err}");
    }
}

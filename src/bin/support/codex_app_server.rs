//! `codex app-server` for the harness double, on both transports oneharness
//! drives a controlled Codex turn over: `--listen unix://PATH`, the shared server
//! it starts by default, and the stdio one a config's `app_server =
//! "per-dispatch"` asks for.
//!
//! Only as much of Codex's protocol as a turn needs. What oneharness would never
//! send is refused by exiting with the reason on stderr, which it reports as the
//! server lost under the turn. The turn's words are [`super::answer`]'s, so its
//! prompt steers them as it does every other turn of the double; the sentinels
//! read only here are in the double's own table.

use std::collections::HashMap;
use std::convert::Infallible;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// An upgrade request past this is refused rather than read on.
const UPGRADE_LIMIT: u64 = 16 * 1024;

/// How often the server looks whether its journey is over.
const WATCH_EVERY: Duration = Duration::from_millis(200);

/// Codex's user-agent shape. The release is one oneharness knows to take
/// `excludeTurns`, which it does not send a server that names none.
const USER_AGENT: &str = "oneharness/0.177.4 (oneagentgraph fake)";

const TEXT_FRAME: u8 = 0x1;
const CLOSE_FRAME: u8 = 0x8;

/// The request a client last opened a thread with.
#[derive(Clone, Copy, Serialize)]
#[serde(tag = "method")]
enum Opening {
    #[serde(rename = "thread/start")]
    Started,
    #[serde(rename = "thread/resume")]
    Resumed { exclude_turns: bool },
}

struct Server {
    next_thread: AtomicUsize,
    next_turn: AtomicUsize,
    /// Every thread a connection holds open: a turn may only name one.
    threads: Mutex<HashMap<String, Opening>>,
}

/// Serve whichever transport `argv` asks for, until its client or its journey is
/// over.
pub fn run(argv: &[String]) -> ! {
    let server = Server {
        next_thread: AtomicUsize::new(1),
        next_turn: AtomicUsize::new(1),
        threads: Mutex::new(HashMap::new()),
    };
    let Some(listen) = super::flag(argv, "--listen") else {
        serve_stdio(&server);
    };
    match listen.strip_prefix("unix://") {
        Some(address) => serve(server, Path::new(address)),
        None => fail(&format!("cannot listen on {listen}")),
    }
}

/// Serve one dispatch, a message a line, until it closes stdin.
fn serve_stdio(server: &Server) -> ! {
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let reply = |message: &Value| {
            super::emit(message);
            Ok(())
        };
        if let Err(why) = receive(server, reply, line.as_bytes()) {
            fail(&why.to_string());
        }
    }
    std::process::exit(0);
}

/// Serve every connection to `address` until its directory goes away with the
/// journey's workspace, or oneharness's pool stops this process first.
fn serve(server: Server, address: &Path) -> ! {
    let listener = UnixListener::bind(address)
        .unwrap_or_else(|why| fail(&format!("cannot bind {}: {why}", address.display())));
    let server = Arc::new(server);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let server = Arc::clone(&server);
            std::thread::spawn(move || {
                match converse(&server, stream) {
                    // The client left: the connection is over, and the server is not.
                    Err(why) if why.kind() != io::ErrorKind::InvalidData => {}
                    Err(why) => fail(&why.to_string()),
                    Ok(never) => match never {},
                }
            });
        }
    });
    while address.symlink_metadata().is_ok() {
        std::thread::sleep(WATCH_EVERY);
    }
    std::process::exit(0);
}

fn fail(why: &str) -> ! {
    eprintln!("fake-harness: codex app-server: {why}");
    std::process::exit(2);
}

fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What oneharness would never send, as the error [`serve`] fails on.
fn refused(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

/// One connection: the upgrade, then every request until the client is gone,
/// which reads as any error but a [`refused`] one.
fn converse(server: &Server, mut writer: UnixStream) -> io::Result<Infallible> {
    let mut reader = BufReader::new(writer.try_clone()?);
    let key = read_upgrade(&mut reader)?;
    writer.write_all(
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {}\r\n\r\n",
            oneharness_core::io::websocket::accept_key(&key)
        )
        .as_bytes(),
    )?;
    loop {
        let message = read_message(&mut reader)?;
        receive(server, |reply| send(&mut writer, reply), &message)?;
    }
}

/// The `Sec-WebSocket-Key` of the client's upgrade request.
fn read_upgrade(reader: &mut impl BufRead) -> io::Result<String> {
    let mut key = None;
    for line in reader.take(UPGRADE_LIMIT).lines() {
        let line = line?;
        if line.is_empty() {
            return key.ok_or_else(|| refused("the upgrade carries no Sec-WebSocket-Key"));
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("sec-websocket-key") {
                key = Some(value.trim().to_string());
            }
        }
    }
    Err(io::ErrorKind::UnexpectedEof.into())
}

/// The client's next message, unmasked.
///
/// oneharness sends each message as one masked text frame, and no journey's
/// prompt reaches the 64 KiB a longer length form is for; anything else is
/// refused.
fn read_message(stream: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut head = [0u8; 2];
    stream.read_exact(&mut head)?;
    if head[0] & 0x0f == CLOSE_FRAME {
        return Err(io::ErrorKind::ConnectionAborted.into());
    }
    if head[0] != 0x80 | TEXT_FRAME || head[1] & 0x80 == 0 || head[1] == 0xff {
        return Err(refused(format!(
            "not a masked text frame under 64 KiB: {head:02x?}"
        )));
    }
    let mut length = [0, head[1] & 0x7f];
    if length[1] == 126 {
        stream.read_exact(&mut length)?;
    }
    let mut mask = [0u8; 4];
    stream.read_exact(&mut mask)?;
    let mut payload = vec![0u8; usize::from(u16::from_be_bytes(length))];
    stream.read_exact(&mut payload)?;
    for (byte, mask) in payload.iter_mut().zip(mask.iter().cycle()) {
        *byte ^= mask;
    }
    Ok(payload)
}

fn send(writer: &mut UnixStream, message: &Value) -> io::Result<()> {
    let payload = message.to_string();
    let length = u16::try_from(payload.len()).map_err(|_| refused("a reply of 64 KiB or more"))?;
    let mut frame = vec![0x80 | TEXT_FRAME];
    match u8::try_from(length) {
        Ok(length) if length < 126 => frame.push(length),
        _ => {
            frame.push(126);
            frame.extend_from_slice(&length.to_be_bytes());
        }
    }
    frame.extend_from_slice(payload.as_bytes());
    writer.write_all(&frame)
}

/// A request with an `id`, or a notification without one.
#[derive(Deserialize)]
struct Envelope {
    id: Option<u64>,
    #[serde(flatten)]
    call: Call,
}

/// Every message a oneharness turn sends a shared server. Another method fails to
/// parse, so one it starts sending fails a journey rather than being ignored.
#[derive(Deserialize)]
#[serde(tag = "method", content = "params")]
enum Call {
    #[serde(rename = "initialize")]
    Initialize {},
    #[serde(rename = "initialized")]
    Initialized {},
    #[serde(rename = "thread/start", rename_all = "camelCase")]
    ThreadStart { model: Option<String> },
    #[serde(rename = "thread/resume", rename_all = "camelCase")]
    ThreadResume {
        thread_id: String,
        model: Option<String>,
        #[serde(default)]
        exclude_turns: bool,
    },
    #[serde(rename = "turn/start", rename_all = "camelCase")]
    TurnStart {
        thread_id: String,
        input: Vec<InputItem>,
    },
    #[serde(rename = "thread/unsubscribe", rename_all = "camelCase")]
    ThreadUnsubscribe { thread_id: String },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum InputItem {
    Text { text: String },
}

/// Act on one message, answering it through `reply`.
fn receive(
    server: &Server,
    mut reply: impl FnMut(&Value) -> io::Result<()>,
    message: &[u8],
) -> io::Result<()> {
    let Envelope { id, call } =
        serde_json::from_slice(message).map_err(|why| refused(why.to_string()))?;
    let result = match call {
        Call::Initialized {} => return Ok(()),
        Call::Initialize {} => json!({"userAgent": USER_AGENT}),
        Call::ThreadStart { model } => {
            let number = server.next_thread.fetch_add(1, Ordering::SeqCst);
            let thread = format!("fake-thread-{}-{number}", std::process::id());
            opened(server, thread, Opening::Started, model)
        }
        // By whatever id it is named, as Codex rejoins a stored thread.
        Call::ThreadResume {
            thread_id,
            model,
            exclude_turns,
        } => opened(server, thread_id, Opening::Resumed { exclude_turns }, model),
        Call::TurnStart { thread_id, input } => {
            return turn(server, reply, id, &thread_id, input);
        }
        Call::ThreadUnsubscribe { thread_id } => {
            let held = lock(&server.threads).remove(&thread_id).is_some();
            json!({"status": if held { "unsubscribed" } else { "notLoaded" }})
        }
    };
    reply(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// Hold `thread` open, and answer for it under the model the client asked for,
/// unless the journey names the one it is served.
fn opened(server: &Server, thread: String, opening: Opening, model: Option<String>) -> Value {
    lock(&server.threads).insert(thread.clone(), opening);
    let served = std::env::var("FAKE_HARNESS_SERVED_MODEL").ok();
    json!({"thread": {"id": thread}, "model": served.or(model)})
}

fn turn(
    server: &Server,
    mut reply: impl FnMut(&Value) -> io::Result<()>,
    id: Option<u64>,
    thread: &str,
    input: Vec<InputItem>,
) -> io::Result<()> {
    let opening = lock(&server.threads).get(thread).copied().ok_or_else(|| {
        refused(format!(
            "turn/start names thread {thread}, which is not open"
        ))
    })?;
    let prompt = input
        .into_iter()
        .map(|InputItem::Text { text }| text)
        .collect::<Vec<_>>()
        .join("\n");
    let turn = format!(
        "fake-turn-{}",
        server.next_turn.fetch_add(1, Ordering::SeqCst)
    );
    reply(
        &json!({"jsonrpc": "2.0", "id": id, "result": {"turn": {"id": turn, "status": "inProgress"}}}),
    )?;
    let mut notify = |method: &str, params: Value| {
        reply(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    };
    notify(
        "turn/started",
        json!({"threadId": thread, "turn": {"id": turn}}),
    )?;
    super::record(
        &prompt,
        "record-codex-turn",
        &json!({"server_pid": std::process::id(), "thread": thread, "opening": opening})
            .to_string(),
    );
    if super::steers(&prompt, "codex-server-dies") {
        return Err(refused("asked to die under this turn"));
    }
    let text = super::answer(&prompt).map_err(refused)?;
    notify(
        "item/agentMessage/delta",
        json!({"threadId": thread, "turnId": turn, "itemId": "item-0", "delta": text}),
    )?;
    notify(
        "turn/completed",
        json!({"threadId": thread, "turn": {"id": turn, "status": "completed"}}),
    )
}

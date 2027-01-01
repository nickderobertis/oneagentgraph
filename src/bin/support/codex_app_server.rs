//! `codex app-server --listen unix://PATH` for the harness double: the shared
//! server oneharness runs every controlled Codex turn on unless a config says
//! `app_server = "per-dispatch"`.
//!
//! Only as much of Codex's protocol as a turn needs: the WebSocket upgrade, then
//! JSON-RPC. What oneharness would never send is refused by exiting with the
//! reason on stderr, which it reports as the server lost under the turn. The
//! turn's words are [`super::answer`]'s, so its prompt steers them as it does
//! every other turn of the double; the sentinels read only here are in the
//! double's own table.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// The longest path `sun_path` holds on every unix this suite runs on. A longer
/// address is bound elsewhere and linked, as Codex itself does.
const SUN_PATH_BUDGET: usize = 100;

/// A frame past this is refused rather than allocated: a turn's prompt is the
/// largest thing oneharness sends.
const MESSAGE_LIMIT: u64 = 16 * 1024 * 1024;

/// The upgrade request's own bound, for the same reason.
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

/// The address `argv` asks a shared server to listen on, when it asks for one.
pub fn listen_address(argv: &[String]) -> Option<PathBuf> {
    super::flag(argv, "--listen")?
        .strip_prefix("unix://")
        .map(PathBuf::from)
}

/// Serve every connection to `address` until its directory goes away with the
/// journey's workspace, or oneharness's pool stops this process first.
pub fn serve(address: &Path) -> ! {
    let bound = bind(address);
    let server = Arc::new(Server {
        next_thread: AtomicUsize::new(1),
        next_turn: AtomicUsize::new(1),
        threads: Mutex::new(HashMap::new()),
    });
    std::thread::spawn(move || {
        for stream in bound.listener.incoming().flatten() {
            let server = Arc::clone(&server);
            std::thread::spawn(move || {
                if let Err(why) = converse(&server, stream) {
                    fail(&why);
                }
            });
        }
    });
    while address.symlink_metadata().is_ok() {
        std::thread::sleep(WATCH_EVERY);
    }
    let _ = std::fs::remove_file(&bound.socket);
    std::process::exit(0);
}

fn fail(why: &str) -> ! {
    eprintln!("fake-harness: codex app-server: {why}");
    std::process::exit(2);
}

struct Bound {
    listener: UnixListener,
    /// Where the socket really is: the address, or what it links to.
    socket: PathBuf,
}

fn bind(address: &Path) -> Bound {
    let socket = if address.as_os_str().len() < SUN_PATH_BUDGET {
        address.to_path_buf()
    } else {
        let short = PathBuf::from(format!("/tmp/oag-codex-{}.sock", std::process::id()));
        if let Err(why) = std::os::unix::fs::symlink(&short, address) {
            fail(&format!("cannot link {}: {why}", address.display()));
        }
        short
    };
    match UnixListener::bind(&socket) {
        Ok(listener) => Bound { listener, socket },
        Err(why) => fail(&format!("cannot bind {}: {why}", socket.display())),
    }
}

fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One connection: the upgrade, then every request until the client is gone.
fn converse(server: &Server, stream: UnixStream) -> Result<(), String> {
    let mut writer = stream
        .try_clone()
        .map_err(|why| format!("cannot write to a connection: {why}"))?;
    let mut reader = BufReader::new(stream);
    let Some(key) = read_upgrade(&mut reader)? else {
        return Ok(());
    };
    // A failed write is the client having left, which the next read reports.
    let _ = writer.write_all(
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {}\r\n\r\n",
            oneharness_core::io::websocket::accept_key(&key)
        )
        .as_bytes(),
    );
    while let Some(message) = read_message(&mut reader)? {
        let envelope: Envelope = serde_json::from_slice(&message).map_err(|why| {
            format!(
                "not a JSON-RPC message ({why}): {}",
                String::from_utf8_lossy(&message)
            )
        })?;
        handle(server, &mut writer, envelope)?;
    }
    Ok(())
}

/// The `Sec-WebSocket-Key` of the client's upgrade request; `None` when the
/// client left before finishing it.
fn read_upgrade(reader: &mut impl BufRead) -> Result<Option<String>, String> {
    let mut key = None;
    let mut head = reader.take(UPGRADE_LIMIT);
    loop {
        let mut line = String::new();
        head.read_line(&mut line)
            .map_err(|why| format!("unreadable upgrade request: {why}"))?;
        if line == "\r\n" {
            return key
                .map(Some)
                .ok_or_else(|| "the upgrade request carries no Sec-WebSocket-Key".to_string());
        }
        if !line.ends_with("\r\n") {
            return Ok(None);
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("sec-websocket-key") {
                key = Some(value.trim().to_string());
            }
        }
    }
}

/// The client's next message, unmasked; `None` once it closes or is gone.
///
/// oneharness sends each message as one masked text frame, so anything else is
/// refused.
fn read_message(stream: &mut impl Read) -> Result<Option<Vec<u8>>, String> {
    let mut head = [0u8; 2];
    if stream.read_exact(&mut head).is_err() || head[0] & 0x0f == CLOSE_FRAME {
        return Ok(None);
    }
    if head[0] != 0x80 | TEXT_FRAME || head[1] & 0x80 == 0 {
        return Err(format!("not one whole masked text frame: {head:02x?}"));
    }
    let extended = match head[1] & 0x7f {
        126 => 2,
        127 => 8,
        _ => 0,
    };
    let mut length = [0u8; 8];
    if stream.read_exact(&mut length[8 - extended..]).is_err() {
        return Ok(None);
    }
    let length = match extended {
        0 => u64::from(head[1] & 0x7f),
        _ => u64::from_be_bytes(length),
    };
    if length > MESSAGE_LIMIT {
        return Err(format!("a message of {length} bytes"));
    }
    let mut mask = [0u8; 4];
    let mut payload = Vec::new();
    if stream.read_exact(&mut mask).is_err()
        || stream.take(length).read_to_end(&mut payload).is_err()
        || payload.len() as u64 != length
    {
        return Ok(None);
    }
    for (byte, mask) in payload.iter_mut().zip(mask.iter().cycle()) {
        *byte ^= mask;
    }
    Ok(Some(payload))
}

fn send(writer: &mut UnixStream, message: &Value) {
    let payload = message.to_string();
    let mut frame = vec![0x80 | TEXT_FRAME];
    match (u8::try_from(payload.len()), u16::try_from(payload.len())) {
        (Ok(length), _) if length < 126 => frame.push(length),
        (_, Ok(length)) => {
            frame.push(126);
            frame.extend_from_slice(&length.to_be_bytes());
        }
        _ => {
            frame.push(127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
    }
    frame.extend_from_slice(payload.as_bytes());
    // A failed write is the client having left, which the next read reports.
    let _ = writer.write_all(&frame);
}

/// A request with an `id`, or a notification without one.
#[derive(Deserialize)]
struct Envelope {
    id: Option<u64>,
    #[serde(flatten)]
    call: Call,
}

/// Every message oneharness sends a shared server. Another method fails to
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
    #[serde(rename = "thread/loaded/list")]
    ThreadLoadedList {},
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum InputItem {
    Text { text: String },
}

fn handle(server: &Server, writer: &mut UnixStream, envelope: Envelope) -> Result<(), String> {
    let Envelope { id, call } = envelope;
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
            return turn(server, writer, id, &thread_id, input);
        }
        Call::ThreadUnsubscribe { thread_id } => {
            let held = lock(&server.threads).remove(&thread_id).is_some();
            json!({"status": if held { "unsubscribed" } else { "notLoaded" }})
        }
        Call::ThreadLoadedList {} => {
            let threads: Vec<String> = lock(&server.threads).keys().cloned().collect();
            json!({"data": threads, "nextCursor": null})
        }
    };
    send(
        writer,
        &json!({"jsonrpc": "2.0", "id": id, "result": result}),
    );
    Ok(())
}

/// Hold `thread` open, and answer for it under the model the client asked for.
fn opened(server: &Server, thread: String, opening: Opening, model: Option<String>) -> Value {
    lock(&server.threads).insert(thread.clone(), opening);
    json!({"thread": {"id": thread}, "model": model})
}

fn turn(
    server: &Server,
    writer: &mut UnixStream,
    id: Option<u64>,
    thread: &str,
    input: Vec<InputItem>,
) -> Result<(), String> {
    let opening = lock(&server.threads)
        .get(thread)
        .copied()
        .ok_or_else(|| format!("turn/start names thread {thread}, which is not open"))?;
    let prompt = input
        .into_iter()
        .map(|InputItem::Text { text }| text)
        .collect::<Vec<_>>()
        .join("\n");
    let turn = format!(
        "fake-turn-{}",
        server.next_turn.fetch_add(1, Ordering::SeqCst)
    );
    send(
        writer,
        &json!({"jsonrpc": "2.0", "id": id,
            "result": {"turn": {"id": turn, "status": "inProgress"}}}),
    );
    let mut notify = |method: &str, params: Value| {
        send(
            writer,
            &json!({"jsonrpc": "2.0", "method": method, "params": params}),
        );
    };
    notify(
        "turn/started",
        json!({"threadId": thread, "turn": {"id": turn}}),
    );
    super::record(
        &prompt,
        "record-codex-turn",
        &json!({"server_pid": std::process::id(), "thread": thread, "opening": opening})
            .to_string(),
    );
    if super::steers(&prompt, "codex-server-dies") {
        return Err("asked to die under this turn".to_string());
    }
    let text = super::answer(&prompt)?;
    notify(
        "item/agentMessage/delta",
        json!({"threadId": thread, "turnId": turn, "itemId": "item-0", "delta": text}),
    );
    notify(
        "turn/completed",
        json!({"threadId": thread, "turn": {"id": turn, "status": "completed"}}),
    );
    Ok(())
}

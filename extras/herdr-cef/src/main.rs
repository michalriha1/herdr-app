//! herdr-cef: off-screen Chromium for the Herdr `cef-browser` mod.
//!
//! One process serves every browser tab. It listens on 127.0.0.1 (a random
//! port), writes `<state>/port` as "<port> <token>", and speaks newline-
//! delimited JSON to each connection. A connection's first line must be
//! `{"op":"hello","token":...}`.
//!
//! Pages render off-screen; each repaint is encoded as QOI into
//! `<frames>/<id>.<n>.qoi` (the mod draws it with `image()`), and the
//! connection that opened the page gets `{"ev":"frame",...}`. Input arrives as
//! commands. Outgoing JSON is ASCII-only so the mod can decode bytes cheaply.
//!
//!   herdr-cef --state <dir> --frames <dir> --token <secret>

#[cfg(target_os = "macos")]
mod mac;
mod browser;
mod frames;
mod input;
#[cfg(target_os = "macos")]
mod ramdisk;

use std::{
    cell::RefCell,
    collections::HashMap,
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    time::{Duration, Instant},
};

use cef::{args::Args, *};
use serde_json::{Value, json};

/// How long the host waits with no connection before it quits.
const IDLE_QUIT: Duration = Duration::from_secs(120);

pub struct Config {
    pub state: PathBuf,
    pub frames: PathBuf,
    pub token: String,
}

static FRAMES: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Where frame files go.
pub fn frames_dir() -> Option<PathBuf> {
    FRAMES.get().cloned()
}

thread_local! {
    /// Events handlers raise, for the connection that owns the page.
    static EVENTS: RefCell<Vec<(String, Value)>> = const { RefCell::new(Vec::new()) };
}

/// Queues `event` for the connection that owns page `id`.
pub fn emit(id: &str, mut event: Value) {
    event["id"] = json!(id);
    EVENTS.with_borrow_mut(|events| events.push((id.to_owned(), event)));
}

struct Connection {
    stream: TcpStream,
    input: Vec<u8>,
    authed: bool,
    dead: bool,
}

impl Connection {
    fn send(&mut self, event: &Value) {
        let mut line = ascii_json(event);
        line.push('\n');
        if let Err(error) = self.stream.write_all(line.as_bytes())
            && error.kind() != ErrorKind::WouldBlock
        {
            self.dead = true;
        }
    }
}

/// JSON with every non-ASCII character escaped, so it is valid in any decoding.
fn ascii_json(value: &Value) -> String {
    let text = value.to_string();
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

fn arg(name: &str) -> Option<String> {
    let mut args = std::env::args();
    while let Some(a) = args.next() {
        if a == name {
            return args.next();
        }
    }
    None
}

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "macos")]
    let _loader = {
        let loader = library_loader::LibraryLoader::new(&std::env::current_exe().unwrap(), false);
        assert!(loader.load(), "cannot load the CEF framework");
        loader
    };
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    let args = Args::new();
    let cmd = args.as_cmd_line().expect("command line");
    let is_browser_process = cmd.has_switch(Some(&CefString::from("type"))) != 1;
    let mut app = browser::app();
    let ret = execute_process(Some(args.as_main_args()), Some(&mut app), std::ptr::null_mut());
    if !is_browser_process {
        return (ret.max(0) as u8).into();
    }

    let Some(state) = arg("--state").map(PathBuf::from) else {
        eprintln!("usage: herdr-cef --state <dir> --frames <dir> --token <secret>");
        return 2.into();
    };
    let config = Config {
        frames: arg("--frames").map(PathBuf::from).unwrap_or_else(|| state.join("frames")),
        token: arg("--token").unwrap_or_default(),
        state,
    };
    if config.token.len() < 16 {
        eprintln!("--token must be at least 16 characters");
        return 2.into();
    }
    let _ = std::fs::create_dir_all(&config.state);
    #[cfg(target_os = "macos")]
    let ram = if arg("--no-ramdisk").is_none() && !std::env::args().any(|a| a == "--no-ramdisk") {
        ramdisk::setup(&config.state, &config.frames)
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    eprintln!("frames on {}", if ram.is_some() { "a RAM disk" } else { "disk" });
    let _ = std::fs::create_dir_all(&config.frames);
    let _ = FRAMES.set(config.frames.clone());
    // Frames from an earlier run would never be deleted.
    if let Ok(entries) = std::fs::read_dir(&config.frames) {
        for entry in entries.flatten() {
            if entry.path().extension().is_some_and(|e| e == "qoi" || e == "tmp") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    #[cfg(target_os = "macos")]
    mac::setup();

    let profile = config.state.join("profile");
    let settings = Settings {
        windowless_rendering_enabled: 1,
        no_sandbox: 1,
        persist_session_cookies: 1,
        root_cache_path: CefString::from(profile.to_string_lossy().as_ref()),
        cache_path: CefString::from(profile.join("Default").to_string_lossy().as_ref()),
        log_severity: LogSeverity::WARNING,
        ..Default::default()
    };
    if initialize(Some(args.as_main_args()), Some(&settings), Some(&mut app), std::ptr::null_mut()) != 1 {
        eprintln!("CEF failed to initialize");
        return 1.into();
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().unwrap().port();
    let port_file = config.state.join("port");
    let tmp = config.state.join("port.tmp");
    std::fs::write(&tmp, format!("{port} {}\n", config.token)).expect("write port file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &port_file).expect("publish port file");
    eprintln!("herdr-cef listening on 127.0.0.1:{port}");

    let encoder = frames::Encoder::start(config.frames.clone());
    let mut connections: HashMap<u64, Connection> = HashMap::new();
    let mut owners: HashMap<String, u64> = HashMap::new();
    let mut next_conn = 0u64;
    let mut last_client = Instant::now();

    loop {
        // New connections.
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(true);
                    let _ = stream.set_nodelay(true);
                    next_conn += 1;
                    connections.insert(next_conn, Connection { stream, input: Vec::new(), authed: false, dead: false });
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }

        // Commands.
        let mut commands: Vec<(u64, Value)> = Vec::new();
        for (cid, conn) in connections.iter_mut() {
            let mut buf = [0u8; 65536];
            loop {
                match conn.stream.read(&mut buf) {
                    Ok(0) => {
                        conn.dead = true;
                        break;
                    }
                    Ok(n) => conn.input.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => {
                        conn.dead = true;
                        break;
                    }
                }
            }
            while let Some(pos) = conn.input.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = conn.input.drain(..=pos).collect();
                let Ok(value) = serde_json::from_slice::<Value>(&line) else { continue };
                if !conn.authed {
                    if value["op"] == "hello" && value["token"].as_str() == Some(config.token.as_str()) {
                        conn.authed = true;
                        conn.send(&json!({ "ev": "ready" }));
                    } else {
                        conn.dead = true;
                    }
                    continue;
                }
                commands.push((*cid, value));
            }
        }
        for (cid, command) in commands {
            if command["op"] == "open"
                && let Some(id) = command["id"].as_str()
            {
                owners.insert(id.to_owned(), cid);
            }
            if command["op"] == "quit" {
                browser::close_all();
                shutdown();
                return 0.into();
            }
            if let Some(reply) = browser::handle(&command, &encoder)
                && let Some(conn) = connections.get_mut(&cid)
            {
                conn.send(&reply);
            }
        }

        do_message_loop_work();

        // Encoded frames and handler events, to their pages' connections.
        for (id, event) in encoder.finished().into_iter().chain(EVENTS.with_borrow_mut(std::mem::take)) {
            if let Some(conn) = owners.get(&id).and_then(|cid| connections.get_mut(cid)) {
                conn.send(&event);
            }
        }
        browser::flush_frames(&encoder);

        // Pages whose connection went away close with it.
        let dead: Vec<u64> = connections.iter().filter(|(_, c)| c.dead).map(|(id, _)| *id).collect();
        for cid in dead {
            connections.remove(&cid);
            let orphans: Vec<String> = owners.iter().filter(|(_, c)| **c == cid).map(|(id, _)| id.clone()).collect();
            for id in orphans {
                owners.remove(&id);
                browser::close(&id);
            }
        }
        if !connections.is_empty() {
            last_client = Instant::now();
        } else if last_client.elapsed() > IDLE_QUIT {
            break;
        }
        std::thread::sleep(Duration::from_millis(4));
    }

    browser::close_all();
    for _ in 0..50 {
        do_message_loop_work();
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = std::fs::remove_file(&port_file);
    shutdown();
    #[cfg(target_os = "macos")]
    if let Some(ram) = ram {
        ram.detach(&config.frames);
    }
    0.into()
}

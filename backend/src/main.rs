//! ocypusd: sensor sampler and Ocypus iota A40 display driver for the
//! Ocypus Digital Omarchy bar plugin.
//!
//! The daemon reads Linux sensors once a second, sends the selected
//! temperature to the cooler's round LCD, and serves the widget over a Unix
//! socket with newline-delimited JSON. It never needs root; accessing the
//! cooler's hidraw node only requires the udev rule shipped in scripts/udev.

mod config;
mod hid;
mod sensors;

use config::{Config, APP_DIR_NAME};
use hid::{A40, CoolerInfo};
use serde::Serialize;
use sensors::{Collector, CpuInfo, DiskInfo, GpuInfo, MemoryInfo, SensorItem, Snapshot};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Hard limits on the local IPC server. They keep a misbehaving local client
/// from tying up daemon threads, growing memory without bound, or blocking the
/// once-per-second sensor and cooler-display loop.
const MAX_CLIENTS: usize = 16;
const MAX_LINE_BYTES: usize = 4096;
const CLIENT_QUEUE_LINES: usize = 16;
const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn request_stop(_signal: i32) {
    STOP.store(true, Ordering::SeqCst);
}

/// SIGTERM/SIGINT only flip a flag so the main loop can remove the socket and
/// exit 0. Only async-signal-safe atomic store happens in the handler.
fn install_signal_handlers() {
    unsafe extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;
    let handler = request_stop as extern "C" fn(i32) as usize;
    unsafe {
        signal(SIGINT, handler);
        signal(SIGTERM, handler);
    }
}

struct Shared {
    config: Config,
    snapshot: Snapshot,
    cooler: CoolerInfo,
}

#[derive(Serialize, Clone)]
struct StateMsg {
    #[serde(rename = "type")]
    msg_type: &'static str,
    version: &'static str,
    unit: String,
    target: String,
    cpu_sensor: Option<String>,
    gpu_sensor: Option<String>,
    cpu_sensor_active: Option<String>,
    gpu_sensor_active: Option<String>,
    display_temp_c: Option<f64>,
    display_temp_value: Option<u16>,
    display_unit: String,
    cpu: CpuInfo,
    gpu: GpuInfo,
    memory: Option<MemoryInfo>,
    disks: Vec<DiskInfo>,
    cooler: CoolerInfo,
    timestamp_ms: u128,
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn pick_temp(sensors: &[SensorItem], override_name: &Option<String>, fallback: Option<f64>) -> (Option<f64>, Option<String>) {
    if let Some(name) = override_name {
        if let Some(item) = sensors.iter().find(|s| s.name.eq_ignore_ascii_case(name)) {
            return (Some(item.temp_c), Some(item.name.clone()));
        }
    }
    let active = sensors.first().map(|s| s.name.clone());
    (fallback, active)
}

fn build_state(shared: &Shared) -> StateMsg {
    let cfg = &shared.config;
    let snap = &shared.snapshot;

    let (cpu_temp, cpu_active) = pick_temp(&snap.cpu.sensors, &cfg.cpu_sensor, snap.cpu.temp_c);
    let (gpu_temp, gpu_active) = pick_temp(&snap.gpu.sensors, &cfg.gpu_sensor, snap.gpu.temp_c);

    let display_temp_c = if cfg.target == "gpu" { gpu_temp } else { cpu_temp };
    let display_temp_value = display_temp_c.map(|t| hid::display_integer(t, &cfg.unit));

    StateMsg {
        msg_type: "state",
        version: VERSION,
        unit: cfg.unit.clone(),
        target: cfg.target.clone(),
        cpu_sensor: cfg.cpu_sensor.clone(),
        gpu_sensor: cfg.gpu_sensor.clone(),
        cpu_sensor_active: cpu_active,
        gpu_sensor_active: gpu_active,
        display_temp_c,
        display_temp_value,
        display_unit: cfg.unit_symbol().to_string(),
        cpu: snap.cpu.clone(),
        gpu: snap.gpu.clone(),
        memory: snap.memory.clone(),
        disks: snap.disks.clone(),
        cooler: shared.cooler.clone(),
        timestamp_ms: now_ms(),
    }
}

#[derive(Clone)]
struct ClientHandle {
    tx: SyncSender<String>,
    stream: Arc<UnixStream>,
}

fn drop_client(clients: &Arc<Mutex<HashMap<u64, ClientHandle>>>, id: u64) {
    let handle = clients.lock().unwrap().remove(&id);
    if let Some(handle) = handle {
        let _ = handle.stream.shutdown(Shutdown::Both);
    }
}

/// Result of reading one newline-terminated command with a hard byte cap.
enum LineRead {
    Line(String),
    TooLong,
    Eof,
}

/// Read one line without ever buffering more than `max` bytes. Lines that
/// exceed the cap return `TooLong` immediately instead of growing memory; the
/// daemon then closes that connection.
fn read_line_bounded<R: BufRead>(reader: &mut R, out: &mut Vec<u8>, max: usize) -> std::io::Result<LineRead> {
    out.clear();
    loop {
        let available = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if available.is_empty() {
            if out.is_empty() {
                return Ok(LineRead::Eof);
            }
            return Ok(LineRead::Line(String::from_utf8_lossy(out).into_owned()));
        }
        let (chunk_len, found_newline) = match available.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos, true),
            None => (available.len(), false),
        };
        if out.len() + chunk_len > max {
            reader.consume(chunk_len + usize::from(found_newline));
            return Ok(LineRead::TooLong);
        }
        out.extend_from_slice(&available[..chunk_len]);
        reader.consume(chunk_len + usize::from(found_newline));
        if found_newline {
            while out.last() == Some(&b'\r') {
                out.pop();
            }
            return Ok(LineRead::Line(String::from_utf8_lossy(out).into_owned()));
        }
    }
}

fn broadcast(clients: &Arc<Mutex<HashMap<u64, ClientHandle>>>, shared: &Arc<Mutex<Shared>>) {
    let line = {
        let guard = shared.lock().unwrap();
        match serde_json::to_string(&build_state(&guard)) {
            Ok(json) => json + "\n",
            Err(_) => return,
        }
    };
    let mut guard = clients.lock().unwrap();
    let mut dead: Vec<Arc<UnixStream>> = Vec::new();
    // try_send never blocks: a client whose bounded queue is full is treated
    // as stalled and dropped rather than slowing the main loop.
    guard.retain(|_, client| match client.tx.try_send(line.clone()) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
            dead.push(Arc::clone(&client.stream));
            false
        }
    });
    drop(guard);
    for stream in dead {
        let _ = stream.shutdown(Shutdown::Both);
    }
}

fn send_direct(client: &ClientHandle, value: serde_json::Value) -> bool {
    match serde_json::to_string(&value) {
        Ok(line) => client.tx.try_send(line + "\n").is_ok(),
        Err(_) => true,
    }
}

fn reply(client: &ClientHandle, value: serde_json::Value) {
    if !send_direct(client, value) {
        // Queue full or writer gone: tear the connection down.
        let _ = client.stream.shutdown(Shutdown::Both);
    }
}

fn handle_command(
    line: &str,
    client: &ClientHandle,
    shared: &Arc<Mutex<Shared>>,
    clients: &Arc<Mutex<HashMap<u64, ClientHandle>>>,
) {
    let value: serde_json::Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(err) => {
            reply(client, serde_json::json!({"type": "error", "message": format!("invalid json: {}", err)}));
            return;
        }
    };
    let cmd = value.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
    let mut changed = false;
    let mut reply_error: Option<String> = None;
    {
        let mut shared = shared.lock().unwrap();
        match cmd {
            "get" => {}
            "ping" => {
                reply(client, serde_json::json!({"type": "pong", "version": VERSION}));
                return;
            }
            "shutdown" => {
                reply(client, serde_json::json!({"type": "ok"}));
                STOP.store(true, Ordering::SeqCst);
                return;
            }
            "set_unit" => {
                let arg = value.get("value").and_then(|v| v.as_str()).unwrap_or("");
                let next = match arg {
                    "celsius" | "C" | "c" => Some("celsius"),
                    "fahrenheit" | "F" | "f" => Some("fahrenheit"),
                    "toggle" => Some(if shared.config.unit == "celsius" { "fahrenheit" } else { "celsius" }),
                    _ => None,
                };
                match next {
                    Some(unit) => {
                        if shared.config.unit != unit {
                            shared.config.unit = unit.to_string();
                            changed = true;
                        }
                    }
                    None => reply_error = Some(format!("unsupported unit '{}'", arg)),
                }
            }
            "set_target" => {
                let arg = value.get("value").and_then(|v| v.as_str()).unwrap_or("");
                let next = match arg {
                    "cpu" => Some("cpu"),
                    "gpu" => Some("gpu"),
                    "toggle" => Some(if shared.config.target == "cpu" { "gpu" } else { "cpu" }),
                    _ => None,
                };
                match next {
                    Some(target) => {
                        if shared.config.target != target {
                            shared.config.target = target.to_string();
                            changed = true;
                        }
                    }
                    None => reply_error = Some(format!("unsupported target '{}'", arg)),
                }
            }
            "set_sensor" => {
                let target = value.get("target").and_then(|v| v.as_str()).unwrap_or("");
                let sensor = value.get("sensor").and_then(|v| v.as_str()).unwrap_or("");
                let cleaned = if sensor.trim().is_empty() { None } else { Some(sensor.trim().to_string()) };
                match target {
                    "cpu" => {
                        if shared.config.cpu_sensor != cleaned {
                            shared.config.cpu_sensor = cleaned;
                            changed = true;
                        }
                    }
                    "gpu" => {
                        if shared.config.gpu_sensor != cleaned {
                            shared.config.gpu_sensor = cleaned;
                            changed = true;
                        }
                    }
                    _ => reply_error = Some(format!("unsupported sensor target '{}'", target)),
                }
            }
            "toggle_unit" => {
                shared.config.unit = if shared.config.unit == "celsius" { "fahrenheit".to_string() } else { "celsius".to_string() };
                changed = true;
            }
            "toggle_target" => {
                shared.config.target = if shared.config.target == "cpu" { "gpu".to_string() } else { "cpu".to_string() };
                changed = true;
            }
            _ => reply_error = Some(format!("unknown command '{}'", cmd)),
        }
        if changed {
            shared.config.sanitize();
            if let Err(err) = shared.config.save() {
                reply_error = Some(err);
            }
        }
        if let Some(err) = &reply_error {
            reply(client, serde_json::json!({"type": "error", "message": err}));
        }
        if cmd == "get" || changed || reply_error.is_none() {
            // Reply directly to this client as well as broadcasting, so even a
            // single connection gets immediate feedback.
            if cmd == "get" {
                if let Ok(json) = serde_json::to_string(&build_state(&shared)) {
                    if client.tx.try_send(json + "\n").is_err() {
                        let _ = client.stream.shutdown(Shutdown::Both);
                    }
                }
            }
        }
    }
    if changed {
        broadcast(clients, shared);
    }
}

struct DaemonPaths {
    socket: PathBuf,
    #[allow(dead_code)]
    config_file: PathBuf,
}

fn run_daemon() -> Result<(), String> {
    let socket = config::socket_path();
    if let Ok(mut existing) = UnixStream::connect(&socket) {
        // An updated helper may be launched while the previous one is still
        // serving (for example after `omarchy plugin update`). Ask it what
        // version it is; replace a different version so the new binary wins.
        let _ = existing.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = existing.set_write_timeout(Some(Duration::from_millis(500)));
        let existing_version = if existing.write_all(b"{\"cmd\":\"ping\"}\n").is_ok() {
            let mut reader = BufReader::new(&mut existing);
            let mut found = None;
            for _ in 0..8 {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) {
                            if value.get("type").and_then(|v| v.as_str()) == Some("pong") {
                                found = value
                                    .get("version")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string);
                                break;
                            }
                        }
                    }
                }
            }
            found
        } else {
            None
        };
        if existing_version.as_deref() == Some(VERSION) {
            eprintln!("[ocypusd] another instance is already serving {}", socket.display());
            return Ok(());
        }
        if let Some(previous) = existing_version {
            let _ = existing.write_all(b"{\"cmd\":\"shutdown\"}\n");
            drop(existing);
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if UnixStream::connect(&socket).is_err() {
                    break;
                }
                if Instant::now() >= deadline {
                    eprintln!(
                        "[ocypusd] older instance v{} is still serving {}; stop it to finish the update",
                        previous,
                        socket.display()
                    );
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(50));
            }
            eprintln!(
                "[ocypusd] replaced older instance v{} on {}",
                previous,
                socket.display()
            );
        } else {
            eprintln!("[ocypusd] another instance is already serving {}", socket.display());
            return Ok(());
        }
    }
    if let Some(parent) = socket.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {}", parent.display(), e))?;
    }
    if socket.exists() {
        let _ = fs::remove_file(&socket);
    }
    let listener = UnixListener::bind(&socket).map_err(|e| format!("bind {}: {}", socket.display(), e))?;
    // Only the owning user may connect, even if the runtime directory is loose.
    let _ = fs::set_permissions(&socket, fs::Permissions::from_mode(0o600));
    let paths = DaemonPaths {
        socket: socket.clone(),
        config_file: config::config_path(),
    };
    eprintln!(
        "[ocypusd] v{} listening on {} (config {})",
        VERSION,
        paths.socket.display(),
        paths.config_file.display()
    );

    let cfg = Config::load();
    let mut collector = Collector::new();
    // Prime the CPU delta so the first published frame has a real load value.
    let _ = collector.collect();
    thread::sleep(Duration::from_millis(200));
    let snapshot = collector.collect();
    let mut a40 = A40::new();
    let shared = Arc::new(Mutex::new(Shared {
        config: cfg,
        snapshot,
        cooler: a40.info(),
    }));
    let clients: Arc<Mutex<HashMap<u64, ClientHandle>>> = Arc::new(Mutex::new(HashMap::new()));
    let next_id = Arc::new(AtomicU64::new(1));

    // Accept loop.
    {
        let shared = Arc::clone(&shared);
        let clients = Arc::clone(&clients);
        let next_id = Arc::clone(&next_id);
        thread::spawn(move || {
            for incoming in listener.incoming() {
                let stream = match incoming {
                    Ok(s) => s,
                    Err(err) => {
                        eprintln!("[ocypusd] accept failed: {}", err);
                        continue;
                    }
                };
                // Cap concurrent clients before allocating any threads or
                // queues. Excess connections are dropped without blocking the
                // accept loop.
                if clients.lock().unwrap().len() >= MAX_CLIENTS {
                    drop(stream);
                    continue;
                }
                if stream.set_write_timeout(Some(CLIENT_WRITE_TIMEOUT)).is_err() {
                    continue;
                }
                let stream = Arc::new(stream);
                let id = next_id.fetch_add(1, Ordering::Relaxed);
                let (tx, rx) = mpsc::sync_channel::<String>(CLIENT_QUEUE_LINES);
                let client = ClientHandle {
                    tx,
                    stream: Arc::clone(&stream),
                };
                {
                    let mut guard = clients.lock().unwrap();
                    if guard.len() >= MAX_CLIENTS {
                        continue;
                    }
                    guard.insert(id, client.clone());
                }

                // Writer thread: bounded queue, write deadline, and shutdown on
                // exit so the reader thread wakes up and the slot is released.
                let writer_stream = Arc::clone(&stream);
                let writer_clients = Arc::clone(&clients);
                let writer = thread::Builder::new()
                    .name(format!("client-{}-tx", id))
                    .spawn(move || {
                        while let Ok(line) = rx.recv() {
                            if writer_stream.as_ref().write_all(line.as_bytes()).is_err() {
                                break;
                            }
                        }
                        let _ = writer_stream.shutdown(Shutdown::Both);
                        drop_client(&writer_clients, id);
                    });
                if writer.is_err() {
                    drop_client(&clients, id);
                    continue;
                }

                // Send the current state immediately on connect.
                let initial_ok = {
                    let guard = shared.lock().unwrap();
                    match serde_json::to_string(&build_state(&guard)) {
                        Ok(json) => client.tx.try_send(json + "\n").is_ok(),
                        Err(_) => true,
                    }
                };
                if !initial_ok {
                    drop_client(&clients, id);
                    continue;
                }

                // Reader thread: hard cap on line length, cleanup on exit.
                let reader_stream = Arc::clone(&stream);
                let reader_clients = Arc::clone(&clients);
                let reader_shared = Arc::clone(&shared);
                let reader_client = client.clone();
                let reader = thread::Builder::new()
                    .name(format!("client-{}-rx", id))
                    .spawn(move || {
                        let mut reader = BufReader::new(reader_stream.as_ref());
                        let mut buf = Vec::new();
                        loop {
                            match read_line_bounded(&mut reader, &mut buf, MAX_LINE_BYTES) {
                                Ok(LineRead::Line(line)) => {
                                    if !line.trim().is_empty() {
                                        handle_command(
                                            &line,
                                            &reader_client,
                                            &reader_shared,
                                            &reader_clients,
                                        );
                                    }
                                }
                                Ok(LineRead::TooLong) => {
                                    eprintln!(
                                        "[ocypusd] closing client {}: command line exceeds {} bytes",
                                        id, MAX_LINE_BYTES
                                    );
                                    break;
                                }
                                Ok(LineRead::Eof) | Err(_) => break,
                            }
                        }
                        let _ = reader_stream.shutdown(Shutdown::Both);
                        drop_client(&reader_clients, id);
                    });
                if reader.is_err() {
                    drop_client(&clients, id);
                }
            }
        });
    }

    // Initial tick: collect, then try the cooler and send the first frame.
    install_signal_handlers();
    let started = Instant::now();
    let mut had_client = false;
    let mut last_client = Instant::now();
    while !STOP.load(Ordering::SeqCst) {
        let (unit, target, cpu_override, gpu_override) = {
            let guard = shared.lock().unwrap();
            (
                guard.config.unit.clone(),
                guard.config.target.clone(),
                guard.config.cpu_sensor.clone(),
                guard.config.gpu_sensor.clone(),
            )
        };
        let snapshot = collector.collect();
        let (cpu_temp, _) = pick_temp(&snapshot.cpu.sensors, &cpu_override, snapshot.cpu.temp_c);
        let (gpu_temp, _) = pick_temp(&snapshot.gpu.sensors, &gpu_override, snapshot.gpu.temp_c);
        let display_temp = if target == "gpu" { gpu_temp } else { cpu_temp };
        a40.tick(display_temp, &unit);
        {
            let mut guard = shared.lock().unwrap();
            guard.snapshot = snapshot;
            guard.cooler = a40.info();
        }
        broadcast(&clients, &shared);

        let count = clients.lock().unwrap().len();
        if count > 0 {
            had_client = true;
            last_client = Instant::now();
        } else if had_client && last_client.elapsed() > Duration::from_secs(120) {
            break;
        } else if !had_client && started.elapsed() > Duration::from_secs(60) {
            break;
        }
        // Sleep one tick in short slices so SIGTERM is honoured promptly.
        for _ in 0..20 {
            if STOP.load(Ordering::SeqCst) {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    let _ = fs::remove_file(&socket);
    eprintln!("[ocypusd] stopped");
    Ok(())
}

fn run_once() -> Result<(), String> {
    let mut collector = Collector::new();
    let first = collector.collect();
    thread::sleep(Duration::from_millis(250));
    let snapshot = collector.collect();
    let _ = first;
    let cooler = A40::probe();
    let out = serde_json::json!({
        "version": VERSION,
        "config": Config::load(),
        "socket": config::socket_path(),
        "cooler": cooler,
        "snapshot": snapshot,
    });
    println!("{}", serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?);
    Ok(())
}

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_default();
    let result = match arg.as_str() {
        "--version" | "-V" => {
            println!("ocypusd {}", VERSION);
            Ok(())
        }
        "--once" => run_once(),
        "--help" | "-h" => {
            println!("Usage: ocypusd [--once] [--version] [--help]");
            println!("  (no arguments)  run the sensor + cooler daemon");
            println!("  --once          print one sensor/HID snapshot as JSON and exit");
            Ok(())
        }
        _ => run_daemon(),
    };
    if let Err(err) = result {
        eprintln!("[ocypusd] error: {}", err);
        std::process::exit(1);
    }
}

#[allow(dead_code)]
fn app_dir_name() -> &'static str {
    APP_DIR_NAME
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn read_all(input: &[u8], max: usize) -> (Vec<String>, usize) {
        let mut reader = BufReader::new(Cursor::new(input));
        let mut buf = Vec::new();
        let mut lines = Vec::new();
        let mut too_long = 0;
        loop {
            match read_line_bounded(&mut reader, &mut buf, max).unwrap() {
                LineRead::Line(line) => lines.push(line),
                LineRead::TooLong => too_long += 1,
                LineRead::Eof => break,
            }
        }
        (lines, too_long)
    }

    #[test]
    fn bounded_reader_splits_lines_and_strips_cr() {
        let (lines, too_long) = read_all(b"{\"cmd\":\"ping\"}\r\n\n{\"cmd\":\"get\"}", 64);
        assert_eq!(
            lines,
            vec![
                "{\"cmd\":\"ping\"}".to_string(),
                String::new(),
                "{\"cmd\":\"get\"}".to_string(),
            ]
        );
        assert_eq!(too_long, 0);
    }

    #[test]
    fn bounded_reader_accepts_line_at_exact_limit() {
        let mut input = vec![b'x'; 16];
        input.push(b'\n');
        let (lines, too_long) = read_all(&input, 16);
        assert_eq!(too_long, 0);
        assert_eq!(lines, vec!["x".repeat(16)]);
    }

    #[test]
    fn bounded_reader_rejects_oversized_line_without_losing_next_line() {
        let mut input = vec![b'a'; 32];
        input.push(b'\n');
        input.extend_from_slice(b"{\"cmd\":\"ping\"}\n");
        let (lines, too_long) = read_all(&input, 16);
        assert_eq!(too_long, 1);
        assert_eq!(lines, vec!["{\"cmd\":\"ping\"}".to_string()]);
    }

    #[test]
    fn bounded_reader_rejects_endless_line() {
        // A client that never sends a newline must hit the cap, not grow memory.
        let input = vec![b'a'; 10_000];
        let (lines, too_long) = read_all(&input, 16);
        assert!(lines.is_empty());
        assert!(too_long > 0);
    }
}

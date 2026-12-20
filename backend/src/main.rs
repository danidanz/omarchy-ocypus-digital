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
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const VERSION: &str = env!("CARGO_PKG_VERSION");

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

fn broadcast(clients: &Arc<Mutex<HashMap<u64, mpsc::Sender<String>>>>, shared: &Arc<Mutex<Shared>>) {
    let line = {
        let guard = shared.lock().unwrap();
        match serde_json::to_string(&build_state(&guard)) {
            Ok(json) => json + "\n",
            Err(_) => return,
        }
    };
    let mut guard = clients.lock().unwrap();
    let mut dead = Vec::new();
    for (id, tx) in guard.iter() {
        if tx.send(line.clone()).is_err() {
            dead.push(*id);
        }
    }
    for id in dead {
        guard.remove(&id);
    }
}

fn send_direct(tx: &mpsc::Sender<String>, value: serde_json::Value) {
    if let Ok(line) = serde_json::to_string(&value) {
        let _ = tx.send(line + "\n");
    }
}

fn handle_command(
    line: &str,
    tx: &mpsc::Sender<String>,
    shared: &Arc<Mutex<Shared>>,
    clients: &Arc<Mutex<HashMap<u64, mpsc::Sender<String>>>>,
) {
    let value: serde_json::Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(err) => {
            send_direct(tx, serde_json::json!({"type": "error", "message": format!("invalid json: {}", err)}));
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
                send_direct(tx, serde_json::json!({"type": "pong", "version": VERSION}));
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
            send_direct(tx, serde_json::json!({"type": "error", "message": err}));
        }
        if cmd == "get" || changed || reply_error.is_none() {
            // Reply directly to this client as well as broadcasting, so even a
            // single connection gets immediate feedback.
            if cmd == "get" {
                if let Ok(json) = serde_json::to_string(&build_state(&shared)) {
                    let _ = tx.send(json + "\n");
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
        let _ = existing.write_all(b"{\"cmd\":\"ping\"}\n");
        eprintln!("[ocypusd] another instance is already serving {}", socket.display());
        return Ok(());
    }
    if let Some(parent) = socket.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {}", parent.display(), e))?;
    }
    if socket.exists() {
        let _ = fs::remove_file(&socket);
    }
    let listener = UnixListener::bind(&socket).map_err(|e| format!("bind {}: {}", socket.display(), e))?;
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
    let clients: Arc<Mutex<HashMap<u64, mpsc::Sender<String>>>> = Arc::new(Mutex::new(HashMap::new()));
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
                let id = next_id.fetch_add(1, Ordering::Relaxed);
                let (tx, rx) = mpsc::channel::<String>();
                {
                    let mut guard = clients.lock().unwrap();
                    guard.insert(id, tx.clone());
                }
                let writer_stream = match stream.try_clone() {
                    Ok(s) => s,
                    Err(_) => {
                        clients.lock().unwrap().remove(&id);
                        continue;
                    }
                };
                let writer_clients = Arc::clone(&clients);
                thread::spawn(move || {
                    let mut writer = writer_stream;
                    for line in rx {
                        if writer.write_all(line.as_bytes()).is_err() {
                            break;
                        }
                    }
                    let _ = writer_clients.lock().unwrap().remove(&id);
                });
                // Send the current state immediately on connect.
                {
                    let guard = shared.lock().unwrap();
                    if let Ok(json) = serde_json::to_string(&build_state(&guard)) {
                        let _ = tx.send(json + "\n");
                    }
                }
                let shared = Arc::clone(&shared);
                let clients = Arc::clone(&clients);
                thread::spawn(move || {
                    let reader = BufReader::new(stream);
                    for line in reader.lines() {
                        match line {
                            Ok(l) if !l.trim().is_empty() => handle_command(&l, &tx, &shared, &clients),
                            Ok(_) => {}
                            Err(_) => break,
                        }
                    }
                    clients.lock().unwrap().remove(&id);
                });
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

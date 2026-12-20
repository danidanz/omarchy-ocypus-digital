//! Linux sensor collection from /proc and /sys.
//!
//! Mirrors the sources the Electron port used: k10temp/coretemp style hwmon
//! chips for CPU, amdgpu/nouveau hwmon plus DRM nodes for GPU, /proc/meminfo
//! for memory and nvme/drivetemp hwmon for disk temperature.

use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Serialize, Clone, Debug)]
pub struct SensorItem {
    pub name: String,
    pub temp_c: f64,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct CpuInfo {
    pub model: String,
    pub temp_c: Option<f64>,
    pub load_pct: f64,
    pub freq_mhz: Option<f64>,
    pub sensors: Vec<SensorItem>,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct GpuInfo {
    pub model: Option<String>,
    pub temp_c: Option<f64>,
    pub load_pct: Option<f64>,
    pub freq_mhz: Option<f64>,
    pub sensors: Vec<SensorItem>,
}

#[derive(Serialize, Clone, Debug)]
pub struct MemoryInfo {
    pub total_gb: f64,
    pub used_pct: f64,
}

#[derive(Serialize, Clone, Debug)]
pub struct DiskInfo {
    pub name: String,
    pub dev: String,
    pub temp_c: Option<f64>,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Snapshot {
    pub cpu: CpuInfo,
    pub gpu: GpuInfo,
    pub memory: Option<MemoryInfo>,
    pub disks: Vec<DiskInfo>,
}

#[derive(Debug)]
struct Hwmon {
    chip: String,
    dir: PathBuf,
    temps: Vec<(String, f64)>,
}

fn read_trim(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_num(path: &Path) -> Option<f64> {
    read_trim(path).and_then(|s| s.parse::<f64>().ok())
}

pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn scan_hwmon() -> Vec<Hwmon> {
    let mut out = Vec::new();
    let entries = match fs::read_dir("/sys/class/hwmon") {
        Ok(e) => e,
        Err(_) => return out,
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        let chip = read_trim(&dir.join("name")).unwrap_or_else(|| entry.file_name().to_string_lossy().to_string());
        let mut temps = Vec::new();
        if let Ok(files) = fs::read_dir(&dir) {
            for f in files.flatten() {
                let fname = f.file_name().to_string_lossy().to_string();
                let Some(idx) = fname
                    .strip_prefix("temp")
                    .and_then(|s| s.strip_suffix("_input"))
                else {
                    continue;
                };
                let Some(raw) = read_num(&f.path()) else { continue };
                let label = read_trim(&dir.join(format!("temp{}_label", idx)))
                    .unwrap_or_else(|| format!("temp{}", idx));
                temps.push((label, raw / 1000.0));
            }
        }
        temps.sort_by(|a, b| a.0.cmp(&b.0));
        out.push(Hwmon { chip, dir, temps });
    }
    out
}

fn is_cpu_chip(chip: &str) -> bool {
    let c = chip.to_lowercase();
    ["k10temp", "zenpower", "coretemp", "cpu_thermal", "soc_thermal", "cpu"]
        .iter()
        .any(|needle| c.contains(needle))
}

fn is_gpu_chip(chip: &str) -> bool {
    let c = chip.to_lowercase();
    ["amdgpu", "nouveau", "radeon"]
        .iter()
        .any(|needle| c.contains(needle))
}

fn cpu_temp_rank(label: &str) -> u8 {
    let l = label.to_lowercase();
    if l.contains("tctl") || l.contains("tdie") || l.contains("package") || l.contains("physical id") {
        0
    } else if l.contains("core") {
        1
    } else {
        2
    }
}

fn gpu_temp_rank(label: &str) -> u8 {
    let l = label.to_lowercase();
    if l.contains("edge") {
        0
    } else if l.contains("junction") || l.contains("hotspot") {
        2
    } else {
        1
    }
}

fn read_cpu_model() -> String {
    fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix("model name").map(|rest| {
                    rest.trim_start_matches(|c| c == ':' || c == ' ' || c == '\t')
                        .trim()
                        .to_string()
                })
            })
        })
        .unwrap_or_default()
}

fn read_cpu_freq_mhz() -> Option<f64> {
    if let Some(khz) = read_num(Path::new("/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq")) {
        if khz > 0.0 {
            return Some((khz / 1000.0).round());
        }
    }
    let text = fs::read_to_string("/proc/cpuinfo").ok()?;
    text.lines().find_map(|line| {
        line.strip_prefix("cpu MHz")
            .and_then(|rest| rest.trim_start_matches(|c| c == ':' || c == ' ').trim().parse::<f64>().ok())
    })
}

/// Returns (idle, total) jiffies from the aggregate cpu line in /proc/stat.
fn read_cpu_times() -> Option<(f64, f64)> {
    let text = fs::read_to_string("/proc/stat").ok()?;
    let line = text.lines().next()?;
    if !line.starts_with("cpu ") {
        return None;
    }
    let parts: Vec<f64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .filter_map(|p| p.parse::<f64>().ok())
        .collect();
    if parts.len() < 4 {
        return None;
    }
    let idle = parts[3] + parts.get(4).copied().unwrap_or(0.0);
    let total: f64 = parts.iter().sum();
    Some((idle, total))
}

fn collect_cpu(hw: &[Hwmon], load_pct: f64) -> CpuInfo {
    let mut sensors = Vec::new();
    for h in hw.iter().filter(|h| is_cpu_chip(&h.chip)) {
        for (label, celsius) in &h.temps {
            sensors.push(SensorItem {
                name: label.clone(),
                temp_c: round1(*celsius),
                // keep the preference ranking in the name order below
            });
            let _ = cpu_temp_rank(label);
        }
    }
    sensors.sort_by_key(|s| cpu_temp_rank(&s.name));
    CpuInfo {
        model: read_cpu_model(),
        temp_c: sensors.first().map(|s| s.temp_c),
        load_pct: round1(load_pct.clamp(0.0, 100.0)),
        freq_mhz: read_cpu_freq_mhz().map(|f| f.round()),
        sensors,
    }
}

fn lspci_name(slot: &str) -> Option<String> {
    let out = Command::new("lspci").args(["-m", "-s", slot]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in text.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ' ' if !in_quotes => {
                if !current.is_empty() {
                    fields.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        fields.push(current);
    }
    if fields.len() >= 4 {
        Some(format!("{} {}", fields[2], fields[3]).trim().to_string())
    } else if !fields.is_empty() {
        Some(fields.join(" "))
    } else {
        None
    }
}

fn discover_first_gpu() -> Option<(String, String)> {
    let entries = fs::read_dir("/sys/class/drm").ok()?;
    let mut cards: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("card") && name[4..].chars().all(|c| c.is_ascii_digit()) && !name[4..].is_empty() {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    cards.sort();
    for card in cards {
        let dev = PathBuf::from("/sys/class/drm").join(&card).join("device");
        let uevent = fs::read_to_string(dev.join("uevent")).unwrap_or_default();
        let mut driver = String::new();
        let mut pci_id = String::new();
        let mut slot = String::new();
        for line in uevent.lines() {
            if let Some((k, v)) = line.split_once('=') {
                match k {
                    "DRIVER" => driver = v.to_string(),
                    "PCI_ID" => pci_id = v.to_string(),
                    "PCI_SLOT_NAME" => slot = v.trim_start_matches("0000:").to_string(),
                    _ => {}
                }
            }
        }
        let name = lspci_name(&slot)
            .or_else(|| {
                if pci_id.is_empty() {
                    None
                } else {
                    Some(format!("GPU {}", pci_id))
                }
            })
            .unwrap_or_else(|| {
                if driver.is_empty() {
                    "GPU".to_string()
                } else {
                    format!("GPU ({})", driver)
                }
            });
        return Some((card, name));
    }
    None
}

fn gpu_sclk_mhz(card: &str) -> Option<f64> {
    let text = fs::read_to_string(format!("/sys/class/drm/{}/device/pp_dpm_sclk", card)).ok()?;
    for line in text.lines() {
        if line.contains('*') {
            let lower = line.to_lowercase();
            if let Some(pos) = lower.find("mhz") {
                let num: String = line[..pos]
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                if let Ok(v) = num.parse::<f64>() {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// Parse one `--format=csv,noheader,nounits` line from nvidia-smi:
/// `name, temperature.gpu, utilization.gpu, clocks.gr`. Fields can be
/// `[N/A]` or `[Not Supported]`, which become `None`.
fn parse_nvidia_smi_line(line: &str) -> Option<(String, Option<f64>, Option<f64>, Option<f64>)> {
    let fields: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
    if fields.len() < 4 || fields[0].is_empty() {
        return None;
    }
    let num = |s: &str| s.parse::<f64>().ok().filter(|v| v.is_finite());
    Some((
        fields[0].to_string(),
        num(fields[1]),
        num(fields[2]),
        num(fields[3]),
    ))
}

fn query_nvidia_smi() -> Option<(String, Option<f64>, Option<f64>, Option<f64>)> {
    let out = Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,temperature.gpu,utilization.gpu,clocks.gr",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_nvidia_smi_line(text.lines().next()?.trim())
}

fn collect_gpu(hw: &[Hwmon], nvidia: &mut NvidiaState) -> GpuInfo {
    let card = discover_first_gpu();
    let mut sensors = Vec::new();
    for h in hw.iter().filter(|h| is_gpu_chip(&h.chip)) {
        for (label, celsius) in &h.temps {
            sensors.push(SensorItem {
                name: label.clone(),
                temp_c: round1(*celsius),
            });
        }
    }
    sensors.sort_by_key(|s| gpu_temp_rank(&s.name));
    // Keep the sort stable for equal ranks (edge, then mem, then junction).
    sensors.dedup_by(|a, b| a.name == b.name);

    let (mut load_pct, mut freq_mhz) = match &card {
        Some((c, _)) => (
            read_num(Path::new(&format!("/sys/class/drm/{}/device/gpu_busy_percent", c)))
                .map(|v| round1(v.clamp(0.0, 100.0))),
            gpu_sclk_mhz(c),
        ),
        None => (None, None),
    };

    let mut model = card.as_ref().map(|(_, name)| name.clone()).or_else(|| {
        hw.iter()
            .find(|h| is_gpu_chip(&h.chip))
            .map(|h| h.chip.clone())
    });

    // The proprietary NVIDIA driver exposes neither hwmon temperatures nor
    // gpu_busy_percent, so fall back to nvidia-smi when a 0x10de card has no
    // other sensor source. Disabled after the first failure (tool absent).
    let vendor = card
        .as_ref()
        .and_then(|(c, _)| read_trim(Path::new(&format!("/sys/class/drm/{}/device/vendor", c))));
    let is_nvidia = vendor.as_deref() == Some("0x10de")
        || model
            .as_deref()
            .map(|m| m.to_lowercase().contains("nvidia"))
            .unwrap_or(false);
    if is_nvidia && sensors.is_empty() && !nvidia.disabled {
        match query_nvidia_smi() {
            Some((name, temp, util, clock)) => {
                if let Some(t) = temp {
                    sensors.push(SensorItem {
                        name: "GPU".to_string(),
                        temp_c: round1(t),
                    });
                }
                if load_pct.is_none() {
                    load_pct = util.map(|u| round1(u.clamp(0.0, 100.0)));
                }
                if freq_mhz.is_none() {
                    freq_mhz = clock.map(|c| c.round());
                }
                if !name.is_empty() {
                    model = Some(name);
                }
            }
            None => nvidia.disabled = true,
        }
    }

    GpuInfo {
        model,
        temp_c: sensors.first().map(|s| s.temp_c),
        load_pct,
        freq_mhz,
        sensors,
    }
}

fn collect_memory() -> Option<MemoryInfo> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let mut total_kb: Option<f64> = None;
    let mut avail_kb: Option<f64> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest.split_whitespace().next().and_then(|v| v.parse().ok());
        }
    }
    let total_kb = total_kb?;
    let avail_kb = avail_kb?;
    if total_kb <= 0.0 {
        return None;
    }
    Some(MemoryInfo {
        total_gb: round1(total_kb / 1024.0 / 1024.0),
        used_pct: round1((((total_kb - avail_kb) / total_kb) * 100.0).clamp(0.0, 100.0)),
    })
}

fn collect_disks(hw: &[Hwmon]) -> Vec<DiskInfo> {
    let mut names: Vec<String> = match fs::read_dir("/sys/block") {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| {
                !["loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd"]
                    .iter()
                    .any(|p| n.starts_with(p))
            })
            .filter(|n| Path::new(&format!("/sys/block/{}/partition", n)).exists() == false)
            .collect(),
        Err(_) => return Vec::new(),
    };
    names.sort();

    let mut out = Vec::new();
    for dev in names {
        let model = read_trim(Path::new(&format!("/sys/block/{}/device/model", dev)))
            .or_else(|| read_trim(Path::new(&format!("/sys/block/{}/device/name", dev))))
            .unwrap_or_else(|| dev.clone());
        let mut temp = None;
        if dev.starts_with("nvme") {
            let ctrl = dev.split('n').next().unwrap_or("").to_string();
            for h in hw.iter().filter(|h| h.chip == "nvme") {
                if let Ok(target) = fs::canonicalize(h.dir.join("device")) {
                    let t = target.to_string_lossy();
                    if t.contains(&format!("/{}/", ctrl)) || t.ends_with(&format!("/{}", ctrl)) {
                        if let Some((_, v)) = h.temps.first() {
                            temp = Some(*v);
                            break;
                        }
                    }
                }
            }
        }
        if temp.is_none() {
            if let Some(h) = hw
                .iter()
                .find(|h| h.chip == "nvme" || h.chip.contains("drivetemp") || h.chip.contains("sata"))
            {
                temp = h.temps.first().map(|(_, v)| *v);
            }
        }
        out.push(DiskInfo {
            name: model,
            dev,
            temp_c: temp.map(round1),
        });
    }
    out
}

#[derive(Default)]
struct NvidiaState {
    disabled: bool,
}

pub struct Collector {
    prev_cpu: Option<(f64, f64)>,
    nvidia: NvidiaState,
}

impl Collector {
    pub fn new() -> Self {
        Collector {
            prev_cpu: read_cpu_times(),
            nvidia: NvidiaState::default(),
        }
    }

    pub fn collect(&mut self) -> Snapshot {
        let hw = scan_hwmon();
        let cur = read_cpu_times();
        let load = match (self.prev_cpu, cur) {
            (Some((prev_idle, prev_total)), Some((idle, total))) => {
                let dt = total - prev_total;
                let di = idle - prev_idle;
                if dt > 0.0 {
                    (1.0 - di / dt) * 100.0
                } else {
                    0.0
                }
            }
            _ => 0.0,
        };
        if cur.is_some() {
            self.prev_cpu = cur;
        }
        Snapshot {
            cpu: collect_cpu(&hw, load),
            gpu: collect_gpu(&hw, &mut self.nvidia),
            memory: collect_memory(),
            disks: collect_disks(&hw),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_load_from_times() {
        let prev = (100.0, 200.0);
        let cur = (120.0, 300.0);
        let idle = cur.0 - prev.0;
        let total = cur.1 - prev.1;
        assert_eq!(((1.0 - idle / total) * 100.0), 80.0);
    }

    #[test]
    fn round_one_decimal() {
        assert_eq!(round1(65.125), 65.1);
        assert_eq!(round1(47.85), 47.9);
    }

    #[test]
    fn nvidia_smi_line_parsing() {
        let parsed = parse_nvidia_smi_line("NVIDIA GeForce RTX 4060, 46, 17, 2100").unwrap();
        assert_eq!(parsed.0, "NVIDIA GeForce RTX 4060");
        assert_eq!(parsed.1, Some(46.0));
        assert_eq!(parsed.2, Some(17.0));
        assert_eq!(parsed.3, Some(2100.0));

        let partial = parse_nvidia_smi_line("NVIDIA GeForce RTX 4060, 46, [N/A], [Not Supported]").unwrap();
        assert_eq!(partial.1, Some(46.0));
        assert_eq!(partial.2, None);
        assert_eq!(partial.3, None);

        assert!(parse_nvidia_smi_line("").is_none());
        assert!(parse_nvidia_smi_line("garbage").is_none());
    }
}

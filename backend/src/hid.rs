//! Ocypus iota A40 cooler display over hidraw.
//!
//! The A40's display controller presents itself as a composite USB HID device
//! with the SEMICO keyboard IDs 1A2C:434D. The interface the vendor app talks
//! to has usage page 0xFF01 (65281). Every second the display expects one
//! YCC temperature frame:
//!
//!   07 FF FF  <hundreds> <tens> <ones>
//!
//! where the last three bytes are the decimal digits of the integer
//! temperature (Celsius or Fahrenheit). That matches the vendor's
//! `splitTempBCD()` output and the captured frames 07ffff000301 (31 C) and
//! 07ffff000807 (87 F). The report descriptor declares report ID 7 with a
//! 63-byte payload, so the frame is padded with zeros to the full 64-byte
//! report instead of sending a short control transfer.

use hidapi::HidApi;
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const VENDOR_ID: u16 = 0x1A2C;
pub const PRODUCT_ID: u16 = 0x434D;
pub const USAGE_PAGE: u16 = 0xFF01;
pub const REPORT_LEN: usize = 64;
pub const RECONNECT_INTERVAL: Duration = Duration::from_secs(2);
const RESET_COOLDOWN: Duration = Duration::from_secs(15);
const USBDEVFS_RESET: libc::c_ulong = 0x5514;

#[derive(Serialize, Clone, Debug)]
pub struct CoolerInfo {
    pub connected: bool,
    pub path: Option<String>,
    pub usage_page: Option<u16>,
    pub error: Option<String>,
    pub writes: u64,
    pub last_frame: Option<String>,
    pub last_sent_temp_c: Option<f64>,
}

impl Default for CoolerInfo {
    fn default() -> Self {
        CoolerInfo {
            connected: false,
            path: None,
            usage_page: None,
            error: None,
            writes: 0,
            last_frame: None,
            last_sent_temp_c: None,
        }
    }
}

/// Convert Celsius to the integer shown on the cooler the same way the vendor
/// app does: Fahrenheit uses (9/5)C + 32 and floors; both are clamped to the
/// three BCD digits the display accepts (0..999).
pub fn display_integer(temp_c: f64, unit: &str) -> u16 {
    let value = if unit == "fahrenheit" {
        (9.0 / 5.0) * temp_c + 32.0
    } else {
        temp_c
    };
    value.clamp(0.0, 999.0).floor() as u16
}

/// Split the displayed temperature into BCD digits: hundreds, tens, ones.
pub fn split_temp_bcd(value: u16) -> [u8; 3] {
    [(value / 100) as u8, ((value / 10) % 10) as u8, (value % 10) as u8]
}

/// Build the 6-byte YCC frame for a temperature reading.
pub fn encode_frame(temp_c: f64, unit: &str) -> [u8; 6] {
    let digits = split_temp_bcd(display_integer(temp_c, unit));
    [0x07, 0xff, 0xff, digits[0], digits[1], digits[2]]
}

/// Pad the frame to the 64-byte HID report (report ID + 63-byte payload)
/// declared by the cooler's report descriptor.
pub fn encode_report(temp_c: f64, unit: &str) -> [u8; REPORT_LEN] {
    let mut report = [0u8; REPORT_LEN];
    report[..6].copy_from_slice(&encode_frame(temp_c, unit));
    report
}

pub fn frame_hex(frame: &[u8; 6]) -> String {
    frame.iter().map(|b| format!("{:02x}", b)).collect()
}

fn usb_device_node(bus: u16, dev: u16) -> PathBuf {
    PathBuf::from(format!("/dev/bus/usb/{:03}/{:03}", bus, dev))
}

/// Find the usbfs node for the USB device behind a hidraw node using sysfs.
fn usb_node_for_hidraw(hidraw_path: &str) -> Result<PathBuf, String> {
    let name = Path::new(hidraw_path)
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| format!("invalid hidraw path {}", hidraw_path))?;
    let mut dir = fs::canonicalize(format!("/sys/class/hidraw/{}/device", name))
        .map_err(|err| format!("sysfs lookup for {}: {}", hidraw_path, err))?;
    for _ in 0..8 {
        let bus = fs::read_to_string(dir.join("busnum")).ok();
        let dev = fs::read_to_string(dir.join("devnum")).ok();
        if let (Some(bus), Some(dev)) = (bus, dev) {
            if let (Ok(bus), Ok(dev)) = (bus.trim().parse::<u16>(), dev.trim().parse::<u16>()) {
                return Ok(usb_device_node(bus, dev));
            }
        }
        if !dir.pop() {
            break;
        }
    }
    Err(format!("USB device not found for {}", hidraw_path))
}

/// Ask the kernel to reset the cooler's USB device. This clears a stalled
/// control endpoint and re-enumerates the device without needing a reboot or
/// root; write access to /dev/bus/usb/BBB/DDD comes from the udev rule.
fn reset_usb_device(hidraw_path: &str) -> Result<(), String> {
    let node = usb_node_for_hidraw(hidraw_path)?;
    let file = OpenOptions::new()
        .write(true)
        .open(&node)
        .map_err(|err| format!("open {}: {}", node.display(), err))?;
    let ret = unsafe { libc::ioctl(file.as_raw_fd(), USBDEVFS_RESET, 0) };
    if ret == 0 {
        Ok(())
    } else {
        Err(format!("reset {}: {}", node.display(), std::io::Error::last_os_error()))
    }
}

struct DeviceHandle {
    file: File,
    path: String,
}

pub struct A40 {
    handle: Option<DeviceHandle>,
    last_attempt: Option<Instant>,
    last_reset: Option<Instant>,
    info: CoolerInfo,
}

impl A40 {
    pub fn new() -> Self {
        A40 {
            handle: None,
            last_attempt: None,
            last_reset: None,
            info: CoolerInfo::default(),
        }
    }

    fn reset_due(&self) -> bool {
        self.last_reset
            .map(|at| at.elapsed() >= RESET_COOLDOWN)
            .unwrap_or(true)
    }

    fn mark_disconnected(&mut self, error: Option<String>) {
        self.handle = None;
        self.info.connected = false;
        self.info.error = error;
    }

    fn try_connect(&mut self) {
        self.last_attempt = Some(Instant::now());
        let api = match HidApi::new() {
            Ok(api) => api,
            Err(err) => {
                self.info.error = Some(format!("hidapi init failed: {}", err));
                return;
            }
        };
        // Only talk to the vendor display interface (usage page 0xFF01). Other
        // interfaces on the composite device are keyboard/consumer HID and
        // must never receive our temperature frames.
        let mut chosen: Option<(String, Option<u16>)> = None;
        for dev in api.device_list() {
            if dev.vendor_id() != VENDOR_ID || dev.product_id() != PRODUCT_ID {
                continue;
            }
            if dev.usage_page() == USAGE_PAGE {
                chosen = Some((
                    dev.path().to_string_lossy().to_string(),
                    Some(dev.usage_page()),
                ));
                break;
            }
        }
        let Some((path, usage_page)) = chosen else {
            self.info.connected = false;
            self.info.path = None;
            self.info.usage_page = None;
            self.info.error = None;
            self.handle = None;
            return;
        };
        match OpenOptions::new().write(true).open(&path) {
            Ok(file) => {
                self.handle = Some(DeviceHandle {
                    file,
                    path: path.clone(),
                });
                self.info.connected = true;
                self.info.path = Some(path);
                self.info.usage_page = usage_page;
                self.info.error = None;
                self.info.writes = 0;
                eprintln!("[ocypusd] cooler connected on {} (usagePage={:?})", self.info.path.as_deref().unwrap_or("?"), self.info.usage_page);
            }
            Err(err) => {
                let hint = if err.kind() == std::io::ErrorKind::PermissionDenied {
                    format!(
                        "permission denied opening {} (install the udev rule for 1a2c:434d)",
                        path
                    )
                } else {
                    format!("cannot open {}: {}", path, err)
                };
                self.handle = None;
                self.info.connected = false;
                self.info.path = Some(path);
                self.info.usage_page = usage_page;
                self.info.error = Some(hint);
            }
        }
    }

    /// One 1-second tick: (re)connect if needed, then send the current
    /// temperature frame when a cooler is open. A missing reading sends 0,
    /// matching the vendor app's behaviour when no sensor is selected.
    pub fn tick(&mut self, temp_c: Option<f64>, unit: &str) {
        if self.handle.is_none() {
            let due = self
                .last_attempt
                .map(|at| at.elapsed() >= RECONNECT_INTERVAL)
                .unwrap_or(true);
            if due {
                self.try_connect();
            }
        }
        let Some(handle) = self.handle.as_mut() else {
            return;
        };
        let temp = temp_c.unwrap_or(0.0).max(0.0);
        let frame = encode_frame(temp, unit);
        let report = encode_report(temp, unit);
        match handle.file.write_all(&report) {
            Ok(()) => {
                let _ = handle.file.flush();
                self.info.writes += 1;
                self.info.last_frame = Some(frame_hex(&frame));
                self.info.last_sent_temp_c = Some(sensors_round(temp));
                self.info.connected = true;
                self.info.error = None;
            }
            Err(err) => {
                let path = handle.path.clone();
                let mut message = format!("write to {} failed: {}", path, err);
                self.handle = None;
                if err.raw_os_error() == Some(libc::EPIPE) && self.reset_due() {
                    self.last_reset = Some(Instant::now());
                    match reset_usb_device(&path) {
                        Ok(()) => {
                            eprintln!("[ocypusd] {} stalled; reset USB device", path);
                            self.last_attempt = None;
                            message.push_str(" (USB reset attempted)");
                        }
                        Err(reset_err) => {
                            eprintln!("[ocypusd] USB reset failed: {}", reset_err);
                            message.push_str(&format!(
                                "; USB reset failed: {} (update the udev rule and reload it)",
                                reset_err
                            ));
                        }
                    }
                }
                self.mark_disconnected(Some(message));
            }
        }
    }

    pub fn info(&self) -> CoolerInfo {
        self.info.clone()
    }

    /// Probe without sending anything (used by `--once`).
    pub fn probe() -> CoolerInfo {
        let mut a40 = A40::new();
        a40.try_connect();
        a40.info()
    }
}

fn sensors_round(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(temp_c: f64, unit: &str) -> String {
        frame_hex(&encode_frame(temp_c, unit))
    }

    #[test]
    fn vendor_validated_frames() {
        assert_eq!(hex(31.0, "celsius"), "07ffff000301");
        assert_eq!(hex(31.0, "fahrenheit"), "07ffff000807");
        assert_eq!(hex(0.0, "celsius"), "07ffff000000");
    }

    #[test]
    fn floors_and_clamps() {
        assert_eq!(hex(31.9, "celsius"), "07ffff000301");
        assert_eq!(hex(100.0, "celsius"), "07ffff010000");
        assert_eq!(hex(-5.0, "celsius"), "07ffff000000");
        assert_eq!(hex(1500.0, "celsius"), "07ffff090909");
        assert_eq!(hex(37.0, "fahrenheit"), "07ffff000908"); // 37 C = 98.6 F -> 98
    }

    #[test]
    fn bcd_digits() {
        assert_eq!(split_temp_bcd(0), [0, 0, 0]);
        assert_eq!(split_temp_bcd(7), [0, 0, 7]);
        assert_eq!(split_temp_bcd(42), [0, 4, 2]);
        assert_eq!(split_temp_bcd(999), [9, 9, 9]);
    }

    #[test]
    fn report_is_full_descriptor_length() {
        let report = encode_report(31.0, "celsius");
        assert_eq!(report.len(), 64);
        assert_eq!(&report[..6], &[0x07, 0xff, 0xff, 0x00, 0x03, 0x01]);
        assert!(report[6..].iter().all(|byte| *byte == 0));
        assert_eq!(frame_hex(&encode_frame(31.0, "celsius")), "07ffff000301");
    }

    #[test]
    fn usb_paths() {
        assert_eq!(usb_device_node(6, 4), PathBuf::from("/dev/bus/usb/006/004"));
        assert!(usb_node_for_hidraw("/dev/hidraw-does-not-exist").is_err());
    }
}

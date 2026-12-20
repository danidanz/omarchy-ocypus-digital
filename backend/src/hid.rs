//! Ocypus iota A40 cooler display over hidraw.
//!
//! The A40's display controller presents itself as a composite USB HID device
//! with the SEMICO keyboard IDs 1A2C:434D. The interface the vendor app talks
//! to has usage page 0xFF01 (65281). Every second the display expects one
//! 6-byte YCC temperature report:
//!
//!   07 FF FF  <hundreds> <tens> <ones>
//!
//! where the last three bytes are the decimal digits of the integer
//! temperature (Celsius or Fahrenheit). That matches the vendor's
//! `splitTempBCD()` output and the captured frames 07ffff000301 (31 C) and
//! 07ffff000807 (87 F).

use hidapi::HidApi;
use serde::Serialize;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::time::{Duration, Instant};

pub const VENDOR_ID: u16 = 0x1A2C;
pub const PRODUCT_ID: u16 = 0x434D;
pub const USAGE_PAGE: u16 = 0xFF01;
pub const RECONNECT_INTERVAL: Duration = Duration::from_secs(2);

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

pub fn frame_hex(frame: &[u8; 6]) -> String {
    frame.iter().map(|b| format!("{:02x}", b)).collect()
}

struct DeviceHandle {
    file: File,
    path: String,
}

pub struct A40 {
    handle: Option<DeviceHandle>,
    last_attempt: Option<Instant>,
    info: CoolerInfo,
}

impl A40 {
    pub fn new() -> Self {
        A40 {
            handle: None,
            last_attempt: None,
            info: CoolerInfo::default(),
        }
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
        match handle.file.write_all(&frame) {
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
                self.mark_disconnected(Some(format!("write to {} failed: {}", path, err)));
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
}

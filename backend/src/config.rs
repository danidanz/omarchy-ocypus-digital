//! Persistent settings for the daemon: temperature unit, display target and
//! optional manual CPU/GPU sensor overrides.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

pub const APP_DIR_NAME: &str = "ocypus-digital-plugin";

fn default_unit() -> String {
    "celsius".to_string()
}

fn default_target() -> String {
    "cpu".to_string()
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    #[serde(default = "default_unit")]
    pub unit: String,
    #[serde(default = "default_target")]
    pub target: String,
    #[serde(default)]
    pub cpu_sensor: Option<String>,
    #[serde(default)]
    pub gpu_sensor: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            unit: default_unit(),
            target: default_target(),
            cpu_sensor: None,
            gpu_sensor: None,
        }
    }
}

impl Config {
    pub fn sanitize(&mut self) {
        if self.unit != "celsius" && self.unit != "fahrenheit" {
            self.unit = default_unit();
        }
        if self.target != "cpu" && self.target != "gpu" {
            self.target = default_target();
        }
        if self.cpu_sensor.as_deref() == Some("") {
            self.cpu_sensor = None;
        }
        if self.gpu_sensor.as_deref() == Some("") {
            self.gpu_sensor = None;
        }
    }

    pub fn unit_symbol(&self) -> &'static str {
        if self.unit == "fahrenheit" {
            "F"
        } else {
            "C"
        }
    }
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join(APP_DIR_NAME);
        }
    }
    home_dir().join(".config").join(APP_DIR_NAME)
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

pub fn socket_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join(APP_DIR_NAME).join("daemon.sock");
        }
    }
    config_dir().join("daemon.sock")
}

impl Config {
    pub fn load() -> Config {
        let mut cfg = fs::read_to_string(config_path())
            .ok()
            .and_then(|text| serde_json::from_str::<Config>(&text).ok())
            .unwrap_or_default();
        cfg.sanitize();
        cfg
    }

    pub fn save(&self) -> Result<(), String> {
        let dir = config_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("create {}: {}", dir.display(), e))?;
        let path = config_path();
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json + "\n").map_err(|e| format!("write {}: {}", tmp.display(), e))?;
        fs::rename(&tmp, &path).map_err(|e| format!("rename {}: {}", path.display(), e))?;
        Ok(())
    }
}

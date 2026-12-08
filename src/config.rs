use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ChannelMode {
    #[default]
    Stereo,
    Left,
    Right,
    Mono,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceSettings {
    pub name: String,
    #[serde(default)]
    pub channel_mode: ChannelMode,
    #[serde(default = "default_volume")]
    pub volume: f32,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub offset_ms: f64,
    #[serde(default = "default_volume")]
    pub mic_gain: f32,
    #[serde(default)]
    pub mic_muted: bool,
}

fn default_volume() -> f32 {
    1.0
}

impl Default for DeviceSettings {
    fn default() -> Self {
        Self {
            name: "无线音响设备".to_string(),
            channel_mode: ChannelMode::Stereo,
            volume: 1.0,
            muted: false,
            offset_ms: 0.0,
            mic_gain: 1.0,
            mic_muted: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_latency_ms")]
    pub global_latency_ms: u32,
    #[serde(default = "default_true")]
    pub follow_system_volume: bool,
    #[serde(default)]
    pub selected_device_id: Option<String>,
    #[serde(default)]
    pub mic_enabled: bool,
    #[serde(default)]
    pub mic_output_device_id: Option<String>,
    #[serde(default = "default_volume")]
    pub mic_master_gain: f32,
    #[serde(default)]
    pub mic_muted: bool,
    #[serde(default)]
    pub devices: HashMap<String, DeviceSettings>,
}

fn default_latency_ms() -> u32 {
    50
}

fn default_true() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            global_latency_ms: default_latency_ms(),
            follow_system_volume: true,
            selected_device_id: None,
            mic_enabled: false,
            mic_output_device_id: None,
            mic_master_gain: 1.0,
            mic_muted: false,
            devices: HashMap::new(),
        }
    }
}

pub fn default_config_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join("lan-speaker-config.json");
        }
    }
    PathBuf::from("lan-speaker-config.json")
}

pub fn load_from_path(path: &Path) -> AppConfig {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<AppConfig>(&raw).unwrap_or_default(),
        Err(_) => AppConfig::default(),
    }
}

pub fn save_to_path(path: &Path, cfg: &AppConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let json = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    fs::write(path, json).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("lan_speaker_cfg_test_{}.json", std::process::id()));

        let mut cfg = AppConfig::default();
        assert!(!cfg.mic_enabled);
        cfg.global_latency_ms = 42;
        cfg.selected_device_id = Some("dev-abc".to_string());
        cfg.mic_enabled = true;
        cfg.mic_output_device_id = Some("mic-out-1".to_string());
        cfg.mic_master_gain = 1.25;
        cfg.devices.insert(
            "phone-1".to_string(),
            DeviceSettings {
                name: "iPhone 左声道".to_string(),
                channel_mode: ChannelMode::Left,
                volume: 0.85,
                muted: false,
                offset_ms: -4.0,
                mic_gain: 1.2,
                mic_muted: true,
            },
        );

        save_to_path(&dir, &cfg).expect("save config");
        let loaded = load_from_path(&dir);
        let _ = fs::remove_file(&dir);

        assert_eq!(loaded.global_latency_ms, 42);
        assert_eq!(loaded.selected_device_id.as_deref(), Some("dev-abc"));
        assert!(loaded.mic_enabled);
        assert_eq!(loaded.mic_output_device_id.as_deref(), Some("mic-out-1"));
        assert!((loaded.mic_master_gain - 1.25).abs() < 1e-6);
        let dev = loaded.devices.get("phone-1").expect("device present");
        assert_eq!(dev.name, "iPhone 左声道");
        assert_eq!(dev.channel_mode, ChannelMode::Left);
        assert!((dev.volume - 0.85).abs() < 1e-6);
        assert!((dev.offset_ms - (-4.0)).abs() < 1e-6);
        assert!((dev.mic_gain - 1.2).abs() < 1e-6);
        assert!(dev.mic_muted);
    }
}

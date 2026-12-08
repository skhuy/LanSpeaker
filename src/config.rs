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
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AudioQuality {
    F32,
    Pcm24,
    #[default]
    Pcm16,
    Adpcm,
}

impl AudioQuality {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::F32 => 0,
            Self::Pcm24 => 1,
            Self::Pcm16 => 2,
            Self::Adpcm => 3,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::F32,
            1 => Self::Pcm24,
            3 => Self::Adpcm,
            _ => Self::Pcm16,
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
    pub audio_quality: AudioQuality,
    #[serde(default)]
    pub selected_device_id: Option<String>,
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
            audio_quality: AudioQuality::default(),
            selected_device_id: None,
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
        cfg.global_latency_ms = 42;
        cfg.selected_device_id = Some("dev-abc".to_string());
        cfg.devices.insert(
            "phone-1".to_string(),
            DeviceSettings {
                name: "iPhone 左声道".to_string(),
                channel_mode: ChannelMode::Left,
                volume: 0.85,
                muted: false,
                offset_ms: -4.0,
            },
        );

        save_to_path(&dir, &cfg).expect("save config");
        let loaded = load_from_path(&dir);
        let _ = fs::remove_file(&dir);

        assert_eq!(loaded.global_latency_ms, 42);
        assert_eq!(loaded.selected_device_id.as_deref(), Some("dev-abc"));
        let dev = loaded.devices.get("phone-1").expect("device present");
        assert_eq!(dev.name, "iPhone 左声道");
        assert_eq!(dev.channel_mode, ChannelMode::Left);
        assert!((dev.volume - 0.85).abs() < 1e-6);
        assert!((dev.offset_ms - (-4.0)).abs() < 1e-6);
    }
}

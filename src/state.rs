use crate::config::{save_to_path, AppConfig, ChannelMode, DeviceSettings};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use tokio::sync::{broadcast, mpsc, watch, RwLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TestToneMode {
    #[default]
    None,
    Left,
    Right,
    #[serde(rename = "sync")]
    SyncClick,
}

impl TestToneMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Left,
            2 => Self::Right,
            3 => Self::SyncClick,
            _ => Self::None,
        }
    }

    pub fn to_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Left => 1,
            Self::Right => 2,
            Self::SyncClick => 3,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

pub struct MicClientBuffer {
    pub samples: VecDeque<f32>,
    pub sample_rate: u32,
    pub last_push: Instant,
    pub peak: f32,
    pub primed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClientView {
    pub id: String,
    pub name: String,
    pub ua: String,
    pub ip: String,
    pub playing: bool,
    pub rtt_ms: f64,
    pub jitter_ms: f64,
    pub buffer_ms: f64,
    pub drift_ms: f64,
    pub underruns: u64,
    pub output_latency_ms: f64,
    pub channel_mode: ChannelMode,
    pub volume: f32,
    pub muted: bool,
    pub offset_ms: f64,
    pub mic_active: bool,
    pub mic_gain: f32,
    pub mic_muted: bool,
    pub mic_peak: f32,
}

pub struct ClientSession {
    pub id: String,
    pub conn_seq: u64,
    pub name: String,
    pub ua: String,
    pub ip: String,
    pub playing: bool,
    pub rtt_ms: f64,
    pub jitter_ms: f64,
    pub buffer_ms: f64,
    pub drift_ms: f64,
    pub underruns: u64,
    pub output_latency_ms: f64,
    pub mic_active: bool,
    pub mic_peak: f32,
    pub settings: DeviceSettings,
    pub cmd_tx: mpsc::UnboundedSender<String>,
}

impl ClientSession {
    pub fn to_view(&self) -> ClientView {
        ClientView {
            id: self.id.clone(),
            name: self.name.clone(),
            ua: self.ua.clone(),
            ip: self.ip.clone(),
            playing: self.playing,
            rtt_ms: self.rtt_ms,
            jitter_ms: self.jitter_ms,
            buffer_ms: self.buffer_ms,
            drift_ms: self.drift_ms,
            underruns: self.underruns,
            output_latency_ms: self.output_latency_ms,
            channel_mode: self.settings.channel_mode,
            volume: self.settings.volume,
            muted: self.settings.muted,
            offset_ms: self.settings.offset_ms,
            mic_active: self.mic_active,
            mic_gain: self.settings.mic_gain,
            mic_muted: self.settings.mic_muted,
            mic_peak: self.mic_peak,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HostSnapshot {
    pub https_port: u16,
    pub global_latency_ms: u32,
    pub test_tone: TestToneMode,
    pub selected_device_id: Option<String>,
    pub active_capture_device_id: String,
    pub active_device_name: String,
    pub active_audio_format: String,
    pub available_devices: Vec<AudioDeviceInfo>,
    pub clients: Vec<ClientView>,
    pub peak_l: f32,
    pub peak_r: f32,
    pub follow_system_volume: bool,
    pub system_volume_pct: u8,
    pub system_muted: bool,
    pub mic_enabled: bool,
    pub mic_muted: bool,
    pub mic_master_gain: f32,
    pub mic_peak: f32,
    pub mic_output_device_id: Option<String>,
    pub active_mic_device_id: Option<String>,
    pub active_mic_device_name: String,
    pub vbcable_installed: bool,
    pub vbcable_install_status: String,
    pub vbcable_install_message: String,
    pub mic_input_hint: String,
    pub server_now_ms: f64,
}

pub struct AppState {
    pub start_time: Instant,
    pub port: u16,
    pub https_port: u16,
    pub android_pairing: OnceLock<AndroidPairing>,
    pub config_path: PathBuf,
    pub config: Mutex<AppConfig>,
    pub clients: RwLock<HashMap<String, ClientSession>>,
    pub audio_tx: broadcast::Sender<Bytes>,
    pub host_tx: broadcast::Sender<()>,
    pub test_tone: AtomicU8,
    pub global_latency_ms: AtomicU32,
    pub selected_device_id: RwLock<Option<String>>,
    pub active_capture_device_id: RwLock<String>,
    pub active_device_name: RwLock<String>,
    pub active_audio_format: RwLock<String>,
    pub available_devices: RwLock<Vec<AudioDeviceInfo>>,
    pub device_reload_tx: watch::Sender<u64>,
    pub follow_system_volume: AtomicBool,
    pub system_volume_pct: AtomicU8,
    pub system_muted: AtomicBool,
    pub mic_enabled: AtomicBool,
    pub mic_muted: AtomicBool,
    pub mic_master_gain_bits: AtomicU32,
    pub mic_peak_bits: AtomicU32,
    pub mic_output_device_id: RwLock<Option<String>>,
    pub active_mic_device_id: RwLock<Option<String>>,
    pub active_mic_device_name: RwLock<String>,
    pub mic_reload_tx: watch::Sender<u64>,
    pub mic_buffers: Mutex<HashMap<String, MicClientBuffer>>,
    pub vbcable_installing: AtomicBool,
    pub vbcable_install_status: RwLock<String>,
    pub vbcable_install_message: RwLock<String>,
    peak_l_bits: AtomicU32,
    peak_r_bits: AtomicU32,
    conn_counter: AtomicU32,
}

pub struct AndroidPairing {
    pub fingerprint: String,
    pub certificate_ips: Vec<String>,
}

impl AppState {
    pub fn new(port: u16, https_port: u16, config_path: PathBuf, config: AppConfig) -> Self {
        let (audio_tx, _) = broadcast::channel(128);
        let (host_tx, _) = broadcast::channel(32);
        let (device_reload_tx, _) = watch::channel(0u64);
        let (mic_reload_tx, _) = watch::channel(0u64);
        let global_latency = config.global_latency_ms.clamp(15, 200);
        let follow_sys_vol = config.follow_system_volume;
        let selected_dev = config.selected_device_id.clone();
        let mic_enabled = config.mic_enabled;
        let mic_muted = config.mic_muted;
        let mic_gain = config.mic_master_gain.clamp(0.0, 2.0);
        let mic_out_dev = config.mic_output_device_id.clone();

        Self {
            start_time: Instant::now(),
            port,
            https_port,
            android_pairing: OnceLock::new(),
            config_path,
            config: Mutex::new(config),
            clients: RwLock::new(HashMap::new()),
            audio_tx,
            host_tx,
            test_tone: AtomicU8::new(TestToneMode::None.to_u8()),
            global_latency_ms: AtomicU32::new(global_latency),
            selected_device_id: RwLock::new(selected_dev),
            active_capture_device_id: RwLock::new(String::new()),
            active_device_name: RwLock::new("正在初始化音频采集...".to_string()),
            active_audio_format: RwLock::new("检测中...".to_string()),
            available_devices: RwLock::new(Vec::new()),
            device_reload_tx,
            follow_system_volume: AtomicBool::new(follow_sys_vol),
            system_volume_pct: AtomicU8::new(100),
            system_muted: AtomicBool::new(false),
            mic_enabled: AtomicBool::new(mic_enabled),
            mic_muted: AtomicBool::new(mic_muted),
            mic_master_gain_bits: AtomicU32::new(mic_gain.to_bits()),
            mic_peak_bits: AtomicU32::new(0.0f32.to_bits()),
            mic_output_device_id: RwLock::new(mic_out_dev),
            active_mic_device_id: RwLock::new(None),
            active_mic_device_name: RwLock::new("正在检测虚拟麦克风通道...".to_string()),
            mic_reload_tx,
            mic_buffers: Mutex::new(HashMap::new()),
            vbcable_installing: AtomicBool::new(false),
            vbcable_install_status: RwLock::new("idle".to_string()),
            vbcable_install_message: RwLock::new(String::new()),
            peak_l_bits: AtomicU32::new(0.0f32.to_bits()),
            peak_r_bits: AtomicU32::new(0.0f32.to_bits()),
            conn_counter: AtomicU32::new(1),
        }
    }

    pub fn next_conn_seq(&self) -> u64 {
        self.conn_counter.fetch_add(1, Ordering::Relaxed) as u64
    }

    #[inline]
    pub fn now_ms(&self) -> f64 {
        self.start_time.elapsed().as_secs_f64() * 1000.0
    }

    #[inline]
    pub fn get_test_tone(&self) -> TestToneMode {
        TestToneMode::from_u8(self.test_tone.load(Ordering::Relaxed))
    }

    pub fn set_test_tone(&self, mode: TestToneMode) {
        self.test_tone.store(mode.to_u8(), Ordering::Relaxed);
        self.notify_host();
    }

    #[inline]
    pub fn get_global_latency_ms(&self) -> u32 {
        self.global_latency_ms.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_peaks(&self, l: f32, r: f32) {
        self.peak_l_bits.store(l.to_bits(), Ordering::Relaxed);
        self.peak_r_bits.store(r.to_bits(), Ordering::Relaxed);
    }

    #[inline]
    pub fn get_peaks(&self) -> (f32, f32) {
        let l = f32::from_bits(self.peak_l_bits.load(Ordering::Relaxed));
        let r = f32::from_bits(self.peak_r_bits.load(Ordering::Relaxed));
        (l, r)
    }

    #[inline]
    pub fn get_mic_enabled(&self) -> bool {
        self.mic_enabled.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn get_mic_muted(&self) -> bool {
        self.mic_muted.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn get_mic_master_gain(&self) -> f32 {
        f32::from_bits(self.mic_master_gain_bits.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn set_mic_master_gain(&self, gain: f32) {
        self.mic_master_gain_bits
            .store(gain.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
    }

    #[inline]
    pub fn get_mic_peak(&self) -> f32 {
        f32::from_bits(self.mic_peak_bits.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn set_mic_peak(&self, peak: f32) {
        self.mic_peak_bits.store(peak.to_bits(), Ordering::Relaxed);
    }

    pub fn notify_host(&self) {
        let _ = self.host_tx.send(());
    }

    pub fn set_vbcable_status_blocking(&self, status: &str, message: impl Into<String>) {
        {
            let mut st = self.vbcable_install_status.blocking_write();
            *st = status.to_string();
        }
        {
            let mut msg = self.vbcable_install_message.blocking_write();
            *msg = message.into();
        }
        self.notify_host();
    }

    pub fn get_or_create_device_settings(&self, id: &str, default_name: &str) -> DeviceSettings {
        let mut cfg = self.config.lock().unwrap();
        if let Some(existing) = cfg.devices.get(id) {
            return existing.clone();
        }
        let settings = DeviceSettings {
            name: default_name.to_string(),
            ..Default::default()
        };
        cfg.devices.insert(id.to_string(), settings.clone());
        let _ = save_to_path(&self.config_path, &cfg);
        settings
    }

    pub fn save_device_settings(&self, id: &str, settings: &DeviceSettings) {
        let mut cfg = self.config.lock().unwrap();
        cfg.devices.insert(id.to_string(), settings.clone());
        let _ = save_to_path(&self.config_path, &cfg);
    }

    #[inline]
    pub fn get_follow_system_volume(&self) -> bool {
        self.follow_system_volume.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_system_volume(&self, pct: u8, muted: bool) {
        self.system_volume_pct.store(pct, Ordering::Relaxed);
        self.system_muted.store(muted, Ordering::Relaxed);
    }

    pub fn save_global_config(
        &self,
        latency_ms: u32,
        follow_sys_vol: bool,
        selected_dev: Option<String>,
        mic_enabled: bool,
        mic_muted: bool,
        mic_master_gain: f32,
        mic_output_device_id: Option<String>,
    ) {
        let mut cfg = self.config.lock().unwrap();
        cfg.global_latency_ms = latency_ms;
        cfg.follow_system_volume = follow_sys_vol;
        cfg.selected_device_id = selected_dev;
        cfg.mic_enabled = mic_enabled;
        cfg.mic_muted = mic_muted;
        cfg.mic_master_gain = mic_master_gain;
        cfg.mic_output_device_id = mic_output_device_id;
        let _ = save_to_path(&self.config_path, &cfg);
    }

    pub async fn snapshot(&self) -> HostSnapshot {
        let clients_guard = self.clients.read().await;
        let mut clients: Vec<ClientView> = clients_guard.values().map(|c| c.to_view()).collect();
        clients.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        drop(clients_guard);

        let selected_device_id = self.selected_device_id.read().await.clone();
        let active_capture_device_id = self.active_capture_device_id.read().await.clone();
        let active_device_name = self.active_device_name.read().await.clone();
        let active_audio_format = self.active_audio_format.read().await.clone();
        let available_devices = self.available_devices.read().await.clone();
        let mic_output_device_id = self.mic_output_device_id.read().await.clone();
        let active_mic_device_id = self.active_mic_device_id.read().await.clone();
        let active_mic_device_name = self.active_mic_device_name.read().await.clone();
        let vbcable_installed = available_devices
            .iter()
            .any(|d| crate::mic::is_vb_cable_input(&d.name));
        let vbcable_install_status = self.vbcable_install_status.read().await.clone();
        let vbcable_install_message = self.vbcable_install_message.read().await.clone();
        let mic_input_hint = crate::mic::compute_mic_input_hint(&active_mic_device_name);
        let (peak_l, peak_r) = self.get_peaks();

        HostSnapshot {
            https_port: self.https_port,
            global_latency_ms: self.get_global_latency_ms(),
            test_tone: self.get_test_tone(),
            selected_device_id,
            active_capture_device_id,
            active_device_name,
            active_audio_format,
            available_devices,
            clients,
            peak_l,
            peak_r,
            follow_system_volume: self.get_follow_system_volume(),
            system_volume_pct: self.system_volume_pct.load(Ordering::Relaxed),
            system_muted: self.system_muted.load(Ordering::Relaxed),
            mic_enabled: self.get_mic_enabled(),
            mic_muted: self.get_mic_muted(),
            mic_master_gain: self.get_mic_master_gain(),
            mic_peak: self.get_mic_peak(),
            mic_output_device_id,
            active_mic_device_id,
            active_mic_device_name,
            vbcable_installed,
            vbcable_install_status,
            vbcable_install_message,
            mic_input_hint,
            server_now_ms: self.now_ms(),
        }
    }
}

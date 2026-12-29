use crate::audio::HighResTimerGuard;
use crate::state::{AppState, AudioDeviceInfo, MicClientBuffer};
use std::collections::{HashMap, VecDeque};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wasapi::{
    initialize_mta, Device, DeviceEnumerator, DeviceState, Direction, SampleType, StreamMode,
    WaveFormat,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const VBCABLE_URLS: &[&str] = &[
    "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip",
    "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack43.zip",
];

pub fn parse_mic1_packet(data: &[u8]) -> Option<(u32, u32, u16, Vec<f32>)> {
    if data.len() < 16 || &data[0..4] != b"MIC1" {
        return None;
    }
    let seq = u32::from_le_bytes(data[4..8].try_into().ok()?);
    let sample_rate = u32::from_le_bytes(data[8..12].try_into().ok()?);
    let channels = u16::from_le_bytes(data[12..14].try_into().ok()?);
    if !(8_000..=192_000).contains(&sample_rate) || (channels != 1 && channels != 2) {
        return None;
    }
    let payload = &data[16..];
    let float_count = payload.len() / 4;
    let ch = channels as usize;
    let frames = float_count / ch;
    if frames == 0 {
        return None;
    }

    let mut mono = Vec::with_capacity(frames);
    if ch == 1 {
        for c in payload[..frames * 4].chunks_exact(4) {
            let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            mono.push(if v.is_finite() { v.clamp(-2.0, 2.0) } else { 0.0 });
        }
    } else {
        for f in payload[..frames * 8].chunks_exact(8) {
            let l = f32::from_le_bytes([f[0], f[1], f[2], f[3]]);
            let r = f32::from_le_bytes([f[4], f[5], f[6], f[7]]);
            let lf = if l.is_finite() { l.clamp(-2.0, 2.0) } else { 0.0 };
            let rf = if r.is_finite() { r.clamp(-2.0, 2.0) } else { 0.0 };
            mono.push((lf + rf) * 0.5);
        }
    }
    Some((seq, sample_rate, channels, mono))
}

pub fn push_mic_samples(state: &AppState, device_id: &str, sample_rate: u32, mono: &[f32]) -> f32 {
    let mut peak = 0.0f32;
    for &s in mono {
        let a = s.abs();
        if a > peak {
            peak = a;
        }
    }
    let cap = (sample_rate as usize * 150) / 1000; // cap at 150ms max cushion
    let mut map = state.mic_buffers.lock().unwrap();
    let entry = map
        .entry(device_id.to_string())
        .or_insert_with(|| MicClientBuffer {
            samples: VecDeque::with_capacity(cap.max(2048)),
            sample_rate,
            last_push: Instant::now(),
            peak: 0.0,
            primed: false,
        });
    entry.sample_rate = sample_rate;
    entry.last_push = Instant::now();
    entry.peak = entry.peak * 0.5 + peak.min(1.0) * 0.5;
    entry.samples.extend(mono.iter().copied());
    if entry.samples.len() > cap {
        let excess = entry.samples.len() - (sample_rate as usize * 45) / 1000;
        entry.samples.drain(..excess);
    }
    entry.peak
}

#[inline]
fn soft_limit(x: f32) -> f32 {
    let a = x.abs();
    if a <= 0.95 {
        return x;
    }
    let excess = a - 0.95;
    let limited = 0.95 + 0.049 * (excess / 0.049).tanh();
    if x < 0.0 {
        -limited
    } else {
        limited
    }
}

pub fn mix_mic_frames(
    state: &AppState,
    out_rate: u32,
    out_frames: usize,
    out_mono: &mut [f32],
) -> f32 {
    out_mono[..out_frames].fill(0.0);
    if out_frames == 0 {
        return 0.0;
    }

    let enabled = state.get_mic_enabled() && !state.get_mic_muted();
    let master_gain = if enabled {
        state.get_mic_master_gain()
    } else {
        0.0
    };

    let gains: HashMap<String, (bool, f32)> = {
        let clients = state.clients.blocking_read();
        clients
            .iter()
            .map(|(k, c)| (k.clone(), (c.settings.mic_muted, c.settings.mic_gain)))
            .collect()
    };

    {
        let mut map = state.mic_buffers.lock().unwrap();
        let stale = Duration::from_millis(300);
        map.retain(|_, buf| buf.last_push.elapsed() <= stale);

        if !enabled || master_gain <= 0.0001 {
            for buf in map.values_mut() {
                buf.samples.clear();
            }
            state.set_mic_peak(0.0);
            return 0.0;
        }

        for (id, buf) in map.iter_mut() {
            let (dev_muted, dev_gain) = gains.get(id).copied().unwrap_or((false, 1.0));
            if dev_muted || dev_gain <= 0.0001 {
                buf.samples.clear();
                continue;
            }
            if buf.samples.is_empty() {
                buf.primed = false;
                continue;
            }
            let in_rate = buf.sample_rate.max(8_000);
            let prime_frames = ((in_rate as usize) * 10) / 1000;
            if !buf.primed {
                if buf.samples.len() < prime_frames {
                    continue;
                }
                buf.primed = true;
            }
            let total_gain = dev_gain * master_gain;

            if in_rate == out_rate {
                let take = out_frames.min(buf.samples.len());
                for i in 0..take {
                    out_mono[i] += buf.samples.pop_front().unwrap() * total_gain;
                }
            } else {
                let ratio = in_rate as f64 / out_rate as f64;
                let max_in = ((out_frames as f64) * ratio).ceil() as usize + 1;
                let avail = buf.samples.len();
                let slice = buf.samples.make_contiguous();
                let usable_out = if avail >= max_in {
                    out_frames
                } else {
                    ((avail as f64) / ratio).floor() as usize
                };
                for i in 0..usable_out {
                    let pos = i as f64 * ratio;
                    let idx = pos.floor() as usize;
                    let frac = (pos - idx as f64) as f32;
                    let s0 = slice.get(idx).copied().unwrap_or(0.0);
                    let s1 = slice.get(idx + 1).copied().unwrap_or(s0);
                    out_mono[i] += (s0 + (s1 - s0) * frac) * total_gain;
                }
                let consumed = ((usable_out as f64) * ratio).round() as usize;
                let drain_n = consumed.min(avail);
                buf.samples.drain(..drain_n);
            }
            if buf.samples.is_empty() {
                buf.primed = false;
            }
        }
    }

    let mut peak = 0.0f32;
    for s in out_mono[..out_frames].iter_mut() {
        *s = soft_limit(*s);
        let a = s.abs();
        if a > peak {
            peak = a;
        }
    }
    let clamped_peak = peak.min(1.0);
    state.set_mic_peak(clamped_peak);
    clamped_peak
}

fn encode_mono_to_native_render(
    mono: &[f32],
    channels: usize,
    bits_per_sample: u16,
    sample_type: SampleType,
    out_bytes: &mut Vec<u8>,
) {
    out_bytes.clear();
    let bps = (bits_per_sample as usize / 8).max(2);
    out_bytes.reserve(mono.len() * channels * bps);

    for &s in mono {
        let clamped = s.clamp(-1.0, 1.0);
        for ch in 0..channels {
            let val = if ch < 2 { clamped } else { 0.0 };
            match sample_type {
                SampleType::Float => {
                    out_bytes.extend_from_slice(&val.to_le_bytes());
                }
                SampleType::Int => match bps {
                    2 => {
                        let q = (val * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
                        out_bytes.extend_from_slice(&q.to_le_bytes());
                    }
                    3 => {
                        let q = (val * 8_388_607.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
                        let le = q.to_le_bytes();
                        out_bytes.extend_from_slice(&le[0..3]);
                    }
                    4 => {
                        let q = ((val as f64) * 2_147_483_647.0)
                            .round()
                            .clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
                        out_bytes.extend_from_slice(&q.to_le_bytes());
                    }
                    _ => out_bytes.extend_from_slice(&[0u8; 2]),
                },
            }
        }
    }
}

fn vb_cable_input_priority(name: &str) -> Option<u8> {
    // VB-Audio Virtual Cable exposes two playback endpoints: the standard
    // "CABLE Input" and the auxiliary "CABLE In 16ch". Normalize whitespace
    // and case so all Windows driver naming variants are recognized.
    let normalized: String = name
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if normalized.contains("cablein16ch") {
        Some(1)
    } else if normalized.contains("cableinput") {
        Some(0)
    } else {
        None
    }
}

pub fn is_vb_cable_input(name: &str) -> bool {
    vb_cable_input_priority(name).is_some()
}

pub fn is_voicemeeter_input(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("voicemeeter vaio3")
        || lower.contains("voicemeeter aux")
        || lower.contains("voicemeeter input")
}

pub fn compute_mic_input_hint(active_mic_name: &str) -> String {
    let lower = active_mic_name.to_lowercase();
    if is_vb_cable_input(active_mic_name) {
        "CABLE Output (VB-Audio Virtual Cable)".to_string()
    } else if lower.contains("voicemeeter") {
        "Voicemeeter Out B1 / B2 / B3（需保持 Voicemeeter 运行并点亮对应轨 B1）".to_string()
    } else {
        "尚未选定虚拟麦克风输出，请在下方选择 VB-Cable / Voicemeeter 设备".to_string()
    }
}

pub fn select_mic_candidate_id<'a>(
    devices: &'a [(String, String)],
    preferred_id: Option<&str>,
    avoid_capture_id: &str,
) -> Option<&'a str> {
    if let Some(pid) = preferred_id {
        if let Some((id, _)) = devices.iter().find(|(id, _)| id == pid) {
            return Some(id.as_str());
        }
    }

    let mut best: Option<(u8, &'a str)> = None;
    for (id, name) in devices {
        if id == avoid_capture_id {
            continue;
        }
        let priority = if let Some(priority) = vb_cable_input_priority(name) {
            priority
        } else if is_voicemeeter_input(name) {
            2
        } else {
            continue;
        };
        if best.map_or(true, |(best_priority, _)| priority < best_priority) {
            best = Some((priority, id.as_str()));
        }
    }
    best.map(|(_, id)| id)
}

fn pick_mic_render_device(
    enumerator: &DeviceEnumerator,
    preferred_id: Option<&str>,
    avoid_capture_id: &str,
) -> Option<(Device, String, String)> {
    let collection = enumerator.get_device_collection(Direction::Render).ok()?;
    let mut items: Vec<(Device, String, String)> = Vec::new();
    let mut id_names: Vec<(String, String)> = Vec::new();

    for item in &collection {
        let Ok(dev) = item else { continue };
        if !matches!(dev.get_state(), Ok(DeviceState::Active)) {
            continue;
        }
        let Ok(id) = dev.get_id() else { continue };
        let name = dev
            .get_friendlyname()
            .unwrap_or_else(|_| "未知输出设备".to_string());
        id_names.push((id.clone(), name.clone()));
        items.push((dev, id, name));
    }

    let chosen_id = select_mic_candidate_id(&id_names, preferred_id, avoid_capture_id)?.to_string();
    items.into_iter().find(|(_, id, _)| id == &chosen_id)
}

fn enumerate_active_render_devices(enumerator: &DeviceEnumerator) -> Vec<AudioDeviceInfo> {
    let default_id = enumerator
        .get_default_device(Direction::Render)
        .ok()
        .and_then(|d| d.get_id().ok());
    let Ok(collection) = enumerator.get_device_collection(Direction::Render) else {
        return Vec::new();
    };
    let mut infos = Vec::new();
    for item in &collection {
        let Ok(dev) = item else { continue };
        if !matches!(dev.get_state(), Ok(DeviceState::Active)) {
            continue;
        }
        let Ok(id) = dev.get_id() else { continue };
        let name = dev
            .get_friendlyname()
            .unwrap_or_else(|_| "未知输出设备".to_string());
        infos.push(AudioDeviceInfo {
            is_default: default_id.as_deref() == Some(id.as_str()),
            id,
            name,
        });
    }
    infos
}

fn ps_quote(path: &Path) -> String {
    path.to_string_lossy().replace('\'', "''")
}

fn find_vbcable_setup_exe(dir: &Path) -> Option<PathBuf> {
    for name in ["VBCABLE_Setup_x64.exe", "VBCABLE_Setup.exe"] {
        let direct = dir.join(name);
        if direct.is_file() {
            return Some(direct);
        }
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                for name in ["VBCABLE_Setup_x64.exe", "VBCABLE_Setup.exe"] {
                    let sub = p.join(name);
                    if sub.is_file() {
                        return Some(sub);
                    }
                }
            }
        }
    }
    None
}

fn run_vbcable_install_blocking(state: &AppState) -> Result<bool, String> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("LanSpeaker").join("vbcable");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建安装目录失败: {}", e))?;
    let zip_path = dir.join("VBCABLE_Driver_Pack.zip");

    state.set_vbcable_status_blocking(
        "downloading",
        "正在从 VB-Audio 官方下载免费虚拟麦驱动 (约 1.3 MB)...",
    );

    let mut downloaded = false;
    let mut last_err = String::new();
    for url in VBCABLE_URLS {
        let _ = std::fs::remove_file(&zip_path);
        let res = Command::new("curl.exe")
            .args(["-fL", "--connect-timeout", "15", "--max-time", "90", "-o"])
            .arg(&zip_path)
            .arg(url)
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        match res {
            Ok(out) if out.status.success() => {
                if let Ok(meta) = std::fs::metadata(&zip_path) {
                    if meta.len() >= 100_000 {
                        downloaded = true;
                        break;
                    }
                    last_err = format!("下载文件大小异常 ({} bytes)", meta.len());
                }
            }
            Ok(out) => {
                let err_txt = String::from_utf8_lossy(&out.stderr).trim().to_string();
                last_err = if err_txt.is_empty() {
                    format!("下载返回状态 {:?}", out.status.code())
                } else {
                    err_txt
                };
            }
            Err(e) => {
                last_err = format!("调用 curl 失败: {}", e);
            }
        }
    }
    if !downloaded {
        return Err(format!("下载 VB-Cable 失败: {}", last_err));
    }

    state.set_vbcable_status_blocking("extracting", "正在解压 VB-Cable 驱动安装包...");
    let expand_cmd = format!(
        "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        ps_quote(&zip_path),
        ps_quote(&dir)
    );
    let expand_out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &expand_cmd,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("解压启动失败: {}", e))?;
    if !expand_out.status.success() {
        return Err(format!(
            "解压 VB-Cable 失败: {}",
            String::from_utf8_lossy(&expand_out.stderr).trim()
        ));
    }

    let setup_exe = find_vbcable_setup_exe(&dir)
        .ok_or_else(|| "安装包中未找到 VBCABLE_Setup_x64.exe".to_string())?;
    let work_dir = setup_exe.parent().unwrap_or(&dir);

    state.set_vbcable_status_blocking(
        "installing",
        "已弹出官方安装程序，请在 Windows 授权提示点「是」，并在 VB-CABLE 窗口点击「Install Driver」完成安装...",
    );

    let install_cmd = format!(
        "Start-Process -FilePath '{}' -WorkingDirectory '{}' -Verb RunAs -Wait",
        ps_quote(&setup_exe),
        ps_quote(work_dir)
    );
    let install_out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &install_cmd,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("无法拉起安装程序: {}", e))?;
    if !install_out.status.success() {
        return Err("已取消管理员授权或安装程序异常退出".to_string());
    }

    std::thread::sleep(Duration::from_millis(800));
    let _ = initialize_mta();
    let mut installed = false;
    if let Ok(enumerator) = DeviceEnumerator::new() {
        let updated = enumerate_active_render_devices(&enumerator);
        installed = updated.iter().any(|d| is_vb_cable_input(&d.name));
        if !updated.is_empty() {
            let mut list = state.available_devices.blocking_write();
            *list = updated;
        }
    }

    let next_mic = *state.mic_reload_tx.borrow() + 1;
    let _ = state.mic_reload_tx.send(next_mic);
    let next_dev = *state.device_reload_tx.borrow() + 1;
    let _ = state.device_reload_tx.send(next_dev);

    Ok(installed)
}

pub fn spawn_vbcable_install(state: Arc<AppState>) -> bool {
    if state
        .vbcable_installing
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }

    let bg_state = state.clone();
    let launched = std::thread::Builder::new()
        .name("vbcable-installer".to_string())
        .spawn(move || {
            struct InstallReset(Arc<AppState>);
            impl Drop for InstallReset {
                fn drop(&mut self) {
                    self.0.vbcable_installing.store(false, Ordering::Release);
                }
            }
            let _guard = InstallReset(bg_state.clone());

            match run_vbcable_install_blocking(&bg_state) {
                Ok(true) => {
                    bg_state.mic_enabled.store(true, Ordering::Relaxed);
                    let lat = bg_state.get_global_latency_ms();
                    let follow = bg_state.get_follow_system_volume();
                    let sel = bg_state.selected_device_id.blocking_read().clone();
                    let mic_muted = bg_state.get_mic_muted();
                    let mic_gain = bg_state.get_mic_master_gain();
                    let mic_dev = bg_state.mic_output_device_id.blocking_read().clone();
                    bg_state.save_global_config(lat, follow, sel, true, mic_muted, mic_gain, mic_dev);
                    bg_state.set_vbcable_status_blocking(
                        "installed",
                        "VB-Cable 安装完成！已自动绑定 CABLE Input；请在 Windows 声音输入设备或微信/OBS 中选择：CABLE Output (VB-Audio Virtual Cable)",
                    );
                }
                Ok(false) => {
                    bg_state.set_vbcable_status_blocking(
                        "pending_reboot",
                        "安装程序已关闭。如果系统输入设备中尚未出现 CABLE Output，请重启一次电脑生效，或点击按钮重新安装。",
                    );
                }
                Err(err) => {
                    bg_state.set_vbcable_status_blocking(
                        "error",
                        format!("{}（可手动前往 https://vb-audio.com/Cable/ 下载安装）", err),
                    );
                }
            }
        });

    if launched.is_err() {
        state.vbcable_installing.store(false, Ordering::Release);
        return false;
    }
    true
}

fn initialize_render_client(
    device: &Device,
) -> Result<(wasapi::AudioClient, WaveFormat), Box<dyn std::error::Error>> {
    let mut audio_client = device.get_iaudioclient()?;
    let mix_fmt = audio_client.get_mixformat()?;
    let mode = StreamMode::PollingShared {
        autoconvert: false,
        buffer_duration_hns: 400_000, // 40ms render buffer
    };
    if audio_client
        .initialize_client(&mix_fmt, Direction::Render, mode, None)
        .is_ok()
    {
        return Ok((audio_client, mix_fmt));
    }

    audio_client = device.get_iaudioclient()?;
    let fallback_fmt = WaveFormat::new(32, 32, SampleType::Float, 48_000, 2, None);
    let fallback_mode = StreamMode::PollingShared {
        autoconvert: true,
        buffer_duration_hns: 400_000,
    };
    audio_client.initialize_client(&fallback_fmt, Direction::Render, fallback_mode, None)?;
    Ok((audio_client, fallback_fmt))
}

pub fn run_mic_render_loop(state: Arc<AppState>) {
    let _ = initialize_mta();
    let _timer_guard = HighResTimerGuard::new();
    let mut reload_rx = state.mic_reload_tx.subscribe();

    loop {
        let preferred_id = state.mic_output_device_id.blocking_read().clone();
        let avoid_id = state.active_capture_device_id.blocking_read().clone();

        match mic_render_session(&state, preferred_id.as_deref(), &avoid_id, &mut reload_rx) {
            Ok(()) => {}
            Err(err) => {
                {
                    let mut name = state.active_mic_device_name.blocking_write();
                    *name = format!("麦克风通道等待重连 ({})", err);
                }
                {
                    let mut id = state.active_mic_device_id.blocking_write();
                    *id = None;
                }
                state.notify_host();
                std::thread::sleep(Duration::from_millis(600));
            }
        }
    }
}

fn mic_render_session(
    state: &Arc<AppState>,
    preferred_id: Option<&str>,
    avoid_id: &str,
    reload_rx: &mut tokio::sync::watch::Receiver<u64>,
) -> Result<(), Box<dyn std::error::Error>> {
    let enumerator = DeviceEnumerator::new()?;
    let Some((device, dev_id, dev_name)) =
        pick_mic_render_device(&enumerator, preferred_id, avoid_id)
    else {
        {
            let mut active_id = state.active_mic_device_id.blocking_write();
            *active_id = None;
        }
        {
            let mut active_name = state.active_mic_device_name.blocking_write();
            *active_name = if preferred_id.is_none() {
                "未找到可用的虚拟麦克风输出（请确认 VB-Cable 已安装，且可用的虚拟输入未被系统音频采集占用）".to_string()
            } else {
                "所选麦克风输出不可用，请在下方重新选择 CABLE Input / CABLE In 16ch / Voicemeeter".to_string()
            };
        }
        state.set_mic_peak(0.0);
        state.notify_host();
        loop {
            if reload_rx.has_changed().unwrap_or(false) {
                let _ = reload_rx.borrow_and_update();
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(300));
            // Periodically re-check in case a virtual cable or capture device changed
            if preferred_id.is_none() {
                let cur_avoid = state.active_capture_device_id.blocking_read().clone();
                if pick_mic_render_device(&enumerator, None, &cur_avoid).is_some() {
                    return Ok(());
                }
            }
        }
    };

    let (audio_client, fmt) = initialize_render_client(&device)?;
    let rate = fmt.get_samplespersec();
    let channels = fmt.get_nchannels() as usize;
    let bits = fmt.get_bitspersample();
    let sample_type = fmt.get_subformat()?;
    let render_client = audio_client.get_audiorenderclient()?;
    let buf_frames = audio_client.get_buffer_size()? as usize;

    {
        let mut active_id = state.active_mic_device_id.blocking_write();
        *active_id = Some(dev_id.clone());
    }
    {
        let mut active_name = state.active_mic_device_name.blocking_write();
        *active_name = format!("{} ({} Hz)", dev_name, rate);
    }
    state.notify_host();
    println!("[mic] 已挂载无线麦克风输出通道: {} ({} Hz)", dev_name, rate);

    let mut mix_mono = vec![0.0f32; buf_frames.max(2048)];
    let mut raw_out = Vec::with_capacity(buf_frames * channels * 4);
    audio_client.start_stream()?;

    loop {
        if reload_rx.has_changed().unwrap_or(false) {
            let _ = reload_rx.borrow_and_update();
            let _ = audio_client.stop_stream();
            return Ok(());
        }

        std::thread::sleep(Duration::from_millis(3));

        let avail_space = audio_client.get_available_space_in_frames()? as usize;
        let max_pad = ((rate as usize * 20) / 1000).min(buf_frames);
        let current_pad = buf_frames.saturating_sub(avail_space);
        if current_pad >= max_pad {
            continue;
        }
        let target_frames = (max_pad - current_pad).min(avail_space).min(mix_mono.len());
        if target_frames == 0 {
            continue;
        }
        let _peak = mix_mic_frames(state, rate, target_frames, &mut mix_mono[..target_frames]);
        encode_mono_to_native_render(
            &mix_mono[..target_frames],
            channels,
            bits,
            sample_type,
            &mut raw_out,
        );
        render_client.write_to_device(&raw_out, None)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use std::path::PathBuf;

    #[test]
    fn mic1_packet_parse_and_mix() {
        let mut pkt = Vec::with_capacity(16 + 480 * 4);
        pkt.extend_from_slice(b"MIC1");
        pkt.extend_from_slice(&7u32.to_le_bytes());
        pkt.extend_from_slice(&48_000u32.to_le_bytes());
        pkt.extend_from_slice(&1u16.to_le_bytes());
        pkt.extend_from_slice(&0u16.to_le_bytes());
        for _ in 0..480 {
            pkt.extend_from_slice(&0.4f32.to_le_bytes());
        }

        let (seq, sr, ch, mono) = parse_mic1_packet(&pkt).expect("valid MIC1");
        assert_eq!(seq, 7);
        assert_eq!(sr, 48_000);
        assert_eq!(ch, 1);
        assert_eq!(mono.len(), 480);
        assert!((mono[0] - 0.4).abs() < 1e-6);

        let mut cfg = AppConfig::default();
        cfg.mic_enabled = true;
        let state = AppState::new(8765, 8766, PathBuf::from("unused.json"), cfg);
        push_mic_samples(&state, "phone-a", 48_000, &mono);
        push_mic_samples(&state, "phone-b", 48_000, &mono);

        let mut mixed = vec![0.0f32; 480];
        let peak = mix_mic_frames(&state, 48_000, 480, &mut mixed);
        assert!((mixed[0] - 0.8).abs() < 1e-4, "expected 0.8, got {}", mixed[0]);
        assert!((peak - 0.8).abs() < 1e-4);

        // Resampling 44.1k -> 48k should produce smooth finite output
        let mono44: Vec<f32> = vec![0.25f32; 441];
        push_mic_samples(&state, "phone-c", 44_100, &mono44);
        let mut mixed_rs = vec![0.0f32; 480];
        let _ = mix_mic_frames(&state, 48_000, 480, &mut mixed_rs);
        assert!((mixed_rs[10] - 0.25).abs() < 0.02);
    }

    #[test]
    fn vbcable_priority_and_input_hint() {
        let devices = vec![
            (
                "vm-vaio3".to_string(),
                "Voicemeeter VAIO3 Input (VB-Audio Voicemeeter VAIO)".to_string(),
            ),
            (
                "cable-in".to_string(),
                "CABLE Input (VB-Audio Virtual Cable)".to_string(),
            ),
            ("spk-1".to_string(), "扬声器 (Moonriver 2)".to_string()),
        ];

        assert_eq!(
            select_mic_candidate_id(&devices, None, "spk-1"),
            Some("cable-in")
        );
        assert_eq!(
            select_mic_candidate_id(&devices, None, "cable-in"),
            Some("vm-vaio3")
        );
        assert_eq!(
            select_mic_candidate_id(&devices, Some("spk-1"), "spk-1"),
            Some("spk-1")
        );

        assert_eq!(
            compute_mic_input_hint("CABLE Input (VB-Audio Virtual Cable) (48000 Hz)"),
            "CABLE Output (VB-Audio Virtual Cable)"
        );
        assert_eq!(
            compute_mic_input_hint("CABLE In 16ch (VB-Audio Virtual Cable) (48000 Hz)"),
            "CABLE Output (VB-Audio Virtual Cable)"
        );
        assert_eq!(
            compute_mic_input_hint("CABLE In 16 Ch (VB-Audio Virtual Cable)"),
            "CABLE Output (VB-Audio Virtual Cable)"
        );
        assert!(compute_mic_input_hint("Voicemeeter VAIO3 Input (48000 Hz)")
            .contains("Voicemeeter Out B1"));
        assert!(compute_mic_input_hint("未指定输出通道").contains("VB-Cable"));
    }

    #[test]
    fn vbcable_16ch_is_used_when_standard_input_is_captured() {
        // VB-Cable Driver Pack 46 exposes both endpoints. When Windows audio
        // capture follows the default "CABLE Input", auto selection must use
        // the auxiliary input instead of ending with no usable microphone.
        let devices = vec![
            (
                "cable-input".to_string(),
                "CABLE Input (VB-Audio Virtual Cable)".to_string(),
            ),
            (
                "cable-16ch".to_string(),
                "CABLE In 16ch (VB-Audio Virtual Cable)".to_string(),
            ),
            (
                "voicemeeter".to_string(),
                "Voicemeeter Input (VB-Audio Voicemeeter VAIO)".to_string(),
            ),
        ];

        assert_eq!(
            select_mic_candidate_id(&devices, None, "cable-input"),
            Some("cable-16ch")
        );
        assert_eq!(
            select_mic_candidate_id(&devices, None, "cable-16ch"),
            Some("cable-input")
        );
        assert_eq!(
            select_mic_candidate_id(&devices, None, "speakers"),
            Some("cable-input")
        );

        let reversed = vec![devices[1].clone(), devices[0].clone()];
        assert_eq!(
            select_mic_candidate_id(&reversed, None, "speakers"),
            Some("cable-input")
        );

        let no_16ch = vec![devices[0].clone(), devices[2].clone()];
        assert_eq!(
            select_mic_candidate_id(&no_16ch, None, "cable-input"),
            Some("voicemeeter")
        );
        assert_eq!(
            select_mic_candidate_id(&no_16ch, Some("cable-16ch"), "cable-input"),
            Some("voicemeeter")
        );
        assert_eq!(
            select_mic_candidate_id(&devices[..1], None, "cable-input"),
            None
        );
    }

    #[test]
    fn vbcable_name_variants_are_recognized() {
        assert!(is_vb_cable_input("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(is_vb_cable_input("CABLE In 16ch (VB-Audio Virtual Cable)"));
        assert!(is_vb_cable_input("cable in 16 CH (VB-Audio Virtual Cable)"));
        assert!(is_vb_cable_input("VB-Audio Virtual Cable: CABLE In16ch"));
        assert!(!is_vb_cable_input("CABLE Output (VB-Audio Virtual Cable)"));
        assert!(!is_vb_cable_input("扬声器 (Realtek(R) Audio)"));
    }
}

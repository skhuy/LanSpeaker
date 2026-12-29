use crate::state::{AppState, AudioDeviceInfo, TestToneMode};
use bytes::{BufMut, Bytes, BytesMut};
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wasapi::{
    initialize_mta, Device, DeviceEnumerator, DeviceState, Direction, SampleType, StreamMode,
    WaveFormat,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::System::Com::CLSCTX_ALL;

pub const CHANNELS: u16 = 2;
pub const PACKET_HEADER_BYTES: usize = 24;
pub const FLAG_TEST_TONE: u16 = 1 << 0;
pub const FLAG_STREAM_RESUME: u16 = 1 << 1;

pub fn encode_aud2_packet(
    seq: u32,
    stream_time_ms: f64,
    sample_rate: u32,
    flags: u16,
    pcm_f32_stereo: &[f32],
) -> Bytes {
    let mut buf = BytesMut::with_capacity(PACKET_HEADER_BYTES + pcm_f32_stereo.len() * 4);
    buf.put_slice(b"AUD2");
    buf.put_u32_le(seq);
    buf.put_f64_le(stream_time_ms);
    buf.put_u32_le(sample_rate);
    buf.put_u16_le(CHANNELS);
    buf.put_u16_le(flags);
    for &sample in pcm_f32_stereo {
        buf.put_f32_le(sample);
    }
    buf.freeze()
}

pub fn generate_test_tone_f32(
    mode: TestToneMode,
    sample_rate: u32,
    sample_cursor: &mut u64,
    out_stereo: &mut [f32],
) {
    let frames = out_stereo.len() / 2;
    let sr_f = sample_rate as f64;
    for i in 0..frames {
        let idx = *sample_cursor;
        *sample_cursor += 1;

        let t_sec = idx as f64 / sr_f;
        let (l_f, r_f) = match mode {
            TestToneMode::None => (0.0, 0.0),
            TestToneMode::Left => {
                let phase_ms = (idx % sample_rate as u64) as f64 / (sr_f / 1000.0);
                let env = pulse_envelope(phase_ms, 180.0);
                let s = (2.0 * PI * 440.0 * t_sec).sin() * 0.28 * env;
                (s, 0.0)
            }
            TestToneMode::Right => {
                let phase_ms = (idx % sample_rate as u64) as f64 / (sr_f / 1000.0);
                let env = pulse_envelope(phase_ms, 180.0);
                let s = (2.0 * PI * 587.33 * t_sec).sin() * 0.28 * env;
                (0.0, s)
            }
            TestToneMode::SyncClick => {
                let half_sec = (sample_rate / 2).max(1) as u64;
                let phase_ms = (idx % half_sec) as f64 / (sr_f / 1000.0);
                let env = pulse_envelope(phase_ms, 20.0);
                let s = (2.0 * PI * 1000.0 * t_sec).sin() * 0.38 * env;
                (s, s)
            }
        };

        out_stereo[i * 2] = l_f as f32;
        out_stereo[i * 2 + 1] = r_f as f32;
    }
}

#[inline]
fn pulse_envelope(phase_ms: f64, width_ms: f64) -> f64 {
    if phase_ms >= width_ms {
        return 0.0;
    }
    let fade = 4.0f64.min(width_ms * 0.25);
    if phase_ms < fade {
        phase_ms / fade
    } else if phase_ms > width_ms - fade {
        (width_ms - phase_ms) / fade
    } else {
        1.0
    }
}

/// Stateful 32-tap Blackman-Harris windowed-sinc low-pass FIR resampler.
/// Maintains continuous stereo history and fractional phase across chunks so there are zero seams.
pub struct SincResampler {
    ratio: f64,
    fc: f64,
    pos: f64,
    history: Vec<f32>,
}

impl SincResampler {
    const TAPS: usize = 32;
    const HALF: usize = 16;

    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        let ratio = in_rate as f64 / out_rate as f64;
        let fc = if ratio > 1.0 { 0.45 / ratio } else { 0.45 };
        // Pre-pad HALF frames of zero history so the first input sample can be centered immediately.
        let history = vec![0.0f32; Self::HALF * 2];
        Self {
            ratio,
            fc,
            pos: Self::HALF as f64,
            history,
        }
    }

    pub fn push_and_resample(&mut self, input_stereo: &[f32], out_stereo: &mut Vec<f32>) {
        self.history.extend_from_slice(input_stereo);
        let total_frames = self.history.len() / 2;
        let half = Self::HALF as isize;
        let taps_f = Self::TAPS as f64;
        let half_f = Self::HALF as f64;

        while self.pos + half_f < total_frames as f64 {
            let center = self.pos.floor() as isize;
            let frac = self.pos - center as f64;

            let mut sum_l = 0.0f64;
            let mut sum_r = 0.0f64;
            let mut w_sum = 0.0f64;

            for k in -(half - 1)..=half {
                let idx = (center + k) as usize;
                let x = k as f64 - frac;
                let u = (x + half_f) / taps_f;
                if u <= 0.0 || u >= 1.0 {
                    continue;
                }
                let w = 0.35875
                    - 0.48829 * (2.0 * PI * u).cos()
                    + 0.14128 * (4.0 * PI * u).cos()
                    - 0.01168 * (6.0 * PI * u).cos();
                let h = if x.abs() < 1e-9 {
                    2.0 * self.fc
                } else {
                    (2.0 * PI * self.fc * x).sin() / (PI * x)
                };
                let coeff = w * h;
                let l = self.history[idx * 2] as f64;
                let r = self.history[idx * 2 + 1] as f64;
                sum_l += l * coeff;
                sum_r += r * coeff;
                w_sum += coeff;
            }

            if w_sum.abs() > 1e-12 {
                out_stereo.push((sum_l / w_sum) as f32);
                out_stereo.push((sum_r / w_sum) as f32);
            } else {
                out_stereo.push(0.0);
                out_stereo.push(0.0);
            }

            self.pos += self.ratio;
        }

        let keep_from = (self.pos.floor() as usize).saturating_sub(Self::HALF - 1);
        if keep_from > 0 {
            self.history.drain(0..keep_from * 2);
            self.pos -= keep_from as f64;
        }
    }
}

fn compute_peaks_f32(stereo: &[f32]) -> (f32, f32) {
    let mut max_l = 0.0f32;
    let mut max_r = 0.0f32;
    for frame in stereo.chunks_exact(2) {
        let l = frame[0].abs();
        let r = frame[1].abs();
        if l > max_l {
            max_l = l;
        }
        if r > max_r {
            max_r = r;
        }
    }
    (max_l.min(1.0), max_r.min(1.0))
}

#[inline]
fn read_sample_f32(
    frame_bytes: &[u8],
    ch: usize,
    bytes_per_sample: usize,
    sample_type: SampleType,
) -> f32 {
    let off = ch * bytes_per_sample;
    if off + bytes_per_sample > frame_bytes.len() {
        return 0.0;
    }
    match sample_type {
        SampleType::Float => {
            if bytes_per_sample == 4 {
                let v = f32::from_le_bytes([
                    frame_bytes[off],
                    frame_bytes[off + 1],
                    frame_bytes[off + 2],
                    frame_bytes[off + 3],
                ]);
                if v.is_finite() {
                    v.clamp(-2.0, 2.0)
                } else {
                    0.0
                }
            } else if bytes_per_sample == 8 {
                let v = f64::from_le_bytes([
                    frame_bytes[off],
                    frame_bytes[off + 1],
                    frame_bytes[off + 2],
                    frame_bytes[off + 3],
                    frame_bytes[off + 4],
                    frame_bytes[off + 5],
                    frame_bytes[off + 6],
                    frame_bytes[off + 7],
                ]) as f32;
                if v.is_finite() {
                    v.clamp(-2.0, 2.0)
                } else {
                    0.0
                }
            } else {
                0.0
            }
        }
        SampleType::Int => match bytes_per_sample {
            2 => {
                let v = i16::from_le_bytes([frame_bytes[off], frame_bytes[off + 1]]);
                v as f32 / 32768.0
            }
            3 => {
                let raw = ((frame_bytes[off] as i32) << 8)
                    | ((frame_bytes[off + 1] as i32) << 16)
                    | ((frame_bytes[off + 2] as i32) << 24);
                let signed = raw >> 8;
                signed as f32 / 8_388_608.0
            }
            4 => {
                let v = i32::from_le_bytes([
                    frame_bytes[off],
                    frame_bytes[off + 1],
                    frame_bytes[off + 2],
                    frame_bytes[off + 3],
                ]);
                (v as f64 / 2_147_483_648.0) as f32
            }
            _ => 0.0,
        },
    }
}

fn decode_native_queue_to_stereo_f32(
    queue: &mut VecDeque<u8>,
    channels: usize,
    bits_per_sample: u16,
    block_align: usize,
    sample_type: SampleType,
    out_stereo: &mut Vec<f32>,
) {
    if block_align == 0 || channels == 0 {
        queue.clear();
        return;
    }
    let avail_frames = queue.len() / block_align;
    if avail_frames == 0 {
        return;
    }
    let drain_bytes = avail_frames * block_align;
    let slice = queue.make_contiguous();
    let bytes_per_sample = (bits_per_sample as usize / 8).max(1);

    out_stereo.reserve(avail_frames * 2);
    for frame in slice[..drain_bytes].chunks_exact(block_align) {
        let (l, r) = if channels == 1 {
            let s = read_sample_f32(frame, 0, bytes_per_sample, sample_type);
            (s, s)
        } else if channels >= 6 {
            // Standard normalized 5.1 / 7.1 surround downmix (FL, FR, FC, LFE, BL, BR)
            let fl = read_sample_f32(frame, 0, bytes_per_sample, sample_type);
            let fr = read_sample_f32(frame, 1, bytes_per_sample, sample_type);
            let fc = read_sample_f32(frame, 2, bytes_per_sample, sample_type);
            let bl = read_sample_f32(frame, 4, bytes_per_sample, sample_type);
            let br = read_sample_f32(frame, 5, bytes_per_sample, sample_type);
            const INV_SQRT2: f32 = 0.70710678;
            (
                (fl + INV_SQRT2 * fc + INV_SQRT2 * bl) * INV_SQRT2,
                (fr + INV_SQRT2 * fc + INV_SQRT2 * br) * INV_SQRT2,
            )
        } else {
            (
                read_sample_f32(frame, 0, bytes_per_sample, sample_type),
                read_sample_f32(frame, 1, bytes_per_sample, sample_type),
            )
        };
        out_stereo.push(l);
        out_stereo.push(r);
    }
    queue.drain(..drain_bytes);
}

fn choose_output_sample_rate(native_rate: u32) -> (u32, bool) {
    if native_rate == 44_100 || native_rate == 48_000 {
        (native_rate, false)
    } else if native_rate % 44_100 == 0 {
        (44_100, true)
    } else {
        (48_000, true)
    }
}

fn drain_f32_front(queue: &mut VecDeque<f32>, dst: &mut [f32]) {
    let n = dst.len();
    let (s1, s2) = queue.as_slices();
    if s1.len() >= n {
        dst.copy_from_slice(&s1[..n]);
    } else {
        let first = s1.len();
        dst[..first].copy_from_slice(s1);
        dst[first..].copy_from_slice(&s2[..n - first]);
    }
    queue.drain(..n);
}

#[inline]
pub fn endpoint_db_to_linear(muted: bool, scalar: f32, db: Option<f32>, max_db: Option<f32>) -> f32 {
    if muted || scalar <= 0.0001 {
        return 0.0;
    }
    if scalar >= 0.9999 {
        return 1.0;
    }
    if let Some(level_db) = db {
        let ref_max = max_db.unwrap_or(0.0);
        let rel_db = (level_db - ref_max).min(0.0);
        return 10.0_f32.powf(rel_db / 20.0).clamp(0.0, 1.0);
    }
    (scalar * scalar).clamp(0.0, 1.0)
}

pub fn apply_smooth_gain_f32(stereo_buf: &mut [f32], current_gain: &mut f32, target_gain: f32) {
    let frames = stereo_buf.len() / 2;
    if frames == 0 {
        return;
    }
    if (*current_gain - target_gain).abs() < 1e-6 {
        *current_gain = target_gain;
        if (target_gain - 1.0).abs() < 1e-6 {
            return; // 100% bit-exact pass-through
        }
        if target_gain == 0.0 {
            stereo_buf.fill(0.0);
            return;
        }
        for s in stereo_buf.iter_mut() {
            *s *= target_gain;
        }
        return;
    }

    let start = *current_gain;
    let delta = target_gain - start;
    let denom = frames as f32;
    for (i, frame) in stereo_buf.chunks_exact_mut(2).enumerate() {
        let g = start + delta * ((i + 1) as f32 / denom);
        frame[0] *= g;
        frame[1] *= g;
    }
    *current_gain = target_gain;
}

struct EndpointVolumeReader {
    ep: IAudioEndpointVolume,
    max_db: Option<f32>,
}

impl EndpointVolumeReader {
    fn from_device(device: &Device) -> Result<Self, Box<dyn std::error::Error>> {
        let ep: IAudioEndpointVolume =
            unsafe { device.as_immdevice().Activate(CLSCTX_ALL, None)? };
        let mut min_db = 0.0f32;
        let mut max_db = 0.0f32;
        let mut inc_db = 0.0f32;
        let max_opt = unsafe {
            if ep.GetVolumeRange(&mut min_db, &mut max_db, &mut inc_db).is_ok() {
                Some(max_db)
            } else {
                None
            }
        };
        Ok(Self { ep, max_db: max_opt })
    }

    fn read(&self) -> (f32, u8, bool) {
        let muted = unsafe { self.ep.GetMute().map(|b| b.as_bool()).unwrap_or(false) };
        let scalar = unsafe {
            self.ep
                .GetMasterVolumeLevelScalar()
                .unwrap_or(1.0)
                .clamp(0.0, 1.0)
        };
        let db = unsafe { self.ep.GetMasterVolumeLevel().ok() };
        let gain = endpoint_db_to_linear(muted, scalar, db, self.max_db);
        let pct = (scalar * 100.0).round().clamp(0.0, 100.0) as u8;
        (gain, pct, muted)
    }
}

#[cfg(windows)]
pub(crate) struct HighResTimerGuard;

#[cfg(windows)]
impl HighResTimerGuard {
    pub(crate) fn new() -> Self {
        #[link(name = "winmm")]
        extern "system" {
            fn timeBeginPeriod(u_period: u32) -> u32;
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentThread() -> isize;
            fn SetThreadPriority(h_thread: isize, n_priority: i32) -> i32;
        }
        unsafe {
            timeBeginPeriod(1);
            SetThreadPriority(GetCurrentThread(), 2); // THREAD_PRIORITY_HIGHEST
        }
        Self
    }
}

#[cfg(windows)]
impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        #[link(name = "winmm")]
        extern "system" {
            fn timeEndPeriod(u_period: u32) -> u32;
        }
        unsafe {
            timeEndPeriod(1);
        }
    }
}

#[cfg(not(windows))]
pub(crate) struct HighResTimerGuard;

#[cfg(not(windows))]
impl HighResTimerGuard {
    pub(crate) fn new() -> Self {
        Self
    }
}

fn enumerate_active_render_devices(enumerator: &DeviceEnumerator, default_id: &str) -> Vec<AudioDeviceInfo> {
    let mut infos = Vec::new();
    if let Ok(collection) = enumerator.get_device_collection(Direction::Render) {
        for item in &collection {
            if let Ok(dev) = item {
                if !matches!(dev.get_state(), Ok(DeviceState::Active)) {
                    continue;
                }
                let id = dev.get_id().unwrap_or_default();
                let name = dev
                    .get_friendlyname()
                    .unwrap_or_else(|_| "未知音频输出设备".to_string());
                let is_default = id == default_id;
                infos.push(AudioDeviceInfo { id, name, is_default });
            }
        }
    }
    infos
}

fn find_active_audio_device(
    enumerator: &DeviceEnumerator,
    current_id: &str,
    default_id: &str,
    skip_id: Option<&str>,
) -> Option<String> {
    let collection = enumerator.get_device_collection(Direction::Render).ok()?;
    let mut best_id: Option<String> = None;
    let mut best_peak = 0.001f32;

    for item in &collection {
        let Ok(dev) = item else { continue };
        if !matches!(dev.get_state(), Ok(DeviceState::Active)) {
            continue;
        }
        let Ok(id) = dev.get_id() else { continue };
        if id == current_id || skip_id == Some(id.as_str()) {
            continue;
        }
        let Ok(meter) = dev.get_audiometerinformation() else {
            continue;
        };
        let Ok(peak) = meter.get_peak_value() else {
            continue;
        };
        if peak > 0.001 {
            // Prefer Windows default if it is actively playing
            if id == default_id {
                return Some(id);
            }
            if peak > best_peak {
                best_peak = peak;
                best_id = Some(id);
            }
        }
    }
    best_id
}

fn pick_render_device(
    enumerator: &DeviceEnumerator,
    preferred_id: Option<&str>,
) -> Result<(Device, Vec<AudioDeviceInfo>, String, String, String), Box<dyn std::error::Error>> {
    let default_dev = enumerator.get_default_device(Direction::Render)?;
    let default_id = default_dev.get_id().unwrap_or_default();

    let mut infos = Vec::new();
    let mut matched: Option<Device> = None;

    if let Ok(collection) = enumerator.get_device_collection(Direction::Render) {
        for item in &collection {
            if let Ok(dev) = item {
                let active = matches!(dev.get_state(), Ok(DeviceState::Active));
                if !active {
                    continue;
                }
                let id = dev.get_id().unwrap_or_default();
                let name = dev
                    .get_friendlyname()
                    .unwrap_or_else(|_| "未知音频输出设备".to_string());
                let is_default = id == default_id;
                infos.push(AudioDeviceInfo {
                    id: id.clone(),
                    name,
                    is_default,
                });
                if let Some(pid) = preferred_id {
                    if id == pid {
                        matched = Some(dev);
                    }
                }
            }
        }
    }

    let chosen = matched.unwrap_or(default_dev);
    let chosen_id = chosen.get_id().unwrap_or_else(|_| default_id.clone());
    let chosen_name = chosen
        .get_friendlyname()
        .unwrap_or_else(|_| "默认音频输出设备".to_string());
    Ok((chosen, infos, chosen_name, chosen_id, default_id))
}

pub fn run_capture_loop(state: Arc<AppState>) {
    let _ = initialize_mta();
    let _timer_guard = HighResTimerGuard::new();
    let mut reload_rx = state.device_reload_tx.subscribe();
    let mut seq: u32 = 0;
    let mut tone_cursor: u64 = 0;
    let mut auto_override_id: Option<String> = None;

    loop {
        let user_preferred = state.selected_device_id.blocking_read().clone();
        let is_auto = user_preferred.is_none();
        let effective_id = user_preferred.as_deref().or(auto_override_id.as_deref());

        match capture_session(
            &state,
            effective_id,
            is_auto,
            &mut reload_rx,
            &mut seq,
            &mut tone_cursor,
        ) {
            Ok(next_override) => {
                auto_override_id = if is_auto { next_override } else { None };
            }
            Err(err) => {
                eprintln!("[audio] 音频采集会话重启: {}", err);
                auto_override_id = None;
                {
                    let mut name = state.active_device_name.blocking_write();
                    *name = format!("等待音频设备就绪 ({})", err);
                }
                state.notify_host();
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

fn initialize_loopback_native(
    device: &Device,
) -> Result<(wasapi::AudioClient, WaveFormat, bool), Box<dyn std::error::Error>> {
    let mut audio_client = device.get_iaudioclient()?;
    let mix_fmt = audio_client.get_mixformat()?;
    let mode = StreamMode::PollingShared {
        autoconvert: false,
        buffer_duration_hns: 1_000_000, // 100 ms ring buffer prevents WASAPI drops
    };

    if audio_client
        .initialize_client(&mix_fmt, Direction::Capture, mode, None)
        .is_ok()
    {
        return Ok((audio_client, mix_fmt, false));
    }

    // Fallback 1: 48 kHz 32-bit Float stereo with Windows autoconvert
    let fallback_mode = StreamMode::PollingShared {
        autoconvert: true,
        buffer_duration_hns: 1_000_000,
    };
    audio_client = device.get_iaudioclient()?;
    let fallback_48k = WaveFormat::new(32, 32, SampleType::Float, 48_000, 2, None);
    if audio_client
        .initialize_client(&fallback_48k, Direction::Capture, fallback_mode, None)
        .is_ok()
    {
        return Ok((audio_client, fallback_48k, true));
    }

    // Fallback 2: 44.1 kHz 32-bit Float stereo with Windows autoconvert
    audio_client = device.get_iaudioclient()?;
    let fallback_44k = WaveFormat::new(32, 32, SampleType::Float, 44_100, 2, None);
    audio_client.initialize_client(&fallback_44k, Direction::Capture, fallback_mode, None)?;
    Ok((audio_client, fallback_44k, true))
}

fn capture_session(
    state: &Arc<AppState>,
    preferred_id: Option<&str>,
    is_auto_mode: bool,
    reload_rx: &mut tokio::sync::watch::Receiver<u64>,
    seq: &mut u32,
    tone_cursor: &mut u64,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let enumerator = DeviceEnumerator::new()?;
    let (device, infos, chosen_name, chosen_id, startup_default_id) =
        pick_render_device(&enumerator, preferred_id)?;

    let (audio_client, active_fmt, used_autoconvert) = initialize_loopback_native(&device)?;
    let native_rate = active_fmt.get_samplespersec();
    let native_channels = active_fmt.get_nchannels() as usize;
    let bits_per_sample = active_fmt.get_bitspersample();
    let block_align = active_fmt.get_blockalign() as usize;
    let sample_type = active_fmt.get_subformat()?;

    let (out_rate, needs_resample) = choose_output_sample_rate(native_rate);
    let out_chunk_frames = (out_rate / 100) as usize; // exact 10 ms (441 or 480 frames)
    let out_chunk_floats = out_chunk_frames * 2;
    let chunk_dur_ms = (out_chunk_frames as f64) * 1000.0 / (out_rate as f64);

    let type_label = match sample_type {
        SampleType::Float => "Float",
        SampleType::Int => "PCM",
    };
    let mode_label = if used_autoconvert {
        format!("{} Hz -> {} Hz (系统转换)", native_rate, out_rate)
    } else if needs_resample {
        format!(
            "原生 {} Hz · {}-bit {} · {}ch → {} Hz Sinc 高精度重采样",
            native_rate, bits_per_sample, type_label, native_channels, out_rate
        )
    } else {
        format!(
            "原生 {} Hz · {}-bit {} · {}ch → 无损直通",
            native_rate, bits_per_sample, type_label, native_channels
        )
    };

    {
        let mut list = state.available_devices.blocking_write();
        *list = infos;
    }
    {
        let mut active = state.active_device_name.blocking_write();
        *active = chosen_name.clone();
    }
    let capture_device_changed = {
        let mut cap_id = state.active_capture_device_id.blocking_write();
        let changed = cap_id.as_str() != chosen_id.as_str();
        if changed {
            *cap_id = chosen_id.clone();
        }
        changed
    };
    if capture_device_changed {
        // The microphone render thread avoids the device being captured to
        // prevent feedback. Tell it to re-run auto selection immediately when
        // this session switches the capture endpoint (including startup).
        let next_mic = *state.mic_reload_tx.borrow() + 1;
        let _ = state.mic_reload_tx.send(next_mic);
    }
    {
        let mut fmt_str = state.active_audio_format.blocking_write();
        *fmt_str = mode_label.clone();
    }
    state.notify_host();
    println!("[audio] 已挂载采集: {} | {}", chosen_name, mode_label);

    let capture_client = audio_client.get_audiocaptureclient()?;
    let mut raw_queue: VecDeque<u8> = VecDeque::with_capacity(block_align * native_rate as usize / 5);
    let mut decoded_stereo: Vec<f32> = Vec::with_capacity(4096);
    let mut resampled_queue: VecDeque<f32> = VecDeque::with_capacity(out_chunk_floats * 16);
    let mut resampled_scratch: Vec<f32> = Vec::with_capacity(4096);
    let mut resampler = if needs_resample {
        Some(SincResampler::new(native_rate, out_rate))
    } else {
        None
    };

    let mut chunk_buf = vec![0.0f32; out_chunk_floats];
    let mut stream_time_ms: Option<f64> = None;
    let mut last_emit_wall = Instant::now();
    let mut last_sound_wall = Instant::now();
    let mut last_monitor_check = Instant::now();
    let mut last_enum_refresh = Instant::now();
    let mut last_meter_decay = Instant::now();
    let mut last_vol_poll = Instant::now();
    let mut discontinuity_seen = false;

    let mut ep_vol_dev_id = startup_default_id.clone();
    let mut ep_vol = enumerator
        .get_default_device(Direction::Render)
        .ok()
        .and_then(|d| EndpointVolumeReader::from_device(&d).ok());
    let mut current_sys_gain = if let Some(ref reader) = ep_vol {
        let (g, pct, muted) = reader.read();
        state.set_system_volume(pct, muted);
        if state.get_follow_system_volume() {
            g
        } else {
            1.0
        }
    } else {
        1.0
    };

    audio_client.start_stream()?;

    loop {
        if reload_rx.has_changed().unwrap_or(false) {
            let _ = reload_rx.borrow_and_update();
            let _ = audio_client.stop_stream();
            return Ok(None);
        }

        // Poll every 2ms (accurate 1ms timer resolution) and drain ALL available WASAPI packets
        std::thread::sleep(Duration::from_millis(2));

        loop {
            match capture_client.get_next_packet_size()? {
                Some(frames) if frames > 0 => {
                    let info = capture_client.read_from_device_to_deque(&mut raw_queue)?;
                    if info.flags.data_discontinuity {
                        discontinuity_seen = true;
                    }
                }
                _ => break,
            }
        }

        if !raw_queue.is_empty() {
            decoded_stereo.clear();
            decode_native_queue_to_stereo_f32(
                &mut raw_queue,
                native_channels,
                bits_per_sample,
                block_align,
                sample_type,
                &mut decoded_stereo,
            );
            if !decoded_stereo.is_empty() {
                if let Some(ref mut rs) = resampler {
                    resampled_scratch.clear();
                    rs.push_and_resample(&decoded_stereo, &mut resampled_scratch);
                    resampled_queue.extend(resampled_scratch.iter().copied());
                } else {
                    resampled_queue.extend(decoded_stereo.iter().copied());
                }
            }
        }

        let active_tone = state.get_test_tone();
        let mut emitted = false;

        while resampled_queue.len() >= out_chunk_floats {
            drain_f32_front(&mut resampled_queue, &mut chunk_buf);

            let mut flags = 0u16;
            if discontinuity_seen {
                flags |= FLAG_STREAM_RESUME;
                discontinuity_seen = false;
            }
            if active_tone != TestToneMode::None {
                generate_test_tone_f32(active_tone, out_rate, tone_cursor, &mut chunk_buf);
                flags |= FLAG_TEST_TONE;
                let (pl, pr) = compute_peaks_f32(&chunk_buf);
                state.set_peaks(pl, pr);
            } else {
                // Track pre-gain peak so muting Windows doesn't trigger false auto-switch
                let (pre_pl, pre_pr) = compute_peaks_f32(&chunk_buf);
                if pre_pl > 0.0003 || pre_pr > 0.0003 {
                    last_sound_wall = Instant::now();
                }

                let target_gain = if let Some(ref reader) = ep_vol {
                    let (g, pct, muted) = reader.read();
                    state.set_system_volume(pct, muted);
                    if state.get_follow_system_volume() {
                        g
                    } else {
                        1.0
                    }
                } else {
                    1.0
                };
                apply_smooth_gain_f32(&mut chunk_buf, &mut current_sys_gain, target_gain);

                let (pl, pr) = compute_peaks_f32(&chunk_buf);
                state.set_peaks(pl, pr);
            }

            let wall_now = state.now_ms();
            let ts = match stream_time_ms {
                Some(prev) if last_emit_wall.elapsed() <= Duration::from_millis(80) => {
                    let mut next = prev + chunk_dur_ms;
                    next += (wall_now - next) * 0.002;
                    next
                }
                _ => {
                    flags |= FLAG_STREAM_RESUME;
                    wall_now
                }
            };
            stream_time_ms = Some(ts);

            *seq = seq.wrapping_add(1);
            let pkt = encode_aud2_packet(*seq, ts, out_rate, flags, &chunk_buf);
            let _ = state.audio_tx.send(pkt);
            last_emit_wall = Instant::now();
            emitted = true;
        }

        if !emitted
            && active_tone != TestToneMode::None
            && last_emit_wall.elapsed() >= Duration::from_millis(10)
        {
            generate_test_tone_f32(active_tone, out_rate, tone_cursor, &mut chunk_buf);
            let (pl, pr) = compute_peaks_f32(&chunk_buf);
            state.set_peaks(pl, pr);

            let wall_now = state.now_ms();
            let mut flags = FLAG_TEST_TONE;
            let ts = match stream_time_ms {
                Some(prev) if last_emit_wall.elapsed() <= Duration::from_millis(80) => {
                    let mut next = prev + chunk_dur_ms;
                    next += (wall_now - next) * 0.002;
                    next
                }
                _ => {
                    flags |= FLAG_STREAM_RESUME;
                    wall_now
                }
            };
            stream_time_ms = Some(ts);

            *seq = seq.wrapping_add(1);
            let pkt = encode_aud2_packet(*seq, ts, out_rate, flags, &chunk_buf);
            let _ = state.audio_tx.send(pkt);
            last_emit_wall = Instant::now();
        } else if !emitted && last_meter_decay.elapsed() >= Duration::from_millis(80) {
            let (pl, pr) = state.get_peaks();
            state.set_peaks(pl * 0.65, pr * 0.65);
            last_meter_decay = Instant::now();
        }

        if last_vol_poll.elapsed() >= Duration::from_millis(200) {
            last_vol_poll = Instant::now();
            if let Ok(cur_def) = enumerator.get_default_device(Direction::Render) {
                let cur_def_id = cur_def.get_id().unwrap_or_default();
                if cur_def_id != ep_vol_dev_id {
                    ep_vol_dev_id = cur_def_id;
                    ep_vol = EndpointVolumeReader::from_device(&cur_def).ok();
                }
            }
            if let Some(ref reader) = ep_vol {
                let (_g, pct, muted) = reader.read();
                state.set_system_volume(pct, muted);
            }
        }

        // Auto-follow Windows default device changes & switch to any actively playing audio device
        if is_auto_mode && last_monitor_check.elapsed() >= Duration::from_millis(350) {
            last_monitor_check = Instant::now();
            if let Ok(cur_def) = enumerator.get_default_device(Direction::Render) {
                let cur_def_id = cur_def.get_id().unwrap_or_default();
                if !cur_def_id.is_empty() && cur_def_id != startup_default_id {
                    let _ = audio_client.stop_stream();
                    return Ok(None);
                }
                if active_tone == TestToneMode::None
                    && last_sound_wall.elapsed() >= Duration::from_millis(450)
                {
                    let mic_skip = state.active_mic_device_id.blocking_read().clone();
                    if let Some(active_id) = find_active_audio_device(
                        &enumerator,
                        &chosen_id,
                        &cur_def_id,
                        mic_skip.as_deref(),
                    ) {
                        let _ = audio_client.stop_stream();
                        return Ok(Some(active_id));
                    }
                }
            }
        }

        // Periodically refresh available render devices list when silent
        if last_enum_refresh.elapsed() >= Duration::from_secs(3) {
            last_enum_refresh = Instant::now();
            if let Ok(cur_def) = enumerator.get_default_device(Direction::Render) {
                let cur_def_id = cur_def.get_id().unwrap_or_default();
                let updated = enumerate_active_render_devices(&enumerator, &cur_def_id);
                if !updated.is_empty() {
                    let mut list = state.available_devices.blocking_write();
                    *list = updated;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aud2_packet_layout() {
        let payload = vec![0.25f32; 960];
        let pkt = encode_aud2_packet(42, 1234.5, 48_000, FLAG_TEST_TONE, &payload);
        assert_eq!(pkt.len(), PACKET_HEADER_BYTES + 960 * 4);
        assert_eq!(&pkt[0..4], b"AUD2");
        assert_eq!(u32::from_le_bytes(pkt[4..8].try_into().unwrap()), 42);
        assert!((f64::from_le_bytes(pkt[8..16].try_into().unwrap()) - 1234.5).abs() < 1e-9);
        assert_eq!(u32::from_le_bytes(pkt[16..20].try_into().unwrap()), 48_000);
        assert_eq!(u16::from_le_bytes(pkt[20..22].try_into().unwrap()), 2);
        assert_eq!(
            u16::from_le_bytes(pkt[22..24].try_into().unwrap()),
            FLAG_TEST_TONE
        );
        let first_sample = f32::from_le_bytes(pkt[24..28].try_into().unwrap());
        assert!((first_sample - 0.25).abs() < 1e-7);
    }

    #[test]
    fn test_tone_channel_isolation_and_sync() {
        let mut buf = vec![0.0f32; 960];

        let mut cursor = 240u64;
        generate_test_tone_f32(TestToneMode::Left, 48_000, &mut cursor, &mut buf);
        let mut max_l = 0.0f32;
        let mut max_r = 0.0f32;
        for f in buf.chunks_exact(2) {
            max_l = max_l.max(f[0].abs());
            max_r = max_r.max(f[1].abs());
        }
        assert!(max_l > 0.1);
        assert_eq!(max_r, 0.0);

        cursor = 240u64;
        generate_test_tone_f32(TestToneMode::Right, 48_000, &mut cursor, &mut buf);
        max_l = 0.0;
        max_r = 0.0;
        for f in buf.chunks_exact(2) {
            max_l = max_l.max(f[0].abs());
            max_r = max_r.max(f[1].abs());
        }
        assert_eq!(max_l, 0.0);
        assert!(max_r > 0.1);

        cursor = 200u64;
        generate_test_tone_f32(TestToneMode::SyncClick, 48_000, &mut cursor, &mut buf);
        let mut max_sync = 0.0f32;
        for f in buf.chunks_exact(2) {
            assert_eq!(f[0], f[1]);
            max_sync = max_sync.max(f[0].abs());
        }
        assert!(max_sync > 0.1);
    }

    #[test]
    fn sinc_resampler_hifi_96k_to_48k_and_192k_to_48k() {
        for &in_rate in &[96_000u32, 192_000u32] {
            let out_rate = 48_000u32;
            let mut rs = SincResampler::new(in_rate, out_rate);
            let mut out = Vec::new();
            let chunk_in_frames = (in_rate / 100) as usize; // 10ms chunks
            let mut in_idx = 0usize;

            // Feed 10 chunks (100 ms) of pure 1 kHz stereo sine across chunk boundaries
            for _ in 0..10 {
                let mut chunk = Vec::with_capacity(chunk_in_frames * 2);
                for _ in 0..chunk_in_frames {
                    let t = in_idx as f64 / in_rate as f64;
                    let s_l = (2.0 * PI * 1000.0 * t).sin() as f32;
                    let s_r = (2.0 * PI * 1000.0 * t).cos() as f32;
                    chunk.push(s_l);
                    chunk.push(s_r);
                    in_idx += 1;
                }
                rs.push_and_resample(&chunk, &mut out);
            }

            let out_frames = out.len() / 2;
            assert!(out_frames >= 4500, "expected >= 4500 frames, got {}", out_frames);

            // Skip initial 32 frames of filter warm-up; verify zero chunk-boundary glitch & <0.005 error
            let mut max_err = 0.0f64;
            for i in 32..out_frames {
                let t = i as f64 / out_rate as f64;
                let exp_l = (2.0 * PI * 1000.0 * t).sin();
                let exp_r = (2.0 * PI * 1000.0 * t).cos();
                let err_l = (out[i * 2] as f64 - exp_l).abs();
                let err_r = (out[i * 2 + 1] as f64 - exp_r).abs();
                max_err = max_err.max(err_l).max(err_r);
            }
            assert!(
                max_err < 0.005,
                "in_rate={} max_err={} exceeded 0.005",
                in_rate,
                max_err
            );
        }
    }

    #[test]
    fn endpoint_db_to_linear_curve() {
        assert_eq!(endpoint_db_to_linear(true, 0.8, Some(-5.0), Some(0.0)), 0.0);
        assert_eq!(endpoint_db_to_linear(false, 0.0, Some(-60.0), Some(0.0)), 0.0);
        assert_eq!(endpoint_db_to_linear(false, 1.0, Some(0.0), Some(0.0)), 1.0);

        // -20 dB relative to max_db=0 should equal 0.1 linear
        let g20 = endpoint_db_to_linear(false, 0.5, Some(-20.0), Some(0.0));
        assert!((g20 - 0.1).abs() < 1e-4, "g20={}", g20);

        // Device with +12 dB max_db at -8 dB -> rel -20 dB -> 0.1 linear
        let g_max12 = endpoint_db_to_linear(false, 0.5, Some(-8.0), Some(12.0));
        assert!((g_max12 - 0.1).abs() < 1e-4, "g_max12={}", g_max12);

        // Fallback when dB unavailable
        let g_fb = endpoint_db_to_linear(false, 0.5, None, None);
        assert!((g_fb - 0.25).abs() < 1e-6);
    }

    #[test]
    fn smooth_gain_ramp_no_step() {
        let mut buf = vec![1.0f32; 960]; // 480 stereo frames of 1.0
        let mut cur = 1.0f32;
        apply_smooth_gain_f32(&mut buf, &mut cur, 0.0);
        assert_eq!(cur, 0.0);
        assert!(buf[0] < 1.0 && buf[0] > 0.99);
        assert!((buf[958] - 0.0).abs() < 1e-6);
        for i in 1..480 {
            let delta = (buf[i * 2] - buf[(i - 1) * 2]).abs();
            assert!(delta < 0.005, "step delta {} too large", delta);
        }
    }
}

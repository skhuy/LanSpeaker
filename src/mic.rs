use crate::audio::HighResTimerGuard;
use crate::state::{AppState, MicClientBuffer};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wasapi::{
    initialize_mta, Device, DeviceEnumerator, DeviceState, Direction, SampleType, StreamMode,
    WaveFormat,
};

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
                continue;
            }
            let in_rate = buf.sample_rate.max(8_000);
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

fn is_virtual_mic_cable(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("cable input")
        || lower.contains("voicemeeter vaio3")
        || lower.contains("voicemeeter aux")
        || lower.contains("voicemeeter input")
}

fn pick_mic_render_device(
    enumerator: &DeviceEnumerator,
    preferred_id: Option<&str>,
    avoid_capture_id: &str,
) -> Option<(Device, String, String)> {
    let collection = enumerator.get_device_collection(Direction::Render).ok()?;
    let mut virtual_candidate: Option<(Device, String, String)> = None;

    for item in &collection {
        let Ok(dev) = item else { continue };
        if !matches!(dev.get_state(), Ok(DeviceState::Active)) {
            continue;
        }
        let Ok(id) = dev.get_id() else { continue };
        let name = dev
            .get_friendlyname()
            .unwrap_or_else(|_| "未知输出设备".to_string());

        if let Some(pid) = preferred_id {
            if id == pid {
                return Some((dev, id, name));
            }
        } else if id != avoid_capture_id && is_virtual_mic_cable(&name) && virtual_candidate.is_none()
        {
            virtual_candidate = Some((dev, id, name));
        }
    }

    virtual_candidate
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
            *active_name = "未指定输出通道（请安装 VB-Cable 或在下方选择输出设备）".to_string();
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
        if avail_space == 0 {
            continue;
        }
        let target_frames = avail_space.min(mix_mono.len());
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

        let state = AppState::new(8765, 8766, PathBuf::from("unused.json"), AppConfig::default());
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
}

use crate::config::ChannelMode;
use crate::mic::{parse_mic1_packet, push_mic_samples};
use crate::net::{discover_lan_ips, render_qr_svg};
use crate::state::{AppState, ClientSession, HostSnapshot, TestToneMode};
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{ConnectInfo, Path, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};

const RECEIVER_HTML: &str = include_str!("../web/receiver.html");
const HOST_HTML: &str = include_str!("../web/host.html");
const PCM_WORKLET_JS: &str = include_str!("../web/pcm-worklet.js");
const MIC_WORKLET_JS: &str = include_str!("../web/mic-worklet.js");
const MANIFEST_JSON: &str = include_str!("../web/manifest.json");
const ICON_SVG: &str = include_str!("../web/icon.svg");

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(serve_receiver))
        .route("/host", get(serve_host))
        .route("/pcm-worklet.js", get(serve_worklet))
        .route("/mic-worklet.js", get(serve_mic_worklet))
        .route("/manifest.json", get(serve_manifest))
        .route("/icon.svg", get(serve_icon))
        .route("/api/info", get(api_info))
        .route("/api/android-pairing", get(api_android_pairing))
        .route("/api/global", post(api_update_global))
        .route("/api/mic/install-vbcable", post(api_install_vbcable))
        .route("/api/devices/{id}", post(api_update_device))
        .route("/ws/audio", get(ws_audio_upgrade))
        .route("/ws/host", get(ws_host_upgrade))
        .with_state(state)
}

async fn serve_receiver() -> Html<&'static str> {
    Html(RECEIVER_HTML)
}

async fn serve_host() -> Html<&'static str> {
    Html(HOST_HTML)
}

async fn serve_worklet() -> Response {
    (
        [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
        PCM_WORKLET_JS,
    )
        .into_response()
}

async fn serve_mic_worklet() -> Response {
    (
        [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
        MIC_WORKLET_JS,
    )
        .into_response()
}

async fn serve_manifest() -> Response {
    (
        [(header::CONTENT_TYPE, "application/manifest+json; charset=utf-8")],
        MANIFEST_JSON,
    )
        .into_response()
}

async fn serve_icon() -> Response {
    (
        [(header::CONTENT_TYPE, "image/svg+xml; charset=utf-8")],
        ICON_SVG,
    )
        .into_response()
}

#[derive(Serialize)]
struct ApiInfoResponse {
    primary_url: String,
    https_url: String,
    https_port: u16,
    host_url: String,
    urls: Vec<String>,
    qr_svg: String,
    https_qr_svg: String,
    snapshot: HostSnapshot,
}

async fn api_info(State(state): State<Arc<AppState>>) -> Json<ApiInfoResponse> {
    let ips = discover_lan_ips();
    let urls: Vec<String> = ips
        .iter()
        .map(|ip| format!("http://{}:{}", ip, state.port))
        .collect();
    let primary_ip = ips
        .first()
        .cloned()
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let primary_url = format!("http://{}:{}", primary_ip, state.port);
    let https_url = format!("https://{}:{}", primary_ip, state.https_port);
    let host_url = format!("http://127.0.0.1:{}/host", state.port);
    let qr_svg = render_qr_svg(&primary_url);
    let https_qr_svg = render_qr_svg(&https_url);
    let snapshot = state.snapshot().await;

    Json(ApiInfoResponse {
        primary_url,
        https_url,
        https_port: state.https_port,
        host_url,
        urls,
        qr_svg,
        https_qr_svg,
        snapshot,
    })
}

#[derive(Serialize)]
struct AndroidPairingOption {
    ip: String,
    link: String,
    qr_svg: String,
}

async fn api_android_pairing(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let host = headers.get(header::HOST).and_then(|value| value.to_str().ok());
    let local_hosts = [format!("127.0.0.1:{}", state.port), format!("localhost:{}", state.port)];
    if !peer.ip().is_loopback() || !local_hosts.iter().any(|local| Some(local.as_str()) == host) {
        return (StatusCode::FORBIDDEN, "请在电脑本机打开 LanSpeaker 主控台").into_response();
    }
    let Some(pairing) = state.android_pairing.get() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "HTTPS 服务未启动，请检查端口占用后重启 LanSpeaker").into_response();
    };
    let options: Vec<_> = discover_lan_ips()
        .into_iter()
        .filter(|ip| ip != "127.0.0.1" && pairing.certificate_ips.contains(ip))
        .map(|ip| {
            let link = format!("https://{ip}:{}/#sha256={}", state.https_port, pairing.fingerprint);
            let qr_svg = render_qr_svg(&link);
            AndroidPairingOption { ip, link, qr_svg }
        })
        .collect();
    if options.is_empty() {
        return (StatusCode::SERVICE_UNAVAILABLE, "请先连接局域网，再重启 LanSpeaker 以更新配对地址").into_response();
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(options)).into_response()
}

#[derive(Deserialize)]
struct GlobalUpdateReq {
    global_latency_ms: Option<u32>,
    test_tone: Option<TestToneMode>,
    selected_device_id: Option<String>,
    follow_system_volume: Option<bool>,
    mic_enabled: Option<bool>,
    mic_muted: Option<bool>,
    mic_master_gain: Option<f32>,
    mic_output_device_id: Option<String>,
    auto_install_vbcable: Option<bool>,
}

async fn api_install_vbcable(State(state): State<Arc<AppState>>) -> Json<HostSnapshot> {
    crate::mic::spawn_vbcable_install(state.clone());
    Json(state.snapshot().await)
}

async fn api_update_global(
    State(state): State<Arc<AppState>>,
    Json(req): Json<GlobalUpdateReq>,
) -> Json<HostSnapshot> {
    let mut dirty = false;
    let mut latency_changed = false;
    let prev_mic_enabled = state.get_mic_enabled();
    if let Some(lat) = req.global_latency_ms {
        let clamped = lat.clamp(15, 200);
        state.global_latency_ms.store(clamped, Ordering::Relaxed);
        latency_changed = true;
        dirty = true;
    }

    if let Some(follow) = req.follow_system_volume {
        state.follow_system_volume.store(follow, Ordering::Relaxed);
        dirty = true;
    }

    if let Some(enabled) = req.mic_enabled {
        state.mic_enabled.store(enabled, Ordering::Relaxed);
        dirty = true;
        if enabled && !prev_mic_enabled && req.auto_install_vbcable.unwrap_or(true) {
            let has_vbcable = state
                .available_devices
                .read()
                .await
                .iter()
                .any(|d| crate::mic::is_vb_cable_input(&d.name));
            if !has_vbcable {
                crate::mic::spawn_vbcable_install(state.clone());
            }
        }
    }

    if let Some(muted) = req.mic_muted {
        state.mic_muted.store(muted, Ordering::Relaxed);
        dirty = true;
    }

    if let Some(gain) = req.mic_master_gain {
        state.set_mic_master_gain(gain);
        dirty = true;
    }

    if let Some(tone) = req.test_tone {
        state.set_test_tone(tone);
    }

    let mut device_changed = false;
    if let Some(raw_dev) = req.selected_device_id {
        let trimmed = raw_dev.trim();
        let clean = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        let mut guard = state.selected_device_id.write().await;
        if *guard != clean {
            *guard = clean;
            device_changed = true;
            dirty = true;
        }
    }

    let mut mic_device_changed = false;
    if let Some(raw_mic_dev) = req.mic_output_device_id {
        let trimmed = raw_mic_dev.trim();
        let clean = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        let mut guard = state.mic_output_device_id.write().await;
        if *guard != clean {
            *guard = clean;
            mic_device_changed = true;
            dirty = true;
        }
    }

    if dirty {
        let lat = state.get_global_latency_ms();
        let follow = state.get_follow_system_volume();
        let dev = state.selected_device_id.read().await.clone();
        let mic_enabled = state.get_mic_enabled();
        let mic_muted = state.get_mic_muted();
        let mic_gain = state.get_mic_master_gain();
        let mic_dev = state.mic_output_device_id.read().await.clone();
        state.save_global_config(lat, follow, dev, mic_enabled, mic_muted, mic_gain, mic_dev);
    }

    if device_changed {
        let next = *state.device_reload_tx.borrow() + 1;
        let _ = state.device_reload_tx.send(next);
    }

    if mic_device_changed {
        let next = *state.mic_reload_tx.borrow() + 1;
        let _ = state.mic_reload_tx.send(next);
    }

    if latency_changed {
        let lat = state.get_global_latency_ms();
        let clients = state.clients.read().await;
        for client in clients.values() {
            let msg = serde_json::json!({
                "type": "config",
                "config": client.settings,
                "globalLatencyMs": lat
            });
            let _ = client.cmd_tx.send(msg.to_string());
        }
    }

    state.notify_host();
    Json(state.snapshot().await)
}

#[derive(Deserialize)]
struct DeviceUpdateReq {
    name: Option<String>,
    channel_mode: Option<ChannelMode>,
    volume: Option<f32>,
    muted: Option<bool>,
    offset_ms: Option<f64>,
    mic_gain: Option<f32>,
    mic_muted: Option<bool>,
}

async fn api_update_device(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<DeviceUpdateReq>,
) -> Result<Json<HostSnapshot>, StatusCode> {
    let lat = state.get_global_latency_ms();
    let updated_msg;
    {
        let mut clients = state.clients.write().await;
        let client = clients.get_mut(&id).ok_or(StatusCode::NOT_FOUND)?;
        if let Some(name) = req.name {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                client.name = trimmed.chars().take(40).collect();
                client.settings.name = client.name.clone();
            }
        }
        if let Some(ch) = req.channel_mode {
            client.settings.channel_mode = ch;
        }
        if let Some(vol) = req.volume {
            client.settings.volume = vol.clamp(0.0, 2.5);
        }
        if let Some(muted) = req.muted {
            client.settings.muted = muted;
        }
        if let Some(off) = req.offset_ms {
            client.settings.offset_ms = off.clamp(-200.0, 200.0);
        }
        if let Some(mg) = req.mic_gain {
            client.settings.mic_gain = mg.clamp(0.0, 2.0);
        }
        if let Some(mm) = req.mic_muted {
            client.settings.mic_muted = mm;
        }
        state.save_device_settings(&id, &client.settings);
        updated_msg = serde_json::json!({
            "type": "config",
            "config": client.settings,
            "globalLatencyMs": lat
        })
        .to_string();
        let _ = client.cmd_tx.send(updated_msg);
    }

    state.notify_host();
    Ok(Json(state.snapshot().await))
}

async fn ws_audio_upgrade(
    ws: WebSocketUpgrade,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
) -> Response {
    ws.on_upgrade(move |socket| handle_audio_socket(socket, addr, state))
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientIncoming {
    Hello {
        #[serde(rename = "deviceId")]
        device_id: Option<String>,
        name: Option<String>,
        ua: Option<String>,
        #[serde(rename = "outputLatencyMs")]
        output_latency_ms: Option<f64>,
    },
    Ping {
        t0: f64,
    },
    Stats {
        #[serde(rename = "rttMs")]
        rtt_ms: Option<f64>,
        #[serde(rename = "jitterMs")]
        jitter_ms: Option<f64>,
        #[serde(rename = "bufferMs")]
        buffer_ms: Option<f64>,
        #[serde(rename = "driftMs")]
        drift_ms: Option<f64>,
        underruns: Option<u64>,
        playing: Option<bool>,
        #[serde(rename = "outputLatencyMs")]
        output_latency_ms: Option<f64>,
    },
    ClientConfig {
        channel_mode: Option<ChannelMode>,
        volume: Option<f32>,
        muted: Option<bool>,
    },
    MicState {
        active: bool,
    },
}

fn friendly_device_name(ua: &str) -> String {
    let lower = ua.to_lowercase();
    if lower.contains("iphone") {
        "iPhone 音响".to_string()
    } else if lower.contains("ipad") {
        "iPad 音响".to_string()
    } else if lower.contains("android") {
        "安卓手机音响".to_string()
    } else if lower.contains("macintosh") {
        "Mac 音响".to_string()
    } else if lower.contains("windows") {
        "Windows 电脑音响".to_string()
    } else {
        "无线音响设备".to_string()
    }
}

async fn handle_audio_socket(socket: WebSocket, addr: SocketAddr, state: Arc<AppState>) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<String>();
    let mut audio_rx = state.audio_tx.subscribe();
    let conn_seq = state.next_conn_seq();

    let mut device_id = format!("dev-{}", conn_seq);
    let ip = addr.ip().to_string();

    // Register initial anonymous session in memory only; hello updates ID & saved settings
    let default_settings = crate::config::DeviceSettings::default();
    {
        let mut clients = state.clients.write().await;
        clients.insert(
            device_id.clone(),
            ClientSession {
                id: device_id.clone(),
                conn_seq,
                name: default_settings.name.clone(),
                ua: String::new(),
                ip: ip.clone(),
                playing: false,
                rtt_ms: 0.0,
                jitter_ms: 0.0,
                buffer_ms: 0.0,
                drift_ms: 0.0,
                underruns: 0,
                output_latency_ms: 0.0,
                mic_active: false,
                mic_peak: 0.0,
                settings: default_settings,
                cmd_tx: cmd_tx.clone(),
            },
        );
    }

    let writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                maybe_cmd = cmd_rx.recv() => {
                    match maybe_cmd {
                        Some(txt) => {
                            if ws_tx.send(Message::Text(txt.into())).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                pkt_res = audio_rx.recv() => {
                    match pkt_res {
                        Ok(pkt) => {
                            if ws_tx.send(Message::Binary(pkt)).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            // Slow mobile Wi-Fi client: drop lagged frames rather than buffering latency
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    while let Some(Ok(msg)) = ws_rx.next().await {
        match msg {
            Message::Text(txt) => {
                let Ok(parsed) = serde_json::from_str::<ClientIncoming>(&txt) else {
                    continue;
                };
                match parsed {
                    ClientIncoming::Hello {
                        device_id: maybe_id,
                        name,
                        ua,
                        output_latency_ms,
                    } => {
                        let ua_str = ua.unwrap_or_default();
                        let clean_id: String = maybe_id
                            .unwrap_or_else(|| device_id.clone())
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                            .take(48)
                            .collect();
                        let new_id = if clean_id.is_empty() {
                            device_id.clone()
                        } else {
                            clean_id
                        };

                        let fallback_name = name
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| friendly_device_name(&ua_str));
                        let settings = state.get_or_create_device_settings(&new_id, &fallback_name);

                        {
                            let mut clients = state.clients.write().await;
                            if new_id != device_id {
                                clients.remove(&device_id);
                                device_id = new_id.clone();
                            }
                            clients.insert(
                                device_id.clone(),
                                ClientSession {
                                    id: device_id.clone(),
                                    conn_seq,
                                    name: settings.name.clone(),
                                    ua: ua_str,
                                    ip: ip.clone(),
                                    playing: false,
                                    rtt_ms: 0.0,
                                    jitter_ms: 0.0,
                                    buffer_ms: 0.0,
                                    drift_ms: 0.0,
                                    underruns: 0,
                                    output_latency_ms: output_latency_ms.unwrap_or(0.0),
                                    mic_active: false,
                                    mic_peak: 0.0,
                                    settings: settings.clone(),
                                    cmd_tx: cmd_tx.clone(),
                                },
                            );
                        }

                        let init_msg = serde_json::json!({
                            "type": "init",
                            "deviceId": device_id,
                            "config": settings,
                            "globalLatencyMs": state.get_global_latency_ms(),
                            "httpsPort": state.https_port,
                            "serverNowMs": state.now_ms(),
                        });
                        let _ = cmd_tx.send(init_msg.to_string());
                        state.notify_host();
                    }
                    ClientIncoming::Ping { t0 } => {
                        let pong = serde_json::json!({
                            "type": "pong",
                            "t0": t0,
                            "tServer": state.now_ms(),
                        });
                        let _ = cmd_tx.send(pong.to_string());
                    }
                    ClientIncoming::Stats {
                        rtt_ms,
                        jitter_ms,
                        buffer_ms,
                        drift_ms,
                        underruns,
                        playing,
                        output_latency_ms,
                    } => {
                        let mut clients = state.clients.write().await;
                        if let Some(c) = clients.get_mut(&device_id) {
                            if let Some(v) = rtt_ms {
                                c.rtt_ms = v;
                            }
                            if let Some(v) = jitter_ms {
                                c.jitter_ms = v;
                            }
                            if let Some(v) = buffer_ms {
                                c.buffer_ms = v;
                            }
                            if let Some(v) = drift_ms {
                                c.drift_ms = v;
                            }
                            if let Some(v) = underruns {
                                c.underruns = v;
                            }
                            if let Some(v) = playing {
                                c.playing = v;
                            }
                            if let Some(v) = output_latency_ms {
                                c.output_latency_ms = v;
                            }
                        }
                    }
                    ClientIncoming::ClientConfig {
                        channel_mode,
                        volume,
                        muted,
                    } => {
                        let lat = state.get_global_latency_ms();
                        let mut clients = state.clients.write().await;
                        if let Some(c) = clients.get_mut(&device_id) {
                            if let Some(ch) = channel_mode {
                                c.settings.channel_mode = ch;
                            }
                            if let Some(vol) = volume {
                                c.settings.volume = vol.clamp(0.0, 2.5);
                            }
                            if let Some(m) = muted {
                                c.settings.muted = m;
                            }
                            state.save_device_settings(&device_id, &c.settings);
                            let msg = serde_json::json!({
                                "type": "config",
                                "config": c.settings,
                                "globalLatencyMs": lat,
                            });
                            let _ = cmd_tx.send(msg.to_string());
                        }
                        drop(clients);
                        state.notify_host();
                    }
                    ClientIncoming::MicState { active } => {
                        let was_active = {
                            let mut clients = state.clients.write().await;
                            let prev = clients.get(&device_id).map(|c| c.mic_active).unwrap_or(false);
                            if let Some(c) = clients.get_mut(&device_id) {
                                c.mic_active = active;
                                if !active {
                                    c.mic_peak = 0.0;
                                }
                            }
                            prev
                        };
                        if !active {
                            let mut map = state.mic_buffers.lock().unwrap();
                            map.remove(&device_id);
                        } else if !was_active {
                            maybe_auto_enable_mic(&state).await;
                        }
                        state.notify_host();
                    }
                }
            }
            Message::Binary(bin) => {
                if let Some((_seq, sr, _ch, mono)) = parse_mic1_packet(&bin) {
                    let peak = push_mic_samples(&state, &device_id, sr, &mono);
                    let was_active = {
                        let mut clients = state.clients.write().await;
                        let prev = clients.get(&device_id).map(|c| c.mic_active).unwrap_or(false);
                        if let Some(c) = clients.get_mut(&device_id) {
                            c.mic_active = true;
                            c.mic_peak = peak;
                        }
                        prev
                    };
                    if !was_active {
                        maybe_auto_enable_mic(&state).await;
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    writer.abort();
    {
        let mut map = state.mic_buffers.lock().unwrap();
        map.remove(&device_id);
    }
    {
        let mut clients = state.clients.write().await;
        if let Some(existing) = clients.get(&device_id) {
            if existing.conn_seq == conn_seq {
                clients.remove(&device_id);
            }
        }
    }
    state.notify_host();
}

async fn maybe_auto_enable_mic(state: &AppState) {
    if state.get_mic_enabled() {
        return;
    }
    let active_mic = state.active_mic_device_id.read().await.clone();
    let active_cap = state.active_capture_device_id.read().await.clone();
    if let Some(mic_id) = active_mic {
        if mic_id != active_cap {
            state.mic_enabled.store(true, Ordering::Relaxed);
            let lat = state.get_global_latency_ms();
            let follow = state.get_follow_system_volume();
            let sel = state.selected_device_id.read().await.clone();
            let mic_muted = state.get_mic_muted();
            let mic_gain = state.get_mic_master_gain();
            let mic_dev = state.mic_output_device_id.read().await.clone();
            state.save_global_config(lat, follow, sel, true, mic_muted, mic_gain, mic_dev);
            state.notify_host();
        }
    }
}

async fn ws_host_upgrade(ws: WebSocketUpgrade, State(state): State<Arc<AppState>>) -> Response {
    ws.on_upgrade(move |socket| handle_host_socket(socket, state))
}

async fn handle_host_socket(mut socket: WebSocket, state: Arc<AppState>) {
    let mut rx = state.host_tx.subscribe();
    let mut ticker = tokio::time::interval(Duration::from_millis(250));

    loop {
        let snap = state.snapshot().await;
        let Ok(json) = serde_json::to_string(&snap) else {
            break;
        };
        if socket.send(Message::Text(json.into())).await.is_err() {
            break;
        }

        tokio::select! {
            _ = rx.recv() => {},
            _ = ticker.tick() => {},
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use tokio::net::TcpListener;
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message as TMsg;

    #[tokio::test]
    async fn ws_ping_pong_and_config_sync() {
        let cfg_path = std::env::temp_dir().join(format!(
            "lan_speaker_ws_test_{}.json",
            std::process::id()
        ));
        let state = Arc::new(AppState::new(0, 0, cfg_path.clone(), AppConfig::default()));
        let app = build_router(state.clone());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let url = format!("ws://127.0.0.1:{}/ws/audio", addr.port());
        let (mut ws, _) = connect_async(&url).await.expect("connect ws");

        let hello = serde_json::json!({
            "type": "hello",
            "deviceId": "test-iphone-1",
            "ua": "iPhone",
            "outputLatencyMs": 12.0
        });
        ws.send(TMsg::Text(hello.to_string().into())).await.unwrap();

        // Expect init message
        let msg = ws.next().await.unwrap().unwrap();
        let init_val: serde_json::Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        assert_eq!(init_val["type"], "init");
        assert_eq!(init_val["deviceId"], "test-iphone-1");
        assert_eq!(init_val["config"]["channel_mode"], "stereo");

        // Send ping and expect pong
        ws.send(TMsg::Text(r#"{"type":"ping","t0":777.5}"#.into()))
            .await
            .unwrap();
        let pong_msg = ws.next().await.unwrap().unwrap();
        let pong_val: serde_json::Value =
            serde_json::from_str(pong_msg.to_text().unwrap()).unwrap();
        assert_eq!(pong_val["type"], "pong");
        assert_eq!(pong_val["t0"], 777.5);

        // Update device channel to Left via API handler and verify live push
        let _ = api_update_device(
            State(state.clone()),
            Path("test-iphone-1".to_string()),
            Json(DeviceUpdateReq {
                name: Some("左箱 iPhone".to_string()),
                channel_mode: Some(ChannelMode::Left),
                volume: Some(0.9),
                muted: Some(false),
                offset_ms: Some(-3.0),
                mic_gain: Some(1.3),
                mic_muted: Some(false),
            }),
        )
        .await
        .unwrap();

        let cfg_msg = ws.next().await.unwrap().unwrap();
        let cfg_val: serde_json::Value =
            serde_json::from_str(cfg_msg.to_text().unwrap()).unwrap();
        assert_eq!(cfg_val["type"], "config");
        assert_eq!(cfg_val["config"]["channel_mode"], "left");
        assert_eq!(cfg_val["config"]["name"], "左箱 iPhone");

        // Verify selected_device_id set & reset via empty string back to auto mode (None)
        let snap1 = api_update_global(
            State(state.clone()),
            Json(GlobalUpdateReq {
                global_latency_ms: None,
                test_tone: None,
                selected_device_id: Some("dev-xyz".to_string()),
                follow_system_volume: None,
                mic_enabled: Some(true),
                mic_muted: None,
                mic_master_gain: Some(1.2),
                mic_output_device_id: None,
                auto_install_vbcable: Some(false),
            }),
        )
        .await
        .0;
        assert_eq!(snap1.selected_device_id.as_deref(), Some("dev-xyz"));
        assert!((snap1.mic_master_gain - 1.2).abs() < 1e-6);

        let snap2 = api_update_global(
            State(state.clone()),
            Json(GlobalUpdateReq {
                global_latency_ms: None,
                test_tone: None,
                selected_device_id: Some(String::new()),
                follow_system_volume: Some(false),
                mic_enabled: None,
                mic_muted: Some(true),
                mic_master_gain: None,
                mic_output_device_id: None,
                auto_install_vbcable: None,
            }),
        )
        .await
        .0;
        assert_eq!(snap2.selected_device_id, None);
        assert!(!snap2.follow_system_volume);
        assert!(snap2.mic_muted);

        let _ = ws.close(None).await;
        server_handle.abort();
        let _ = std::fs::remove_file(&cfg_path);
    }
}

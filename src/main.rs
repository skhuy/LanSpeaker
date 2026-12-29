#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod mic;
mod net;
mod server;
mod state;
mod tls;

use axum::serve::ListenerExt;
use axum_server::tls_rustls::RustlsConfig;
use config::{default_config_path, load_from_path};
use net::{discover_lan_ips, render_qr_terminal};
use server::build_router;
use state::{AndroidPairing, AppState};
use std::net::SocketAddr;
use std::sync::{mpsc, Arc};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::{Icon, WindowBuilder};
use tokio::net::TcpListener;
use wry::WebViewBuilder;

fn parse_args() -> (u16, bool) {
    let mut port: u16 = 8765;
    let mut headless = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" | "-p" => {
                if let Some(val) = args.next() {
                    if let Ok(p) = val.parse::<u16>() {
                        port = p;
                    }
                }
            }
            "--headless" | "--no-browser" => {
                headless = true;
            }
            _ => {}
        }
    }
    (port, headless)
}

#[cfg(windows)]
fn enable_utf8_console() {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleOutputCP(w_code_page_id: u32) -> i32;
    }
    unsafe {
        SetConsoleOutputCP(65001);
    }
}

#[cfg(windows)]
fn show_error_dialog(title: &str, text: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, u_type: u32) -> i32;
    }
    let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let text_w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(0, text_w.as_ptr(), title_w.as_ptr(), 0x10); // MB_ICONERROR
    }
}

fn build_app_icon() -> Option<Icon> {
    const W: usize = 32;
    const H: usize = 32;
    let mut rgba = vec![0u8; W * H * 4];
    for y in 0..H {
        for x in 0..W {
            let idx = (y * W + x) * 4;
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;

            // Rounded square background (#0f172a)
            let dx = (fx - 16.0).abs() - 11.0;
            let dy = (fy - 16.0).abs() - 11.0;
            let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - 4.0;
            if dist > 0.5 {
                continue;
            }

            let mut r = 18u8;
            let mut g = 18u8;
            let mut b = 20u8;

            // Speaker body (left) + cone (center)
            let in_box = (6.5..=11.0).contains(&fx) && (12.0..=20.0).contains(&fy);
            let in_cone = (11.0..=17.5).contains(&fx) && {
                let half_h = 4.0 + (fx - 11.0) * (5.0 / 6.5);
                (fy - 16.0).abs() <= half_h
            };

            // Sound wave arcs on the right
            let rd = (fx - 16.5).hypot(fy - 16.0);
            let in_arc1 = (4.8..=6.7).contains(&rd) && fx > 19.0;
            let in_arc2 = (9.0..=10.9).contains(&rd) && fx > 21.0;

            if in_box || in_cone {
                r = 244;
                g = 244;
                b = 242;
            } else if in_arc1 {
                r = 255;
                g = 90;
                b = 31;
            } else if in_arc2 {
                r = 245;
                g = 158;
                b = 11;
            }

            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = 255;
        }
    }
    Icon::from_rgba(rgba, W as u32, H as u32).ok()
}

fn main() {
    #[cfg(windows)]
    enable_utf8_console();
    let (port, headless) = parse_args();
    let https_port = port.saturating_add(1);
    let cfg_path = default_config_path();
    let cert_dir = cfg_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let cfg = load_from_path(&cfg_path);
    let state = Arc::new(AppState::new(port, https_port, cfg_path, cfg));

    let capture_state = state.clone();
    std::thread::Builder::new()
        .name("wasapi-capture".to_string())
        .spawn(move || {
            audio::run_capture_loop(capture_state);
        })
        .expect("spawn audio capture thread");

    let mic_state = state.clone();
    std::thread::Builder::new()
        .name("wasapi-mic-render".to_string())
        .spawn(move || {
            mic::run_mic_render_loop(mic_state);
        })
        .expect("spawn mic render thread");

    let ips = discover_lan_ips();
    let tls_pems = tls::load_or_generate_tls_pem(&cert_dir, &ips);
    let certificate_ips = ips.clone();

    let (ready_tx, ready_rx) = mpsc::channel::<Result<u16, String>>();
    let server_state = state.clone();
    let server_handle = std::thread::Builder::new()
        .name("tokio-server".to_string())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("build tokio runtime");

            rt.block_on(async move {
                let bind_addr = format!("0.0.0.0:{}", port);
                let std_listener = match TcpListener::bind(&bind_addr).await {
                    Ok(l) => l,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!(
                            "无法监听端口 {} ({})，可能已有 LanSpeaker 正在运行或端口被占用。",
                            port, e
                        )));
                        return;
                    }
                };
                let actual_port = std_listener.local_addr().map(|a| a.port()).unwrap_or(port);
                let https = async {
                    let (cert_pem, key_pem) = tls_pems?;
                    let fingerprint = tls::certificate_fingerprint(&cert_pem)?;
                    let config = RustlsConfig::from_pem(cert_pem, key_pem)
                        .await
                        .map_err(|error| error.to_string())?;
                    let address = SocketAddr::from(([0, 0, 0, 0], https_port));
                    let listener = std::net::TcpListener::bind(address)
                        .map_err(|error| error.to_string())?;
                    let server = axum_server::from_tcp_rustls(listener, config)
                        .map_err(|error| error.to_string())?;
                    Ok::<_, String>((server, fingerprint))
                }.await;
                match https {
                    Ok((server, fingerprint)) => {
                        let _ = server_state.android_pairing.set(AndroidPairing {
                            fingerprint,
                            certificate_ips,
                        });
                        let app = build_router(server_state.clone())
                            .into_make_service_with_connect_info::<SocketAddr>();
                        tokio::spawn(async move {
                            if let Err(error) = server.serve(app).await {
                                eprintln!("[tls] HTTPS 服务退出: {error}");
                            }
                        });
                    }
                    Err(error) => eprintln!("[tls] HTTPS 服务未能启动: {error}"),
                }
                let _ = ready_tx.send(Ok(actual_port));

                let app = build_router(server_state).into_make_service_with_connect_info::<SocketAddr>();
                let listener = std_listener.tap_io(|tcp_stream| {
                    let _ = tcp_stream.set_nodelay(true);
                });

                if let Err(e) = axum::serve(listener, app).await {
                    eprintln!("[server] HTTP/WS 服务异常退出: {}", e);
                }
            });
        })
        .expect("spawn tokio server thread");

    let actual_port = match ready_rx.recv() {
        Ok(Ok(p)) => p,
        Ok(Err(err_msg)) => {
            eprintln!("{}", err_msg);
            #[cfg(windows)]
            if !headless {
                show_error_dialog("LanSpeaker 启动失败", &err_msg);
            }
            return;
        }
        Err(e) => {
            eprintln!("服务线程启动异常: {}", e);
            return;
        }
    };

    let primary_ip = ips.first().cloned().unwrap_or_else(|| "127.0.0.1".to_string());
    let receiver_url = format!("http://{}:{}", primary_ip, actual_port);
    let https_receiver_url = format!("https://{}:{}", primary_ip, https_port);
    let host_url = format!("http://127.0.0.1:{}/host", actual_port);

    if headless {
        println!("============================================================");
        println!("  LanSpeaker — 超低延迟无线音响 & 无线麦克风");
        println!("============================================================");
        println!("  电脑主控台 (本机打开)   : {}", host_url);
        println!("  手机/平板音响 (HTTP)    : {}", receiver_url);
        println!("  手机麦克风+音响 (HTTPS) : {}", https_receiver_url);
        if ips.len() > 1 {
            println!("  其他可用局域网地址  :");
            for ip in ips.iter().skip(1) {
                println!("    - http://{}:{}", ip, actual_port);
            }
        }
        println!("------------------------------------------------------------");
        println!("  手机扫码直连 (连同一 Wi-Fi，如无法访问请运行 allow_firewall.ps1):");
        println!("{}", render_qr_terminal(&receiver_url));
        println!("============================================================");
        let _ = server_handle.join();
        return;
    }

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("LanSpeaker — 无线立体声音响")
        .with_inner_size(LogicalSize::new(1120.0, 780.0))
        .with_min_inner_size(LogicalSize::new(760.0, 560.0))
        .with_window_icon(build_app_icon())
        .build(&event_loop)
        .expect("create desktop window");

    let _webview = match WebViewBuilder::new().with_url(&host_url).build(&window) {
        Ok(wv) => Some(wv),
        Err(err) => {
            eprintln!("WebView2 初始化失败 ({})，改用默认浏览器打开", err);
            let _ = std::process::Command::new("cmd")
                .args(["/C", "start", "", &host_url])
                .spawn();
            None
        }
    };

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *control_flow = ControlFlow::Exit;
        }
    });
}

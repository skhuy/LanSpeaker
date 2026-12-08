use qrcode::render::{svg, unicode};
use qrcode::QrCode;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};

pub fn discover_lan_ips() -> Vec<String> {
    let primary = primary_outbound_ipv4();
    let mut ips: Vec<Ipv4Addr> = Vec::new();

    if let Ok(ifaces) = local_ip_address::list_afinet_netifas() {
        for (_name, addr) in ifaces {
            if let IpAddr::V4(v4) = addr {
                if !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified() && !ips.contains(&v4) {
                    ips.push(v4);
                }
            }
        }
    }

    if let Some(p) = primary {
        if !p.is_loopback() && !p.is_link_local() && !p.is_unspecified() && !ips.contains(&p) {
            ips.push(p);
        }
    }

    ips.sort_by_key(|ip| ip_priority(*ip, primary));

    if ips.is_empty() {
        vec!["127.0.0.1".to_string()]
    } else {
        ips.into_iter().map(|ip| ip.to_string()).collect()
    }
}

fn primary_outbound_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(_) => None,
    }
}

fn ip_priority(ip: Ipv4Addr, primary: Option<Ipv4Addr>) -> (u8, u8, [u8; 4]) {
    let oct = ip.octets();
    let is_virtual = (oct[0] == 172 && (17..=31).contains(&oct[1])) // Docker/WSL/Hyper-V
        || (oct[0] == 192 && oct[1] == 168 && oct[2] == 56) // VirtualBox
        || (oct[0] == 198 && (oct[1] == 18 || oct[1] == 19)) // Proxy TUN
        || (oct[0] == 100 && (64..=127).contains(&oct[1])); // CGNAT / Tailscale

    let is_primary = Some(ip) == primary;
    let tier = if is_primary && !is_virtual {
        0
    } else if !is_virtual && oct[0] == 192 && oct[1] == 168 {
        1
    } else if !is_virtual && oct[0] == 10 {
        2
    } else if !is_virtual {
        3
    } else if is_primary {
        4
    } else {
        5
    };

    let sub = if is_primary { 0 } else { 1 };
    (tier, sub, oct)
}

pub fn render_qr_svg(url: &str) -> String {
    match QrCode::new(url.as_bytes()) {
        Ok(code) => code
            .render::<svg::Color>()
            .min_dimensions(200, 200)
            .quiet_zone(true)
            .dark_color(svg::Color("#0f172a"))
            .light_color(svg::Color("#ffffff"))
            .build(),
        Err(_) => String::new(),
    }
}

pub fn render_qr_terminal(url: &str) -> String {
    match QrCode::new(url.as_bytes()) {
        Ok(code) => code
            .render::<unicode::Dense1x2>()
            .dark_color(unicode::Dense1x2::Light)
            .light_color(unicode::Dense1x2::Dark)
            .quiet_zone(true)
            .build(),
        Err(_) => String::new(),
    }
}

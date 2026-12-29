use rcgen::{
    date_time_ymd, CertificateParams, DnType, ExtendedKeyUsagePurpose, KeyPair, KeyUsagePurpose,
};
use rustls_pki_types::{pem::PemObject, CertificateDer};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn certificate_fingerprint(cert_pem: &[u8]) -> Result<String, String> {
    let certificate = CertificateDer::from_pem_slice(cert_pem).map_err(|e| e.to_string())?;
    let digest = ring::digest::digest(&ring::digest::SHA256, certificate.as_ref());
    Ok(digest.as_ref().iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y as i32, m as u8, d as u8)
}

pub fn generate_self_signed_pem(lan_ips: &[String]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut sans_set = HashSet::new();
    sans_set.insert("localhost".to_string());
    sans_set.insert("127.0.0.1".to_string());
    for ip in lan_ips {
        let trimmed = ip.trim();
        if !trimmed.is_empty() {
            sans_set.insert(trimmed.to_string());
        }
    }
    let sans: Vec<String> = sans_set.into_iter().collect();

    let key_pair = KeyPair::generate().map_err(|e| format!("generate TLS key failed: {}", e))?;
    let mut params = CertificateParams::new(sans)
        .map_err(|e| format!("create TLS cert params failed: {}", e))?;

    let now_days = (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 86_400) as i64;
    let (y0, m0, d0) = civil_from_days(now_days - 1);
    let (y1, m1, d1) = civil_from_days(now_days + 365);
    params.not_before = date_time_ymd(y0, m0, d0);
    params.not_after = date_time_ymd(y1, m1, d1);
    params
        .distinguished_name
        .push(DnType::CommonName, "LanSpeaker Studio Local");
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];

    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| format!("self-sign cert failed: {}", e))?;

    Ok((
        cert.pem().into_bytes(),
        key_pair.serialize_pem().into_bytes(),
    ))
}

pub fn load_or_generate_tls_pem(
    cert_dir: &Path,
    lan_ips: &[String],
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let cert_path = cert_dir.join("lan-speaker-cert.pem");
    let key_path = cert_dir.join("lan-speaker-key.pem");
    let tag_path = cert_dir.join("lan-speaker-cert.ips");
    let expected_tag = format!("v2:{}", lan_ips.join(","));

    let age_ok = fs::metadata(&cert_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map(|age| age < Duration::from_secs(300 * 86_400))
        .unwrap_or(false);

    if age_ok {
        if let (Ok(cert), Ok(key), Ok(saved_tag)) = (
            fs::read(&cert_path),
            fs::read(&key_path),
            fs::read_to_string(&tag_path),
        ) {
            if !cert.is_empty() && !key.is_empty() && saved_tag.trim() == expected_tag.trim() {
                return Ok((cert, key));
            }
        }
    }

    let (cert_pem, key_pem) = generate_self_signed_pem(lan_ips)?;
    let _ = fs::write(&cert_path, &cert_pem);
    let _ = fs::write(&key_path, &key_pem);
    let _ = fs::write(&tag_path, &expected_tag);
    Ok((cert_pem, key_pem))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_from_days_and_apple_cert_validity() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_454), (2026, 1, 1));

        let (cert, key) =
            generate_self_signed_pem(&["192.168.1.3".to_string()]).expect("cert gen");
        let cert_str = String::from_utf8(cert).unwrap();
        let key_str = String::from_utf8(key).unwrap();
        assert!(cert_str.contains("BEGIN CERTIFICATE"));
        assert!(key_str.contains("BEGIN PRIVATE KEY"));
    }
}

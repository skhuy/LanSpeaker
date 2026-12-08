use rcgen::{CertificateParams, KeyPair};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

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
    let params = CertificateParams::new(sans)
        .map_err(|e| format!("create TLS cert params failed: {}", e))?;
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
    let expected_tag = lan_ips.join(",");

    if let (Ok(cert), Ok(key), Ok(saved_tag)) = (
        fs::read(&cert_path),
        fs::read(&key_path),
        fs::read_to_string(&tag_path),
    ) {
        if !cert.is_empty() && !key.is_empty() && saved_tag.trim() == expected_tag.trim() {
            return Ok((cert, key));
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
    fn generate_self_signed_pem_ok() {
        let (cert, key) =
            generate_self_signed_pem(&["192.168.1.3".to_string()]).expect("cert gen");
        let cert_str = String::from_utf8(cert).unwrap();
        let key_str = String::from_utf8(key).unwrap();
        assert!(cert_str.contains("BEGIN CERTIFICATE"));
        assert!(key_str.contains("BEGIN PRIVATE KEY"));
    }
}

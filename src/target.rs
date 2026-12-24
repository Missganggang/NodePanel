//! Checks whether a website works as a REALITY destination.

use crate::tls::{crypto_provider, public_key_pin};
use anyhow::{Context, Result, anyhow};
use rustls::{ClientConfig, NamedGroup, RootCertStore, pki_types::ServerName};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use tokio::{net::TcpStream, time::Instant};

pub const DEFAULT_DEST: &str = "www.apple.com:443";

#[derive(Debug, Serialize)]
pub struct Recommended {
    pub host: &'static str,
    /// Where it is at home: a site from the server's own region stands out least.
    pub region: &'static str,
}

const fn site(region: &'static str, host: &'static str) -> Recommended {
    Recommended { host, region }
}

/// Large sites that meet everything REALITY needs. With each of them a customer's connection was
/// made through Xray in December 2026, and each could be opened from mainland China. None is
/// behind Cloudflare: strangers would use the server as a way into its network.
pub const RECOMMENDED: &[Recommended] = &[
    site("world", "www.nvidia.com"),
    site("world", "www.amd.com"),
    site("world", "www.python.org"),
    site("world", "www.debian.org"),
    site("us", "www.tesla.com"),
    site("us", "www.dell.com"),
    site("us", "www.ucla.edu"),
    site("jp", "www.nintendo.co.jp"),
    site("jp", "www.sony.com"),
    site("jp", "www.uniqlo.com"),
    site("kr", "www.samsung.com"),
    site("kr", "www.naver.com"),
    site("kr", "www.lg.com"),
    site("hk", "www.cathaypacific.com"),
    site("hk", "www.hku.hk"),
    site("tw", "www.asus.com"),
    site("sg", "www.singaporeair.com"),
    site("eu", "www.sap.com"),
    site("eu", "www.siemens.com"),
    site("eu", "www.tudelft.nl"),
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TargetCheck {
    pub host: String,
    /// Meets everything REALITY needs: TLS 1.3, X25519, HTTP/2 and a valid certificate.
    pub suitable: bool,
    pub tls13: bool,
    /// The site picked X25519 by itself. Supporting it is not enough: if a site prefers another
    /// curve it asks the client to start over, and REALITY cannot take part in that.
    pub x25519: bool,
    pub http2: bool,
    pub certificate_names: Vec<String>,
    pub latency_ms: u64,
    pub error: Option<String>,
    /// Xray-core itself warns about this name.
    pub discouraged: bool,
}

/// The names Xray-core 26.x warns about when it loads a config: "will increase the likelihood of
/// your server's IP being blocked by the GFW".
pub fn discouraged(host: &str) -> bool {
    let host = host.to_lowercase();
    [".ru", ".ir", ".cn"].iter().any(|s| host.ends_with(s))
        || ["apple", "icloud", "microsoft"].iter().any(|s| host.contains(s))
}

/// Splits `host[:port]`, defaulting to port 443. IPv6 addresses need brackets.
pub fn split_dest(dest: &str) -> Result<(String, u16)> {
    let dest = dest.trim();
    let (host, port) = match dest.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') || host.ends_with(']') => {
            (host, port.parse().ok().filter(|p| *p > 0).context("invalid port")?)
        }
        _ => (dest, 443),
    };
    let bare = host.trim_matches(|c| c == '[' || c == ']');
    let valid = !bare.is_empty()
        && bare.len() <= 253
        && bare.chars().all(|c| c.is_ascii_alphanumeric() || ".-:_".contains(c));
    if !valid {
        return Err(anyhow!("{host:?} is not a valid host name"));
    }
    Ok((host.to_lowercase(), port))
}

pub async fn check(dest: &str) -> TargetCheck {
    let mut result = TargetCheck { host: dest.trim().to_string(), ..Default::default() };
    match split_dest(dest) {
        Ok((host, port)) => {
            let host = host.trim_matches(['[', ']']);
            let discouraged = discouraged(host);
            result =
                TargetCheck { host: result.host, discouraged, ..check_at(host, port, host).await };
        }
        Err(e) => result.error = Some(format!("{e:#}")),
    }
    result.suitable = result.error.is_none() && result.tls13 && result.x25519 && result.http2;
    result
}

/// Connects to one address while asking for the site `name`, and reports what answers.
pub async fn check_at(address: &str, port: u16, name: &str) -> TargetCheck {
    let mut result = TargetCheck { host: name.into(), ..Default::default() };
    let probing = probe(address, port, name, &mut result);
    match tokio::time::timeout(Duration::from_secs(8), probing).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => result.error = Some(format!("{e:#}")),
        Err(_) => result.error = Some("no answer within 8 seconds".into()),
    }
    result
}

async fn probe(address: &str, port: u16, name: &str, result: &mut TargetCheck) -> Result<()> {
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    // Offers X25519 first and P-256/P-384 as alternatives, like a browser does.
    let mut config = ClientConfig::builder_with_provider(Arc::new(crypto_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];

    let started = Instant::now();
    let tcp = TcpStream::connect((address, port)).await.context("cannot connect")?;
    result.latency_ms = started.elapsed().as_millis() as u64;
    let name = ServerName::try_from(name.to_string()).context("invalid host name")?;
    let stream = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await
        .context("TLS handshake failed")?;
    let (_, session) = stream.get_ref();
    result.tls13 = session.protocol_version() == Some(rustls::ProtocolVersion::TLSv1_3);
    result.http2 = session.alpn_protocol() == Some(b"h2");
    result.x25519 = session
        .negotiated_key_exchange_group()
        .is_some_and(|group| group.name() == NamedGroup::X25519);
    if let Some(cert) = session.peer_certificates().and_then(|c| c.first()) {
        public_key_pin(cert)?;
        result.certificate_names = certificate_names(cert);
    }
    Ok(())
}

fn certificate_names(cert: &[u8]) -> Vec<String> {
    let Ok((_, cert)) = x509_parser::parse_x509_certificate(cert) else { return vec![] };
    let Ok(Some(san)) = cert.subject_alternative_name() else { return vec![] };
    san.value
        .general_names
        .iter()
        .filter_map(|n| match n {
            x509_parser::extensions::GeneralName::DNSName(name) => Some((*name).to_string()),
            _ => None,
        })
        .take(30)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destinations_get_a_default_port_and_reject_junk() {
        assert_eq!(split_dest("www.apple.com").unwrap(), ("www.apple.com".into(), 443));
        assert_eq!(split_dest(" Example.COM:8443 ").unwrap(), ("example.com".into(), 8443));
        assert_eq!(split_dest("[2606:4700::1]:443").unwrap(), ("[2606:4700::1]".into(), 443));
        for bad in ["", ":443", "a b.com", "https://x.com", "x.com:0", "x.com:99999", "x.com/path"]
        {
            assert!(split_dest(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn matches_the_names_xray_warns_about() {
        for bad in ["www.apple.com", "gateway.icloud.com", "www.microsoft.com", "ya.ru", "qq.cn"] {
            assert!(discouraged(bad), "{bad}");
        }
        assert!(!discouraged("www.example.com"));
    }

    /// Needs the internet, so it only runs on request: `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn the_default_destination_is_suitable() {
        let result = check(DEFAULT_DEST).await;
        assert!(result.suitable, "{result:?}");
        assert!(result.discouraged);
        assert!(result.certificate_names.iter().any(|n| n == "www.apple.com"), "{result:?}");
    }
}

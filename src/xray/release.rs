//! Finding, downloading and verifying official Xray-core builds.

use anyhow::{Context, Result, bail, ensure};
use reqwest::{StatusCode, header::RANGE};
use sha2::{Digest, Sha256};
use std::{io::Cursor, path::Path, time::Duration};
use tokio::time::timeout;

/// The version NodePanel was tested with. New installs use it until an admin picks another.
pub const DEFAULT_VERSION: &str = "26.12.22";
/// The oldest one that can tell the links of a customer apart in Hysteria2, which exits need.
pub const OLDEST_VERSION: &str = "26.10.21";

/// Checksums of the default version, so a tampered download is refused even if the checksum file
/// next to it was tampered with too.
const PINNED: &[(&str, &str, &str)] = &[
    (
        DEFAULT_VERSION,
        "linux-64",
        "70d9c5eaee8950b117c1a00ee118ae1e65d3bfd4217c7447a4b37b0cb9d7d34e",
    ),
    (
        DEFAULT_VERSION,
        "linux-arm64-v8a",
        "8285bb6947cd549abdee391ec022860bdf1230a410b4fc57bd2ecbedbe9c4bd6",
    ),
    (
        DEFAULT_VERSION,
        "windows-64",
        "911102b2e68f91e38c44a54081657c25c586a1f4119a809b68e24c2e382a369d",
    ),
];

/// Xray's name for a platform, given Rust's `OS`/`ARCH` constants.
pub fn platform(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("linux", "x86_64") => "linux-64",
        ("linux", "aarch64") => "linux-arm64-v8a",
        ("windows", "x86_64") => "windows-64",
        _ => return None,
    })
}

/// Versions end up in file paths and URLs, so only plain `1.2.3` is accepted.
pub fn valid_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 4 && p.bytes().all(|b| b.is_ascii_digit()))
}

pub fn is_older(version: &str, than: &str) -> bool {
    let parts = |v: &str| v.split('.').map(|p| p.parse().unwrap_or(0)).collect::<Vec<u32>>();
    parts(version) < parts(than)
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Downloads a release archive from GitHub and checks it against the published checksum.
pub async fn download(http: &reqwest::Client, version: &str, platform: &str) -> Result<Vec<u8>> {
    ensure!(valid_version(version), "invalid Xray version {version:?}");
    let url = format!(
        "https://github.com/XTLS/Xray-core/releases/download/v{version}/Xray-{platform}.zip"
    );
    let digests = fetch(http, &format!("{url}.dgst"))
        .await
        .with_context(|| format!("looking up Xray {version} on GitHub"))?;
    let published = String::from_utf8_lossy(&digests)
        .lines()
        .find_map(|l| l.strip_prefix("SHA2-256=").map(|h| h.trim().to_lowercase()))
        .context("the release has no SHA2-256 checksum")?;
    let archive = fetch(http, &url).await.context("downloading Xray from GitHub")?;
    let actual = sha256_hex(&archive);
    ensure!(actual == published, "Xray download is corrupt: checksum mismatch");
    if let Some((.., pinned)) = PINNED.iter().find(|(v, p, _)| *v == version && *p == platform) {
        ensure!(actual == *pinned, "Xray download does not match the expected checksum");
    }
    Ok(archive)
}

/// How long a connection may bring nothing before a new one is tried.
const STUCK: Duration = Duration::from_secs(20);
/// How many connections in a row may bring nothing before giving up.
const TRIES: u64 = 4;

/// Loads a file and carries on where a broken connection left off, because lines to GitHub are
/// poor in many places.
async fn fetch(http: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut fruitless = 0;
    loop {
        let before = data.len();
        let Err(error) = fetch_rest(http, url, &mut data).await else { return Ok(data) };
        // GitHub's addresses are several lines long and say nothing to a reader.
        let error = match error.downcast::<reqwest::Error>() {
            Ok(e) => e.without_url().into(),
            Err(e) => e,
        };
        fruitless = if data.len() > before { 0 } else { fruitless + 1 };
        let refused = error
            .downcast_ref::<reqwest::Error>()
            .and_then(reqwest::Error::status)
            .is_some_and(|s| s.is_client_error());
        if refused || fruitless == TRIES {
            return Err(error);
        }
        tokio::time::sleep(Duration::from_secs(fruitless)).await;
    }
}

async fn fetch_rest(http: &reqwest::Client, url: &str, data: &mut Vec<u8>) -> Result<()> {
    // The pauses are limited below, so a slow line may take its time.
    let mut request = http.get(url).timeout(Duration::from_secs(3600));
    if !data.is_empty() {
        request = request.header(RANGE, format!("bytes={}-", data.len()));
    }
    let reply = timeout(STUCK, request.send()).await.context("no answer")??;
    if reply.status() == StatusCode::RANGE_NOT_SATISFIABLE {
        // Everything was there already. The checksum tells whether it is right.
        return Ok(());
    }
    let mut reply = reply.error_for_status()?;
    if reply.status() != StatusCode::PARTIAL_CONTENT {
        data.clear();
    }
    while let Some(chunk) = timeout(STUCK, reply.chunk()).await.context("the line went dead")?? {
        data.extend_from_slice(&chunk);
    }
    Ok(())
}

/// Unpacks the binary and its routing data into `dir`, which appears complete or not at all.
pub fn unpack(archive: &[u8], dir: &Path) -> Result<()> {
    let staging = dir.with_extension("partial");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let mut zip = zip::ZipArchive::new(Cursor::new(archive)).context("reading the Xray archive")?;
    let mut found = false;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        // Take known files by name; paths inside the archive are never used as paths on disk.
        let name = match &*entry.name()? {
            "xray" => "xray",
            "xray.exe" => "xray.exe",
            "geoip.dat" => "geoip.dat",
            "geosite.dat" => "geosite.dat",
            _ => continue,
        };
        found |= name.starts_with("xray");
        let path = staging.join(name);
        std::io::copy(&mut entry, &mut std::fs::File::create(&path)?)?;
        #[cfg(unix)]
        if name == "xray" {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    if !found {
        bail!("the archive holds no xray binary");
    }
    let _ = std::fs::remove_dir_all(dir);
    std::fs::rename(&staging, dir)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A web server whose connections break after 400 bytes of the file. Returns its address and
    /// the first byte each request asked for.
    async fn poor_line(file: Vec<u8>, knows_ranges: bool) -> (String, Arc<Mutex<Vec<usize>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let asked: Arc<Mutex<Vec<usize>>> = Arc::default();
        let log = asked.clone();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = vec![0; 4096];
                let n = stream.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..n]).to_lowercase();
                let from = request
                    .split_once("range: bytes=")
                    .map_or(0, |(_, rest)| rest.split('-').next().unwrap().parse().unwrap());
                log.lock().unwrap().push(from);
                let (status, from) = if knows_ranges && from > 0 {
                    ("206 Partial Content", from)
                } else {
                    ("200 OK", 0)
                };
                let rest = &file[from..];
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    rest.len()
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&rest[..rest.len().min(400)]).await.unwrap();
                stream.shutdown().await.unwrap();
            }
        });
        (url, asked)
    }

    fn client() -> reqwest::Client {
        crate::tls::install_crypto_provider();
        crate::tls::http_client(&[]).unwrap().no_proxy().build().unwrap()
    }

    #[tokio::test]
    async fn a_broken_download_goes_on_where_it_stopped() {
        let file: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        let (url, asked) = poor_line(file.clone(), true).await;
        assert_eq!(fetch(&client(), &url).await.unwrap(), file);
        assert_eq!(*asked.lock().unwrap(), [0, 400, 800]);
    }

    #[tokio::test]
    async fn a_download_that_gets_nowhere_ends() {
        let (url, asked) = poor_line(vec![7; 1000], false).await;
        assert!(fetch(&client(), &url).await.is_err());
        assert_eq!(asked.lock().unwrap().len() as u64, TRIES + 1);
    }

    #[test]
    fn versions_that_could_escape_a_path_are_rejected() {
        assert!(valid_version("26.12.22"));
        for bad in ["", "26.12", "26.12.22.1", "../../etc", "26.12.x", "v26.12.22", "26..22"] {
            assert!(!valid_version(bad), "{bad}");
        }
        // Compared as numbers, not as text.
        assert!(is_older("26.3.27", "26.12.22") && !is_older("26.12.22", "26.12.22"));
    }
}

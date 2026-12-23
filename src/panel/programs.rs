//! Files nodes download from the panel: the agent program and Xray itself.

use super::error::{ApiError, ApiResult, bad};
use crate::xray::release;
use anyhow::{Context, Result};
use axum::http::StatusCode;
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

/// Panel and agent are one program. Builds for other processors lie next to it.
pub struct Programs {
    own: PathBuf,
}

impl Programs {
    pub fn new() -> Result<Self> {
        // Asked once at the start: after an update the system reports the old file as deleted.
        Ok(Self { own: std::env::current_exe().context("finding the panel's own program")? })
    }

    fn path(&self, os: &str, arch: &str) -> Option<PathBuf> {
        release::platform(os, arch)?;
        if (os, arch) == (std::env::consts::OS, std::env::consts::ARCH) {
            return Some(self.own.clone());
        }
        let path = self.own.with_file_name(format!("nodepanel-{os}-{arch}"));
        path.is_file().then_some(path)
    }

    /// The program and its checksum, always read together so that they match during an update.
    pub async fn read(&self, os: &str, arch: &str) -> ApiResult<(Vec<u8>, String)> {
        let path = self.path(os, arch).ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "no_build",
                format!("There is no agent for {os} on {arch}"),
            )
        })?;
        Ok(read_hashed(path).await?)
    }
}

async fn read_hashed(path: PathBuf) -> Result<(Vec<u8>, String)> {
    tokio::task::spawn_blocking(move || {
        let data = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        let sha256 = release::sha256_hex(&data);
        Ok((data, sha256))
    })
    .await?
}

/// One download from GitHub serves every node, including those that cannot reach GitHub.
pub struct XrayCache {
    dir: PathBuf,
    http: reqwest::Client,
    downloads: Mutex<HashMap<PathBuf, Download>>,
}

/// Everyone who asks for the same file waits for the same download.
type Download = Shared<BoxFuture<'static, Result<(), String>>>;

/// How long a node waits for a download. After that it tries GitHub itself; the download goes on
/// and is there for the next one who asks.
const PATIENCE: Duration = Duration::from_secs(30);

const VERSIONS_TO_KEEP: usize = 3;

impl XrayCache {
    pub fn new(dir: &Path, http: reqwest::Client) -> Self {
        Self { dir: dir.join("xray-cache"), http, downloads: Mutex::default() }
    }

    pub async fn get(&self, version: &str, platform: &str) -> ApiResult<(Vec<u8>, String)> {
        let known = ["linux-64", "linux-arm64-v8a", "windows-64"].contains(&platform);
        if !known || !release::valid_version(version) {
            return Err(bad("version_invalid", "Unknown Xray version or platform"));
        }
        let path = self.dir.join(version).join(format!("{platform}.zip"));
        if !path.is_file() {
            match tokio::time::timeout(PATIENCE, self.download(&path, version, platform)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    return Err(bad(
                        "xray_download",
                        format!("Downloading Xray {version} failed: {e}"),
                    ));
                }
                Err(_) => {
                    return Err(ApiError::new(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "xray_download",
                        format!("The panel is still downloading Xray {version}"),
                    ));
                }
            }
        }
        Ok(read_hashed(path).await?)
    }

    fn download(&self, path: &Path, version: &str, platform: &str) -> Download {
        let mut downloads = self.downloads.lock().unwrap();
        downloads.retain(|_, d| d.peek().is_none());
        let start = || {
            let (http, path) = (self.http.clone(), path.to_path_buf());
            let (version, platform) = (version.to_string(), platform.to_string());
            // A task of its own, so that it also survives everyone who waited for it.
            let task = tokio::spawn(async move {
                let archive = release::download(&http, &version, &platform).await?;
                tokio::task::spawn_blocking(move || save(&path, &archive)).await??;
                anyhow::Ok(())
            });
            async move {
                task.await.map_err(anyhow::Error::from).flatten().map_err(|e| {
                    tracing::warn!("downloading Xray failed: {e:#}");
                    format!("{e:#}")
                })
            }
            .boxed()
            .shared()
        };
        downloads.entry(path.to_path_buf()).or_insert_with(start).clone()
    }
}

/// Puts an archive into the cache and drops the versions that were added longest ago.
fn save(path: &Path, archive: &[u8]) -> Result<()> {
    let version = path.parent().context("has a version directory")?;
    std::fs::create_dir_all(version)?;
    let partial = path.with_extension("partial");
    std::fs::write(&partial, archive).context("saving the Xray archive")?;
    std::fs::rename(partial, path)?;

    let mut others: Vec<_> = std::fs::read_dir(version.parent().context("has a cache directory")?)?
        .flatten()
        .filter(|e| {
            e.path() != version && e.file_name().to_str().is_some_and(release::valid_version)
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    others.sort();
    let excess = (others.len() + 1).saturating_sub(VERSIONS_TO_KEEP);
    for (_, old) in others.into_iter().take(excess) {
        let _ = std::fs::remove_dir_all(old);
    }
    Ok(())
}

//! Keeps the requested Xray version on disk.

use super::client::PanelClient;
use crate::xray::release;
use anyhow::{Context, Result};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tracing::{info, warn};

/// How long to leave the panel alone before asking it again.
const ASK_AGAIN: Duration = Duration::from_secs(10);

pub struct Installer {
    dir: PathBuf,
    panel: Arc<PanelClient>,
    github: reqwest::Client,
}

impl Installer {
    pub fn new(dir: PathBuf, panel: Arc<PanelClient>) -> Result<Self> {
        Ok(Self { dir, panel, github: crate::tls::http_client(&[])?.build()? })
    }

    pub fn binary(&self, version: &str) -> PathBuf {
        self.dir.join(version).join(if cfg!(windows) { "xray.exe" } else { "xray" })
    }

    pub fn is_installed(&self, version: &str) -> bool {
        release::valid_version(version) && self.binary(version).is_file()
    }

    /// `in_use` is a version that must stay whatever happens.
    pub async fn install(&self, version: &str, in_use: Option<&str>) -> Result<()> {
        anyhow::ensure!(release::valid_version(version), "invalid Xray version {version:?}");
        let platform = release::platform(std::env::consts::OS, std::env::consts::ARCH)
            .context("there is no Xray build for this platform")?;
        info!("installing Xray {version}");
        let archive = from_either(
            || self.panel.xray_archive(version, platform),
            release::download(&self.github, version, platform),
            ASK_AGAIN,
        )
        .await?;
        let dir = self.dir.join(version);
        tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(dir.parent().expect("has a parent"))?;
            release::unpack(&archive, &dir)
        })
        .await??;
        let mut others = self.versions();
        others.retain(|v| v != version && Some(&**v) != in_use);
        if in_use.is_none() {
            // The newest of them is the way back.
            others.pop();
        }
        for old in others {
            let _ = std::fs::remove_dir_all(self.dir.join(old));
        }
        Ok(())
    }

    /// The version that was installed last.
    pub fn newest(&self) -> Option<String> {
        self.versions().pop()
    }

    /// What is installed, the latest addition last.
    fn versions(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return vec![] };
        let mut found: Vec<_> = entries
            .flatten()
            .filter_map(|e| {
                Some((e.metadata().ok()?.modified().ok()?, e.file_name().into_string().ok()?))
            })
            .filter(|(_, version)| self.is_installed(version))
            .collect();
        found.sort();
        found.into_iter().map(|(_, version)| version).collect()
    }
}

/// The panel first: it works where GitHub does not, and one copy serves every node. A panel that
/// refuses may only be restarting or still loading the file, so it is asked again while a perhaps
/// slow GitHub is at work.
async fn from_either<F: Future<Output = Result<Vec<u8>>>>(
    panel: impl Fn() -> F,
    github: impl Future<Output = Result<Vec<u8>>>,
    pause: Duration,
) -> Result<Vec<u8>> {
    match panel().await {
        Ok(archive) => return Ok(archive),
        Err(e) => warn!("the panel could not provide Xray ({e:#}); trying GitHub as well"),
    }
    let panel_later = async {
        loop {
            tokio::time::sleep(pause).await;
            if let Ok(archive) = panel().await {
                return archive;
            }
        }
    };
    tokio::select! {
        archive = panel_later => Ok(archive),
        archive = github => archive.context("neither the panel nor this server can download it"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;
    use std::{cell::Cell, future::pending};

    #[tokio::test]
    async fn a_busy_panel_is_asked_again_while_github_is_slow() {
        let asked = Cell::new(0);
        // Restarting at first, then it has the file.
        let panel = || async {
            asked.set(asked.get() + 1);
            if asked.get() < 3 { bail!("restarting") } else { Ok(b"panel".to_vec()) }
        };
        let pause = Duration::from_millis(5);
        assert_eq!(from_either(panel, pending(), pause).await.unwrap(), b"panel");
        assert_eq!(asked.get(), 3);

        let never = || async { bail!("no way to GitHub") };
        let github = async { Ok(b"github".to_vec()) };
        assert_eq!(from_either(never, github, pause).await.unwrap(), b"github");
        let error = from_either(never, async { bail!("timed out") }, pause).await.unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "neither the panel nor this server can download it: timed out"
        );
    }
}

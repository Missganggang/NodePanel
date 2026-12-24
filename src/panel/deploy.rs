//! Installs the agent on a server over SSH.
//!
//! The login is used for this one installation and kept in memory only. Everything the panel
//! needs afterwards goes over the agent's own connection.

use super::{
    App,
    error::{ApiError, ApiResult, bad, not_found},
    live::lock,
    nodes,
};
use crate::util::now;
use anyhow::{Context, Result};
use rusqlite::params;
use russh::{
    ChannelMsg, Disconnect,
    client::{self, KeyboardInteractiveAuthResponse},
    keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, decode_secret_key},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

/// Not `Debug`, so a login cannot end up in a log by accident.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Login {
    pub host: String,
    #[serde(default = "ssh_port")]
    pub port: u16,
    #[serde(default = "root")]
    pub user: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub private_key: String,
    #[serde(default)]
    pub passphrase: String,
    #[serde(default = "yes")]
    pub bbr: bool,
    /// Go ahead although the server identifies itself differently than last time.
    #[serde(default)]
    pub accept_new_identity: bool,
}

fn ssh_port() -> u16 {
    22
}

fn root() -> String {
    "root".into()
}

fn yes() -> bool {
    true
}

#[derive(Default)]
pub struct Deploys {
    jobs: Mutex<HashMap<String, Arc<Job>>>,
}

struct Job {
    node_id: i64,
    started_at: i64,
    progress: Mutex<Progress>,
}

#[derive(Clone, Default, Serialize)]
pub struct Progress {
    pub lines: Vec<String>,
    pub done: bool,
    pub error: Option<Failure>,
}

#[derive(Clone, Serialize)]
pub struct Failure {
    pub code: &'static str,
    pub message: String,
}

impl Job {
    fn say(&self, line: impl Into<String>) {
        let mut progress = lock(&self.progress);
        if progress.lines.len() < 500 {
            progress.lines.push(line.into());
        }
    }
}

impl Deploys {
    pub fn progress(&self, id: &str) -> ApiResult<Progress> {
        let jobs = lock(&self.jobs);
        Ok(lock(&jobs.get(id).ok_or_else(|| not_found("installation"))?.progress).clone())
    }
}

pub async fn start(app: &Arc<App>, node_id: i64, login: Login) -> ApiResult<String> {
    if !nodes::valid_host(login.host.trim()) || login.port == 0 {
        return Err(bad("ssh_host", "Enter the server's domain or IP address"));
    }
    if login.password.is_empty() && login.private_key.trim().is_empty() {
        return Err(bad("ssh_login", "Enter a password or a private key"));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let job = Arc::new(Job { node_id, started_at: now(), progress: Mutex::default() });
    {
        let mut jobs = lock(&app.deploys.jobs);
        jobs.retain(|_, j| now() - j.started_at < 3600);
        if jobs.values().any(|j| j.node_id == node_id && !lock(&j.progress).done) {
            return Err(bad("deploy_running", "An installation on this server is already running"));
        }
        jobs.insert(id.clone(), job.clone());
    }
    let app = app.clone();
    tokio::spawn(async move {
        let work = install(&app, &job, login);
        let result =
            tokio::time::timeout(Duration::from_secs(600), work).await.unwrap_or_else(|_| {
                Err(bad("ssh_timeout", "The installation took longer than 10 minutes"))
            });
        let mut progress = lock(&job.progress);
        progress.done = true;
        if let Err(ApiError { code, message, .. }) = result {
            progress.lines.push(format!("Error: {message}"));
            progress.error = Some(Failure { code, message });
        }
    });
    Ok(id)
}

async fn install(app: &Arc<App>, job: &Job, login: Login) -> ApiResult<()> {
    let node_id = job.node_id;
    let known: Option<String> = app
        .db
        .call(move |db| {
            Ok(db.query_row("SELECT ssh_host_key FROM nodes WHERE id = ?1", [node_id], |r| {
                r.get(0)
            })?)
        })
        .await?;
    job.say(format!("Connecting to {}:{}", login.host.trim(), login.port));
    let (ssh, identity) = Ssh::connect(&login).await?;
    job.say(format!("Connected. The server's key is {identity}"));
    if known.is_some_and(|k| is_stranger(&k, &login.host, &identity)) && !login.accept_new_identity
    {
        return Err(bad(
            "ssh_identity",
            "This server identifies itself with a different key than last time. That is normal \
             after a reinstallation; otherwise someone may be intercepting the connection.",
        ));
    }
    ssh.sign_in(&login).await?;
    let key = format!("{} {identity}", login.host.trim());
    app.db
        .call(move |db| {
            db.execute("UPDATE nodes SET ssh_host_key = ?2 WHERE id = ?1", params![node_id, key])?;
            Ok(())
        })
        .await?;

    let mut facts = vec![];
    ssh.run(
        &format!(
            "umask 077; d=$(mktemp -d) && echo \"$d\" && uname -s && uname -m && id -u && \
             echo $(cat {} 2>/dev/null)",
            MACHINE_IDS.join(" ")
        ),
        b"",
        |line| facts.push(line.trim().to_string()),
    )
    .await?;
    let [dir, system, processor, uid, machine] = facts.as_slice() else {
        return Err(bad(
            "ssh_shell",
            format!("Unexpected answer from the server: {}", facts.join(" ")),
        ));
    };
    if !dir.starts_with('/') || dir.contains(|c: char| c.is_whitespace() || c == '\'') {
        return Err(bad("ssh_shell", "The server has no usable place for temporary files"));
    }
    let server = Server {
        dir: dir.clone(),
        system: system.clone(),
        processor: processor.clone(),
        is_root: uid == "0",
        // An equal address would not prove it: many small servers share one and differ in the port.
        is_this_one: this_machine().is_some_and(|own| own == *machine),
    };
    let result = install_from(app, job, &ssh, &login, &server).await;
    let _ = ssh.run(&format!("rm -rf '{dir}'"), b"", |_| {}).await;
    ssh.close().await;
    result
}

/// Whether another machine than the last time answers at the same address. What is remembered is
/// the address and the key; the first version of the panel only noted the key.
fn is_stranger(remembered: &str, host: &str, identity: &str) -> bool {
    match remembered.split_once(' ') {
        Some((before, key)) => before == host.trim() && key != identity,
        None => remembered != identity,
    }
}

/// Names a running system: its kernel since the last start, and its installation, because
/// containers on the same host share the kernel.
const MACHINE_IDS: [&str; 2] = ["/proc/sys/kernel/random/boot_id", "/etc/machine-id"];

fn this_machine() -> Option<String> {
    let ids: Vec<String> = MACHINE_IDS
        .iter()
        .map(|p| Some(std::fs::read_to_string(p).ok()?.trim().into()))
        .collect::<Option<_>>()?;
    Some(ids.join(" "))
}

struct Server {
    /// A new, empty directory for this installation.
    dir: String,
    system: String,
    processor: String,
    is_root: bool,
    /// The panel runs here too.
    is_this_one: bool,
}

async fn install_from(
    app: &Arc<App>,
    job: &Job,
    ssh: &Ssh,
    login: &Login,
    server: &Server,
) -> ApiResult<()> {
    let Server { dir, system, processor, .. } = server;
    let arch = match processor.as_str() {
        "x86_64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        other => return Err(bad("no_build", format!("There is no agent for {system} on {other}"))),
    };
    // Finds out first whether installing will be possible at all.
    let sudo = if server.is_root {
        None
    } else if ssh.run("sudo -n true 2>/dev/null", b"", |_| {}).await? == 0 {
        Some(false)
    } else {
        // -k makes sudo ask in any case, so the password line below is always consumed by it.
        let password = format!("{}\n", login.password);
        if login.password.is_empty()
            || ssh.run("sudo -k -S -p '' true 2>/dev/null", password.as_bytes(), |_| {}).await? != 0
        {
            return Err(bad(
                "ssh_root",
                format!(
                    "{} may not act as root here. Sign in as root, or as a user with sudo.",
                    login.user
                ),
            ));
        }
        Some(true)
    };

    let (program, _) = app.programs.read("linux", arch).await?;
    job.say(format!("Copying the agent ({:.1} MB)", program.len() as f64 / 1e6));
    if ssh.run(&format!("cat > '{dir}/nodepanel'"), &program, |_| {}).await? != 0 {
        return Err(bad("ssh_copy", "Copying the agent failed. Is the disk full?"));
    }
    let node_id = job.node_id;
    let token = app.db.call(move |db| Ok(nodes::install_token(db, node_id, false)?)).await?;
    let script = nodes::install_script(app, &token, login.bbr, server.is_this_one).await?;
    if ssh.run(&format!("cat > '{dir}/install.sh'"), script.as_bytes(), |_| {}).await? != 0 {
        return Err(bad("ssh_copy", "Copying the installer failed. Is the disk full?"));
    }
    let install = format!("env NODEPANEL_PROGRAM='{dir}/nodepanel' sh '{dir}/install.sh' 2>&1");
    let password = format!("{}\n", login.password);
    let (command, input) = match sudo {
        None => (install, &b""[..]),
        Some(false) => (format!("sudo -n {install}"), &b""[..]),
        Some(true) => (format!("sudo -k -S -p '' {install}"), password.as_bytes()),
    };
    if ssh.run(&command, input, |line| job.say(line)).await? != 0 {
        let reason = lock(&job.progress).lines.last().cloned().unwrap_or_default();
        let reason = reason.trim_start_matches("Error: ").to_string();
        return Err(bad("install_failed", reason));
    }

    for _ in 0..40 {
        if nodes::is_online(app, node_id).await? {
            job.say("The server is online.");
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Err(bad(
        "node_silent",
        "The agent is installed but has not reported yet. On the server, \
         `journalctl -u nodepanel-agent` shows why.",
    ))
}

struct Ssh {
    session: tokio::sync::Mutex<client::Handle<Verifier>>,
}

/// Remembers how the server identified itself, for comparison with the last time.
struct Verifier(Arc<Mutex<String>>);

impl client::Handler for Verifier {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fingerprint = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256),
            PublicKeyOrCertificate::Certificate(c) => c.public_key().fingerprint(HashAlg::Sha256),
        };
        *lock(&self.0) = fingerprint.to_string();
        // No credentials are sent before the caller has compared the fingerprint.
        Ok(true)
    }
}

fn broken(error: russh::Error) -> ApiError {
    bad("ssh_broken", format!("The SSH connection failed: {error}"))
}

impl Ssh {
    async fn connect(login: &Login) -> ApiResult<(Self, String)> {
        let config = Arc::new(client::Config {
            keepalive_interval: Some(Duration::from_secs(15)),
            nodelay: true,
            ..Default::default()
        });
        let identity = Arc::new(Mutex::new(String::new()));
        let address = (login.host.trim().to_string(), login.port);
        let connecting = client::connect(config, address, Verifier(identity.clone()));
        let session = tokio::time::timeout(Duration::from_secs(20), connecting)
            .await
            .map_err(|_| {
                bad(
                    "ssh_unreachable",
                    "The server does not answer. Check the address, the SSH port and the firewall.",
                )
            })?
            .map_err(|e| bad("ssh_unreachable", format!("Cannot connect over SSH: {e}")))?;
        let identity = lock(&identity).clone();
        Ok((Self { session: tokio::sync::Mutex::new(session) }, identity))
    }

    async fn sign_in(&self, login: &Login) -> ApiResult<()> {
        let mut session = self.session.lock().await;
        let refused =
            || bad("ssh_auth", format!("The server refused this login for {}", login.user));
        if !login.private_key.trim().is_empty() {
            let passphrase = Some(login.passphrase.as_str()).filter(|p| !p.is_empty());
            let key = decode_secret_key(&login.private_key, passphrase).map_err(|e| {
                bad(
                    "ssh_key",
                    format!("The private key cannot be read; is the passphrase right? ({e})"),
                )
            })?;
            let hash = session.best_supported_rsa_hash().await.map_err(broken)?.flatten();
            let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
            let reply = session.authenticate_publickey(&login.user, key).await.map_err(broken)?;
            return if reply.success() { Ok(()) } else { Err(refused()) };
        }
        let reply =
            session.authenticate_password(&login.user, &login.password).await.map_err(broken)?;
        if reply.success() {
            return Ok(());
        }
        // Some servers only take the password as the answer to a question.
        let mut reply = session
            .authenticate_keyboard_interactive_start(&login.user, None::<String>)
            .await
            .map_err(broken)?;
        for _ in 0..3 {
            match reply {
                KeyboardInteractiveAuthResponse::Success => return Ok(()),
                KeyboardInteractiveAuthResponse::Failure { .. } => break,
                KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                    let answers = prompts.iter().map(|_| login.password.clone()).collect();
                    reply = session
                        .authenticate_keyboard_interactive_respond(answers)
                        .await
                        .map_err(broken)?;
                }
            }
        }
        Err(refused())
    }

    /// Runs a command, passes each line it prints to `print`, and returns its exit code.
    async fn run(
        &self,
        command: &str,
        input: &[u8],
        mut print: impl FnMut(&str),
    ) -> ApiResult<u32> {
        let channel = self.session.lock().await.channel_open_session().await.map_err(broken)?;
        channel.exec(true, command).await.map_err(broken)?;
        let (mut reader, writer) = channel.split();
        let send = async {
            // A command that ends early closes the channel; its exit code tells what happened.
            let _ = writer.data(input).await;
            let _ = writer.eof().await;
        };
        let receive = async {
            let mut code = None;
            let mut pending = Vec::new();
            while let Some(message) = reader.wait().await {
                match message {
                    ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                        pending.extend_from_slice(&data);
                        while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                            let line: Vec<u8> = pending.drain(..=end).collect();
                            print(String::from_utf8_lossy(&line).trim_end());
                        }
                    }
                    ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
                    _ => {}
                }
            }
            if !pending.is_empty() {
                print(String::from_utf8_lossy(&pending).trim_end());
            }
            code
        };
        let ((), code) = tokio::join!(send, receive);
        code.context("the connection broke off").map_err(|e| bad("ssh_broken", e.to_string()))
    }

    async fn close(&self) {
        let _ = self.session.lock().await.disconnect(Disconnect::ByApplication, "", "en").await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_machine_is_no_reason_to_worry_unless_it_answers_at_the_old_address() {
        let known = "203.0.113.5 SHA256:one";
        assert!(!is_stranger(known, "203.0.113.5", "SHA256:one"));
        assert!(is_stranger(known, " 203.0.113.5", "SHA256:two"));
        assert!(!is_stranger(known, "198.51.100.7", "SHA256:two"));
        assert!(is_stranger("SHA256:one", "203.0.113.5", "SHA256:two"));
    }
}

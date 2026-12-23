use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use nodepanel::{
    agent,
    panel::{
        self, auth, certs,
        db::Db,
        settings::{Settings, TlsMode, new_password},
    },
};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "nodepanel", version, about = "Control panel for VLESS + TCP + REALITY servers")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// The panel (one server)
    #[command(subcommand)]
    Panel(PanelCommand),
    /// The agent (every server that carries traffic)
    #[command(subcommand)]
    Agent(AgentCommand),
}

#[derive(Args)]
struct PanelDir {
    /// Where the panel keeps its data
    #[arg(long, default_value = "/var/lib/nodepanel")]
    dir: PathBuf,
}

#[derive(Subcommand)]
enum PanelCommand {
    /// Set up a new panel and print how to sign in
    Init(Init),
    /// Run the panel
    Run(PanelDir),
    /// Print the panel's address
    Info(PanelDir),
    /// Set a new password, switch off two-factor sign-in and print how to sign in
    ResetAdmin(PanelDir),
    /// Change where the panel is reached, for when the web interface is not reachable any more
    Set(Set),
    /// Add a server and print the command that installs its agent
    AddNode {
        #[command(flatten)]
        dir: PanelDir,
        name: String,
        /// Print only the address and token, for scripts
        #[arg(long)]
        token: bool,
    },
}

#[derive(Args)]
struct Init {
    #[command(flatten)]
    dir: PanelDir,
    /// Domain or public IP address of this server
    #[arg(long)]
    host: String,
    #[arg(long, default_value_t = 8443)]
    port: u16,
    #[arg(long, default_value = "admin")]
    username: String,
    /// Language of messages: en or zh
    #[arg(long, default_value = "en")]
    language: String,
    /// Do not try to get a trusted certificate from Let's Encrypt
    #[arg(long)]
    no_acme: bool,
}

#[derive(Args)]
struct Set {
    #[command(flatten)]
    dir: PanelDir,
    #[arg(long)]
    host: Option<String>,
    #[arg(long)]
    port: Option<u16>,
    #[arg(long)]
    admin_path: Option<String>,
    /// Go back to the panel's own certificate
    #[arg(long)]
    self_signed: bool,
}

#[derive(Args)]
struct AgentDir {
    /// Where the agent keeps its data
    #[arg(long, default_value = "/var/lib/nodepanel-agent")]
    dir: PathBuf,
}

#[derive(Subcommand)]
enum AgentCommand {
    /// Connect this server to a panel
    Join {
        #[command(flatten)]
        dir: AgentDir,
        #[arg(long)]
        url: String,
        // Random, so some start with a hyphen.
        #[arg(long, allow_hyphen_values = true)]
        token: String,
        #[arg(long)]
        pin: Option<String>,
    },
    /// Run the agent
    Run(AgentDir),
}

/// Tells systemd not to start the agent again, see the unit in `install-node.sh`.
const NOT_CONFIGURED: i32 = 78;

#[tokio::main]
async fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info,russh=warn".into());
    // The service manager adds the time itself.
    tracing_subscriber::fmt().with_env_filter(filter).without_time().with_target(false).init();
    nodepanel::tls::install_crypto_provider();

    match Cli::parse().command {
        Command::Panel(command) => panel_command(command).await,
        Command::Agent(AgentCommand::Join { dir, url, token, pin }) => {
            agent::join(&dir.dir, &url, &token, pin).await
        }
        Command::Agent(AgentCommand::Run(dir)) => {
            if !dir.dir.join("agent.json").exists() {
                eprintln!(
                    "This server does not belong to a panel. Run an install command from the panel."
                );
                std::process::exit(NOT_CONFIGURED);
            }
            match agent::run(dir.dir).await? {
                Some(program) => continue_as(&program),
                None => Ok(()),
            }
        }
    }
}

/// Goes on as the updated program in the same process. The service manager would do it as well,
/// but only after a pause in which nobody can connect.
fn continue_as(program: &std::path::Path) -> Result<()> {
    #[cfg(unix)]
    {
        use anyhow::Context;
        use std::os::unix::process::CommandExt;
        let error = std::process::Command::new(program).args(std::env::args_os().skip(1)).exec();
        Err(error).with_context(|| format!("starting {}", program.display()))
    }
    #[cfg(not(unix))]
    anyhow::bail!("start {} again to use the new version", program.display())
}

async fn panel_command(command: PanelCommand) -> Result<()> {
    match command {
        PanelCommand::Init(init) => initialise(init).await,
        PanelCommand::Run(dir) => panel::run(dir.dir).await,
        PanelCommand::Info(dir) => {
            println!("{}", open(&dir)?.1.admin_url());
            Ok(())
        }
        PanelCommand::ResetAdmin(dir) => {
            let (db, settings) = open(&dir)?;
            let password = new_password();
            let hash = auth::hash_password(&password)?;
            let username: String = db.call_sync(|db| {
                db.execute("DELETE FROM sessions", [])?;
                Ok(db.query_row(
                    "UPDATE admins SET password_hash = ?1, totp_secret = NULL
                     WHERE id = (SELECT MIN(id) FROM admins) RETURNING username",
                    [hash],
                    |r| r.get(0),
                )?)
            })?;
            print_login(&settings, &username, &password);
            Ok(())
        }
        PanelCommand::Set(set) => {
            let (db, mut settings) = open(&set.dir)?;
            if let Some(host) = set.host {
                settings.public_host = check_host(&host)?;
            }
            if let Some(port) = set.port {
                settings.port = port;
            }
            if let Some(path) = set.admin_path {
                settings.admin_path = path;
            }
            if set.self_signed {
                settings.tls = TlsMode::SelfSigned;
            }
            panel::check_settings(&settings)?;
            db.call_sync(|db| settings.save(db))?;
            println!("{}", settings.admin_url());
            println!("Restart the panel to apply this: systemctl restart nodepanel");
            Ok(())
        }
        PanelCommand::AddNode { dir, name, token } => {
            open(&dir)?;
            let app = panel::App::open(&dir.dir)?;
            let node = panel::add_node(&app, name).await?;
            if token {
                println!("{} {} {}", node.local_url, node.token, node.pin);
            } else {
                println!("{}", node.command);
            }
            Ok(())
        }
    }
}

fn check_host(host: &str) -> Result<String> {
    let host = host.trim().trim_matches(['[', ']']).to_lowercase();
    if !panel::valid_host(&host) {
        bail!("{host:?} is not a domain or IP address");
    }
    Ok(host)
}

fn open(dir: &PanelDir) -> Result<(Db, Settings)> {
    let path = panel::db_path(&dir.dir);
    if !path.exists() {
        bail!("there is no panel in {}", dir.dir.display());
    }
    let db = Db::open(&path)?;
    let settings = db.call_sync(|db| Settings::load(db))?;
    match settings {
        Some(settings) => Ok((db, settings)),
        None => bail!("this panel is not set up yet; run `nodepanel panel init` first"),
    }
}

async fn initialise(init: Init) -> Result<()> {
    let db = Db::open(&panel::db_path(&init.dir.dir))?;
    if db.call_sync(|db| Settings::load(db))?.is_some() {
        bail!("there is already a panel in {}", init.dir.dir.display());
    }
    let mut settings = Settings {
        public_host: check_host(&init.host)?,
        port: init.port,
        language: init.language,
        ..Default::default()
    };
    panel::check_settings(&settings)?;
    if !init.no_acme {
        println!("Getting a trusted certificate from Let's Encrypt …");
        match certs::Acme::lets_encrypt()?.obtain(&db, &settings.public_host).await {
            Ok(_) => settings.tls = TlsMode::LetsEncrypt,
            Err(e) => {
                println!("  not possible right now: {e:#}");
                println!(
                    "  The panel uses its own certificate instead. Your browser will warn about it once;"
                );
                println!("  you can try again later under Settings.");
            }
        }
    }
    let password = panel::set_up(&db, &settings, &init.username)?;
    print_login(&settings, &init.username, &password);
    Ok(())
}

fn print_login(settings: &Settings, username: &str, password: &str) {
    println!();
    println!("  Address:   {}", settings.admin_url());
    println!("  Username:  {username}");
    println!("  Password:  {password}");
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_may_start_like_an_option() {
        let line =
            ["nodepanel", "agent", "join", "--url", "https://x", "--token", "-Gx", "--pin", "y="];
        let Ok(Cli { command: Command::Agent(AgentCommand::Join { token, pin, .. }) }) =
            Cli::try_parse_from(line)
        else {
            panic!("not understood")
        };
        assert_eq!((token.as_str(), pin.as_deref()), ("-Gx", Some("y=")));
    }
}

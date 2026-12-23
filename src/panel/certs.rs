//! The panel's certificate: its own, one from Let's Encrypt, or files the admin provides.
//!
//! The first two share one key that never changes, so agents that remember it stay connected
//! whichever certificate is in use, and also when a renewal fails.

use super::{
    db::Db,
    settings::{Settings, TlsMode, secret, set_secret},
};
use crate::{
    tls::{crypto_provider, key_pin, public_key_pin, public_verifier},
    util::now,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::{Router, body::Body, extract::Path, http::StatusCode, routing::get};
use bytes::Bytes;
use instant_acme::{
    Account, AuthorizationStatus, BodyWrapper, BytesResponse, ChallengeType, HttpClient,
    Identifier, NewAccount, NewOrder, OrderStatus, RetryPolicy,
};
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PublicKeyData};
use rusqlite::Connection;
use rustls::{
    ServerConfig,
    client::danger::ServerCertVerifier,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
};
use serde::Serialize;
use std::{
    collections::HashMap,
    net::IpAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

const KEY: &str = "tls_key";
const ACME_CHAIN: &str = "acme_chain";
const ACME_ACCOUNT: &str = "acme_account";

pub struct Certificate {
    pub config: Arc<ServerConfig>,
    pub info: CertificateInfo,
}

#[derive(Debug, Clone, Serialize)]
pub struct CertificateInfo {
    /// Identifies the key, for programs that remember it.
    pub pin: String,
    pub names: Vec<String>,
    pub issuer: String,
    pub starts_at: i64,
    pub expires_at: i64,
    /// Browsers and other programs accept it for the panel's address without further setup.
    pub trusted: bool,
}

fn panel_key(db: &Connection) -> Result<KeyPair> {
    if let Some(pem) = secret(db, KEY)? {
        return KeyPair::from_pem(&pem).context("reading the panel's TLS key");
    }
    let key = KeyPair::generate()?;
    set_secret(db, KEY, &key.serialize_pem())?;
    Ok(key)
}

/// Identifies the panel's own key, whichever certificate is in use.
pub fn own_pin(db: &Connection) -> Result<String> {
    Ok(key_pin(&panel_key(db)?.subject_public_key_info()))
}

/// The certificate for the current settings, or none when a reverse proxy handles TLS.
pub fn load(db: &Connection, settings: &Settings) -> Result<Option<Certificate>> {
    let host = &settings.public_host;
    Ok(Some(match settings.tls {
        TlsMode::Off => return Ok(None),
        // Reachable with a browser warning is better than not reachable.
        TlsMode::Files => from_files(settings).or_else(|e| {
            tracing::warn!(
                "using the panel's own certificate, because the files do not work: {e:#}"
            );
            self_signed(db, host)
        })?,
        TlsMode::LetsEncrypt => {
            let key = panel_key(db)?.serialize_pem();
            let saved = secret(db, ACME_CHAIN)?
                .and_then(|chain| from_pem(&chain, &key, host).ok())
                .filter(|c| covers(&c.info, host) && c.info.expires_at > now());
            match saved {
                Some(certificate) => certificate,
                None => self_signed(db, host)?,
            }
        }
        TlsMode::SelfSigned => self_signed(db, host)?,
    }))
}

fn self_signed(db: &Connection, host: &str) -> Result<Certificate> {
    let key = panel_key(db)?;
    let names: Vec<String> = [host, "localhost", "127.0.0.1"]
        .iter()
        .filter(|n| !n.is_empty())
        .map(|n| (*n).into())
        .collect();
    let mut params = CertificateParams::new(names)?;
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, "NodePanel");
    params.not_before = rcgen::date_time_ymd(2026, 1, 1);
    params.not_after = rcgen::date_time_ymd(2049, 12, 31);
    let certificate = params.self_signed(&key)?;
    from_pem(&certificate.pem(), &key.serialize_pem(), host)
}

pub fn from_files(settings: &Settings) -> Result<Certificate> {
    let read =
        |path: &str| std::fs::read_to_string(path).with_context(|| format!("cannot read {path:?}"));
    from_pem(&read(&settings.cert_file)?, &read(&settings.key_file)?, &settings.public_host)
}

fn from_pem(chain: &str, key: &str, host: &str) -> Result<Certificate> {
    let chain: Vec<CertificateDer> = CertificateDer::pem_slice_iter(chain.as_bytes())
        .collect::<Result<_, _>>()
        .map_err(|e| anyhow!("unreadable certificate: {e}"))?;
    let first = chain.first().context("the certificate file holds no certificate")?.clone();
    let key = PrivateKeyDer::from_pem_slice(key.as_bytes())
        .map_err(|e| anyhow!("unreadable private key: {e}"))?;

    let trusted = ServerName::try_from(host.to_string()).is_ok_and(|name| {
        public_verifier()
            .verify_server_cert(&first, &chain[1..], &name, &[], UnixTime::now())
            .is_ok()
    });
    let info = describe(&first, trusted)?;
    let mut config = ServerConfig::builder_with_provider(Arc::new(crypto_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .context("the certificate and the private key do not belong together")?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Certificate { config: Arc::new(config), info })
}

fn describe(certificate: &CertificateDer, trusted: bool) -> Result<CertificateInfo> {
    use x509_parser::extensions::GeneralName;
    let (_, x509) = x509_parser::parse_x509_certificate(certificate)?;
    let names = x509
        .subject_alternative_name()?
        .map(|san| {
            san.value
                .general_names
                .iter()
                .filter_map(|n| match n {
                    GeneralName::DNSName(name) => Some((*name).to_string()),
                    GeneralName::IPAddress(bytes) => match bytes.len() {
                        4 => Some(IpAddr::from(<[u8; 4]>::try_from(*bytes).ok()?).to_string()),
                        16 => Some(IpAddr::from(<[u8; 16]>::try_from(*bytes).ok()?).to_string()),
                        _ => None,
                    },
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let issuer = x509
        .issuer()
        .iter_organization()
        .chain(x509.issuer().iter_common_name())
        .filter_map(|a| a.as_str().ok())
        .next()
        .unwrap_or_default()
        .to_string();
    Ok(CertificateInfo {
        pin: public_key_pin(certificate)?,
        names,
        issuer,
        starts_at: x509.validity().not_before.timestamp(),
        expires_at: x509.validity().not_after.timestamp(),
        trusted,
    })
}

fn covers(info: &CertificateInfo, host: &str) -> bool {
    info.names.iter().any(|n| n.eq_ignore_ascii_case(host))
}

/// True when Let's Encrypt has to be asked for a new certificate: there is none for this host, or
/// a third of its life is left. Certificates for IP addresses live six days, others weeks.
pub fn needs_renewal(info: &CertificateInfo, host: &str, now: i64) -> bool {
    let own = info.issuer == "NodePanel";
    let life = info.expires_at - info.starts_at;
    own || !covers(info, host) || info.expires_at - now < life / 3
}

/// Where certificates come from.
pub struct Acme {
    pub directory: String,
    pub http: reqwest::Client,
    /// Let's Encrypt always connects to port 80.
    pub port: u16,
}

impl Acme {
    pub fn lets_encrypt() -> Result<Self> {
        Ok(Self {
            directory: "https://acme-v02.api.letsencrypt.org/directory".into(),
            http: crate::tls::http_client(&[])?.timeout(Duration::from_secs(30)).build()?,
            port: 80,
        })
    }

    /// Gets a certificate for a domain or IP address and stores it.
    pub async fn obtain(&self, db: &Db, host: &str) -> Result<Certificate> {
        tokio::time::timeout(Duration::from_secs(120), self.order(db, host))
            .await
            .context("Let's Encrypt did not finish within two minutes")?
    }

    async fn order(&self, db: &Db, host: &str) -> Result<Certificate> {
        let address: Option<IpAddr> = host.parse().ok();
        let identifier = match address {
            Some(ip) => Identifier::Ip(ip),
            None => Identifier::Dns(host.into()),
        };
        let account = self.account(db).await?;
        let identifiers = [identifier];
        let mut order = NewOrder::new(&identifiers);
        if address.is_some() {
            // The only kind of certificate available for IP addresses.
            order = order.profile("shortlived");
        }
        let mut order = account.new_order(&order).await.map_err(explain)?;

        let answers = Answers::default();
        let server = ChallengeServer::start(self.port, answers.clone()).await?;
        let mut authorizations = order.authorizations();
        while let Some(authorization) = authorizations.next().await {
            let mut authorization = authorization.map_err(explain)?;
            if authorization.status == AuthorizationStatus::Valid {
                continue;
            }
            let mut challenge = authorization
                .challenge(ChallengeType::Http01)
                .context("Let's Encrypt offers no check over HTTP for this address")?;
            answers
                .lock()
                .unwrap()
                .insert(challenge.token.clone(), challenge.key_authorization().as_str().into());
            challenge.set_ready().await.map_err(explain)?;
        }
        let patience = RetryPolicy::default().timeout(Duration::from_secs(90));
        // The reason for a failed check is with the order or with the check itself.
        match order.poll_ready(&patience).await {
            Ok(OrderStatus::Ready) => drop(server),
            Ok(_) => bail!("{}", unverified(host, self.reason(&mut order).await)),
            Err(instant_acme::Error::Api(problem)) => bail!("{}", unverified(host, problem.detail)),
            Err(e) => return Err(explain(e)),
        }

        let wanted = host.to_string();
        let csr = db
            .call(move |db| {
                let mut params = CertificateParams::new(vec![wanted])?;
                params.distinguished_name = DistinguishedName::new();
                Ok(params.serialize_request(&panel_key(db)?)?.der().to_vec())
            })
            .await?;
        order.finalize_csr(&csr).await.map_err(explain)?;
        let chain = order.poll_certificate(&patience).await.map_err(explain)?;
        let host = host.to_string();
        db.call(move |db| {
            let certificate = from_pem(&chain, &panel_key(db)?.serialize_pem(), &host)?;
            ensure!(covers(&certificate.info, &host), "the certificate is for a different address");
            set_secret(db, ACME_CHAIN, &chain)?;
            Ok(certificate)
        })
        .await
    }

    async fn account(&self, db: &Db) -> Result<Account> {
        let builder = || Account::builder_with_http(Box::new(Transport(self.http.clone())));
        let key = format!("{ACME_ACCOUNT}:{}", self.directory);
        let name = key.clone();
        if let Some(saved) = db.call(move |db| secret(db, &name)).await?
            && let Ok(credentials) = serde_json::from_str(&saved)
            && let Ok(account) = builder().from_credentials(credentials).await
        {
            return Ok(account);
        }
        let terms =
            NewAccount { contact: &[], terms_of_service_agreed: true, only_return_existing: false };
        let (account, credentials) =
            builder().create(&terms, self.directory.clone(), None).await.map_err(explain)?;
        let credentials = serde_json::to_string(&credentials)?;
        db.call(move |db| set_secret(db, &key, &credentials)).await?;
        Ok(account)
    }

    async fn reason(&self, order: &mut instant_acme::Order) -> Option<String> {
        let mut authorizations = order.authorizations();
        while let Some(Ok(authorization)) = authorizations.next().await {
            if let Some(error) = authorization.challenges.iter().find_map(|c| c.error.as_ref()) {
                return error.detail.clone();
            }
        }
        None
    }
}

/// Let's Encrypt says precisely why a check failed; that is what helps the admin.
fn unverified(host: &str, reason: Option<String>) -> String {
    format!(
        "Let's Encrypt could not verify {host}: {}",
        reason.as_deref().unwrap_or("no reason given")
    )
}

fn explain(error: instant_acme::Error) -> anyhow::Error {
    match error {
        instant_acme::Error::Api(problem) => {
            anyhow!(
                "Let's Encrypt refused: {}",
                problem.detail.as_deref().unwrap_or("no reason given")
            )
        }
        other => anyhow!("talking to Let's Encrypt failed: {other}"),
    }
}

/// Uses the panel's own HTTP client, which brings its root certificates along: minimal servers
/// often have none installed.
struct Transport(reqwest::Client);

impl HttpClient for Transport {
    fn request(
        &self,
        request: axum::http::Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        fn other(error: impl std::error::Error + Send + Sync + 'static) -> instant_acme::Error {
            instant_acme::Error::Other(Box::new(error))
        }
        let http = self.0.clone();
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(Body::new(body), usize::MAX).await.map_err(other)?;
            let request = axum::http::Request::from_parts(parts, body);
            let reply = http.execute(request.try_into().map_err(other)?).await.map_err(other)?;
            Ok(axum::http::Response::<reqwest::Body>::from(reply).into())
        })
    }
}

type Answers = Arc<Mutex<HashMap<String, String>>>;

/// Answers Let's Encrypt's question on port 80 for as long as it lives.
struct ChallengeServer(tokio::task::JoinHandle<()>);

impl ChallengeServer {
    async fn start(port: u16, answers: Answers) -> Result<Self> {
        let listener = super::listen(port).await.map_err(|e| match e.kind() {
            std::io::ErrorKind::AddrInUse => anyhow!(
                "port {port} is used by another program; Let's Encrypt needs it to verify this server"
            ),
            _ => anyhow!("cannot open port {port}, which Let's Encrypt needs: {e}"),
        })?;
        let answer = move |Path(token): Path<String>| {
            let found = answers.lock().unwrap().get(&token).cloned();
            async move { found.ok_or(StatusCode::NOT_FOUND) }
        };
        let app = Router::new().route("/.well-known/acme-challenge/{token}", get(answer));
        Ok(Self(tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        })))
    }
}

impl Drop for ChallengeServer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::db::in_memory;

    fn settings(tls: TlsMode, host: &str) -> Settings {
        Settings { tls, public_host: host.into(), ..Default::default() }
    }

    #[test]
    fn the_key_stays_the_same_when_address_and_mode_change() {
        let db = in_memory();
        let first = load(&db, &settings(TlsMode::SelfSigned, "203.0.113.5")).unwrap().unwrap().info;
        assert!(first.names.contains(&"203.0.113.5".to_string()), "{:?}", first.names);
        assert!(!first.trusted);
        let second =
            load(&db, &settings(TlsMode::LetsEncrypt, "panel.example.com")).unwrap().unwrap().info;
        assert_eq!((&first.pin, &own_pin(&db).unwrap()), (&second.pin, &first.pin));
        assert!(needs_renewal(&second, "panel.example.com", now()));
        assert!(load(&db, &settings(TlsMode::Off, "x")).unwrap().is_none());
    }

    #[test]
    fn renewal_is_due_in_the_last_third() {
        let info = CertificateInfo {
            pin: String::new(),
            names: vec!["203.0.113.5".into()],
            issuer: "Let's Encrypt".into(),
            starts_at: 0,
            expires_at: 6 * 86400,
            trusted: true,
        };
        assert!(!needs_renewal(&info, "203.0.113.5", 3 * 86400));
        assert!(needs_renewal(&info, "203.0.113.5", 4 * 86400 + 1));
        assert!(needs_renewal(&info, "203.0.113.6", 0), "the address changed");
    }

    /// Against Pebble, the test version of Let's Encrypt, with "retryAfter" of 1 second and its
    /// DNS server answering 127.0.0.1 for every name.
    #[tokio::test]
    #[ignore = "needs Pebble on port 14000, checking port 5002"]
    async fn certificates_come_from_the_authority_for_addresses_and_names() {
        crate::tls::install_crypto_provider();
        let dir = std::env::temp_dir().join(format!("np-acme-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("panel.db")).unwrap();
        let acme = Acme {
            directory: "https://127.0.0.1:14000/dir".into(),
            http: reqwest::Client::builder()
                .danger_accept_invalid_certs(true)
                .no_proxy()
                .build()
                .unwrap(),
            port: 5002,
        };
        let own = db
            .call(|db| Ok(load(db, &settings(TlsMode::SelfSigned, "127.0.0.1"))?.unwrap().info.pin))
            .await
            .unwrap();
        for host in ["127.0.0.1", "panel.example.com", "127.0.0.1"] {
            let info = acme.obtain(&db, host).await.unwrap().info;
            assert_eq!(info.names, [host]);
            assert_eq!(info.pin, own, "servers recognise the panel by this key");
            if host == "127.0.0.1" {
                assert_eq!(
                    (info.expires_at - info.starts_at + 3600) / 86400,
                    6,
                    "the only kind for addresses"
                );
            }
            assert!(!needs_renewal(&info, host, now()));
            // The next start of the panel uses it.
            let tls = settings(TlsMode::LetsEncrypt, host);
            let loaded = db.call(move |db| load(db, &tls)).await.unwrap().unwrap().info;
            assert_eq!(loaded.expires_at, info.expires_at);
        }

        // Nobody answers there, and the admin gets to know that.
        let error = format!("{:#}", acme.obtain(&db, "192.0.2.1").await.err().unwrap());
        assert!(error.contains("could not verify 192.0.2.1: "), "{error}");
        let error = format!("{:#}", acme.obtain(&db, "blocked.example.com").await.err().unwrap());
        assert!(error.starts_with("Let's Encrypt refused: "), "{error}");
        let _busy = crate::panel::listen(5002).await.unwrap();
        let error = format!("{:#}", acme.obtain(&db, "127.0.0.1").await.err().unwrap());
        assert!(error.contains("port 5002 is used by another program"), "{error}");
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mismatched_files_are_refused_with_a_reason() {
        let dir = std::env::temp_dir().join(format!("np-cert-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (KeyPair::generate().unwrap(), KeyPair::generate().unwrap());
        let cert =
            CertificateParams::new(vec!["a.example".into()]).unwrap().self_signed(&a).unwrap();
        std::fs::write(dir.join("cert.pem"), cert.pem()).unwrap();
        std::fs::write(dir.join("a.pem"), a.serialize_pem()).unwrap();
        std::fs::write(dir.join("b.pem"), b.serialize_pem()).unwrap();
        let mut s = settings(TlsMode::Files, "a.example");
        s.cert_file = dir.join("cert.pem").to_string_lossy().into();
        s.key_file = dir.join("a.pem").to_string_lossy().into();
        assert!(from_files(&s).is_ok());
        s.key_file = dir.join("b.pem").to_string_lossy().into();
        assert!(from_files(&s).is_err());
        s.key_file = dir.join("missing.pem").to_string_lossy().into();
        assert!(format!("{:#}", from_files(&s).err().unwrap()).contains("missing.pem"));
        let db = in_memory();
        let fallback = load(&db, &s).unwrap().unwrap().info;
        assert_eq!(fallback.pin, own_pin(&db).unwrap(), "the panel starts all the same");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

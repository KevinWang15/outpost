//! Deployment modes (`Local` & `Hosted`), `scrypt` password hashing, in-process Ed25519
//! account SSH keys (`ssh-key` + `ed25519-dalek`), `AccountMailer` (`engagelab`/`smtp`/`webhook`/`log`),
//! and PKCE `DesktopAccess` backed by `outpost.sqlite`.

use crate::db::{
    ensure_private_dir, random_token_b64url, sha256_b64url, sha256_hex, ServerDb,
};
use crate::error::{ServerError, ServerResult};
use crate::loopback::{
    is_loopback_ip, is_loopback_name, parse_cookies, parse_host_header, parse_origin_header,
    url_host_port,
};
use crate::signed::now_ms;
use axum::http::{HeaderMap, Method};
use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD};
use base64::Engine;
use ed25519_dalek::SigningKey;
use lettre::message::{header::ContentType, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use outpost_protocol::auth::{
    desktop_login_callback, AccountSshKey, AccountUser, DesktopAccount, DesktopAuthorization,
    DesktopCredential, DesktopLogin, DESKTOP_AUTHORIZATION_LIFETIME_MS, DESKTOP_LOGIN_LIFETIME_MS,
};
use outpost_protocol::target::{DeploymentMode, Target};
use outpost_protocol::validate::{is_base64url_43, is_uuid_lower};
use parking_lot::Mutex;
use rand_core::OsRng;
use scrypt::{scrypt, Params as ScryptParams};
use sha2::{Digest, Sha256};
use ssh_key::private::{Ed25519Keypair, KeypairData};
use ssh_key::{LineEnding, PrivateKey};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use url::Url;
use uuid::Uuid;

pub const SESSION_COOKIE: &str = "outpost_session";
pub const DESKTOP_OWNER_PREFIX: &str = "desktop:";

/// Authenticated request/connection owner (`login_id` scopes hosted & desktop revocations).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Owner {
    pub user_id: String,
    pub login_id: String,
}

impl Owner {
    pub fn local() -> Self {
        Self { user_id: "local".into(), login_id: "local".into() }
    }

    pub(crate) fn gateway(user_id: String, server: &str, login: &str) -> Self {
        Self { user_id, login_id: format!("gateway:{server}:{login}") }
    }

    fn via_gateway(&self) -> bool {
        self.login_id.starts_with("gateway:")
    }

    pub fn background(user_id: impl Into<String>) -> Self {
        Self { user_id: user_id.into(), login_id: "background".into() }
    }
}

// Signed grants are valid only on the leg that issued them, including the
// exact pairing and Gateway login. Direct clients keep their existing grants.
pub(crate) struct GrantScope(pub(crate) Option<Owner>);

impl GrantScope {
    pub(crate) fn permits(&self, owner: &Owner) -> bool {
        match &self.0 {
            Some(bound) => owner == bound,
            None => !owner.via_gateway(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AccountIdentity {
    pub account: DesktopAccount,
    pub revision: String,
}

/// Per-account OpenSSH private key & known_hosts file paths (Hosted mode).
#[derive(Debug, Clone)]
pub struct SshIdentity {
    pub identity_file: PathBuf,
    pub known_hosts_file: PathBuf,
}

// ------------------------------------------------------------------------------------------------
// Password hashing: scrypt(N=131072, r=8, p=1, dkLen=64) behind Semaphore(4)
// ------------------------------------------------------------------------------------------------

fn scrypt_semaphore() -> &'static Semaphore {
    static SEM: OnceLock<Semaphore> = OnceLock::new();
    SEM.get_or_init(|| Semaphore::new(4))
}

async fn derive_scrypt(password: String, salt: Vec<u8>) -> ServerResult<[u8; 64]> {
    let permit = scrypt_semaphore()
        .try_acquire()
        .map_err(|_| ServerError::service_unavailable("Sign-in is busy. Please try again shortly."))?;
    let res = tokio::task::spawn_blocking(move || {
        let params = ScryptParams::new(17, 8, 1, 64)
            .map_err(|e| ServerError::internal(format!("Invalid scrypt params: {e}")))?;
        let mut out = [0u8; 64];
        scrypt(password.as_bytes(), &salt, &params, &mut out)
            .map_err(|e| ServerError::internal(format!("scrypt error: {e}")))?;
        Ok::<_, ServerError>(out)
    })
    .await
    .map_err(|e| ServerError::internal(format!("scrypt join error: {e}")))?;
    drop(permit);
    res
}

pub async fn hash_password(password: &str) -> ServerResult<String> {
    if password.len() < 8 || password.len() > 1024 {
        return Err(ServerError::bad_request(
            "Password must be between 8 and 1024 characters.",
        ));
    }
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).expect("OS CSPRNG");
    let dk = derive_scrypt(password.to_owned(), salt.to_vec()).await?;
    Ok(format!(
        "scrypt$131072$8$1${}${}",
        URL_SAFE_NO_PAD.encode(salt),
        URL_SAFE_NO_PAD.encode(dk)
    ))
}

pub async fn verify_password(password: &str, encoded: &str) -> ServerResult<bool> {
    let parts: Vec<&str> = encoded.split('$').collect();
    if parts.len() != 6
        || parts[0] != "scrypt"
        || parts[1] != "131072"
        || parts[2] != "8"
        || parts[3] != "1"
        || parts[4].len() != 22
        || parts[5].len() != 86
    {
        return Err(ServerError::internal("Invalid stored password hash"));
    }
    let salt = URL_SAFE_NO_PAD
        .decode(parts[4])
        .map_err(|_| ServerError::internal("Invalid stored password salt"))?;
    let expected = URL_SAFE_NO_PAD
        .decode(parts[5])
        .map_err(|_| ServerError::internal("Invalid stored password digest"))?;
    let dk = derive_scrypt(password.to_owned(), salt).await?;
    Ok(dk.len() == expected.len() && bool::from(dk.ct_eq(&expected)))
}

// ------------------------------------------------------------------------------------------------
// In-process Ed25519 Account SSH Keys (zero `ssh-keygen` subprocess!)
// ------------------------------------------------------------------------------------------------

pub struct AccountSshKeys {
    directory: PathBuf,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl AccountSshKeys {
    pub fn new(directory: PathBuf) -> Self {
        Self { directory, locks: Mutex::new(HashMap::new()) }
    }

    pub fn user_directory(&self, user_id: &str) -> ServerResult<PathBuf> {
        if !is_uuid_lower(user_id) {
            return Err(ServerError::forbidden("Invalid account"));
        }
        Ok(self.directory.join("users").join(user_id))
    }

    pub fn paths(&self, user_id: &str) -> ServerResult<SshIdentity> {
        let dir = self.user_directory(user_id)?;
        Ok(SshIdentity {
            identity_file: dir.join("ssh-key"),
            known_hosts_file: dir.join("known_hosts"),
        })
    }

    pub async fn identity(&self, user_id: &str) -> ServerResult<SshIdentity> {
        self.public_key(user_id).await?;
        self.paths(user_id)
    }

    pub async fn public_key(&self, user_id: &str) -> ServerResult<AccountSshKey> {
        let lock = {
            let mut map = self.locks.lock();
            map.entry(user_id.to_owned())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().await;
        let user_dir = self.user_directory(user_id)?;
        let identity_file = user_dir.join("ssh-key");
        let pub_file = user_dir.join("ssh-key.pub");
        let comment = format!("outpost-{user_id}");

        tokio::task::spawn_blocking(move || -> ServerResult<AccountSshKey> {
            ensure_private_dir(&user_dir)?;
            if !identity_file.exists() {
                let signing = SigningKey::generate(&mut OsRng);
                let kp = Ed25519Keypair::from(signing);
                let priv_key = PrivateKey::new(KeypairData::Ed25519(kp), comment.clone())
                    .map_err(|e| ServerError::service_unavailable(format!("Could not generate SSH key: {e}")))?;
                let priv_pem = priv_key
                    .to_openssh(LineEnding::LF)
                    .map_err(|e| ServerError::service_unavailable(format!("Could not encode SSH private key: {e}")))?;
                let pub_openssh = priv_key
                    .public_key()
                    .to_openssh()
                    .map_err(|e| ServerError::service_unavailable(format!("Could not encode SSH public key: {e}")))?;

                let tmp_priv = user_dir.join(format!("ssh-key.{}.tmp", Uuid::new_v4()));
                let tmp_pub = user_dir.join(format!("ssh-key.{}.tmp.pub", Uuid::new_v4()));
                std::fs::write(&tmp_pub, format!("{pub_openssh}\n"))?;
                std::fs::write(&tmp_priv, priv_pem.as_bytes())?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&tmp_priv, std::fs::Permissions::from_mode(0o600));
                    let _ = std::fs::set_permissions(&tmp_pub, std::fs::Permissions::from_mode(0o600));
                }
                std::fs::rename(&tmp_pub, &pub_file)?;
                if let Err(e) = std::fs::rename(&tmp_priv, &identity_file) {
                    let _ = std::fs::remove_file(&tmp_priv);
                    return Err(e.into());
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&identity_file, std::fs::Permissions::from_mode(0o600));
            }
            let public_key = std::fs::read_to_string(&pub_file)
                .map_err(|_| ServerError::service_unavailable("Your SSH key is invalid. Contact the Outpost administrator."))?
                .trim()
                .to_owned();
            let mut fields = public_key.split_whitespace();
            let key_type = fields.next().unwrap_or_default();
            let key_b64 = fields.next().unwrap_or_default();
            if key_type != "ssh-ed25519" || key_b64.is_empty() {
                return Err(ServerError::service_unavailable(
                    "Your SSH key is invalid. Contact the Outpost administrator.",
                ));
            }
            let blob = B64_STD.decode(key_b64).map_err(|_| {
                ServerError::service_unavailable("Your SSH key is invalid. Contact the Outpost administrator.")
            })?;
            let fp = B64_STD.encode(Sha256::digest(&blob));
            let fingerprint = format!("SHA256:{}", fp.trim_end_matches('='));
            Ok(AccountSshKey { public_key, fingerprint })
        })
        .await
        .map_err(|e| ServerError::internal(format!("SSH keygen task failed: {e}")))?
    }
}

// ------------------------------------------------------------------------------------------------
// Hosted Email Providers (`engagelab`, `smtp`, `webhook`, `log`)
// ------------------------------------------------------------------------------------------------

pub const EMAIL_PROVIDERS: [&str; 4] = ["engagelab", "smtp", "webhook", "log"];

#[derive(Debug, Clone)]
pub struct AccountEmail {
    pub to: String,
    pub subject: String,
    pub html: String,
    pub text: String,
    pub purpose: &'static str,
    pub link: String,
}

fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

pub fn build_account_email(name: &str, email: &str, url: &str, purpose: &'static str) -> AccountEmail {
    let verify = purpose == "verify";
    let title = if verify {
        "Verify your Outpost email"
    } else {
        "Reset your Outpost password"
    };
    let intro = if verify {
        "Confirm your email to open your private coding workspace."
    } else {
        "Use this link to choose a new password. Your existing sign-ins will be revoked."
    };
    let expiry = format!(
        "This link expires in {} and can be used once.",
        if verify { "24 hours" } else { "one hour" }
    );
    let ignore = "If you did not request this, you can ignore this email.";
    let cta = if verify { "Verify email" } else { "Reset password" };
    let text = format!("Hello {name},\n\n{intro}\n\n{url}\n\n{expiry}\n{ignore}");
    let html = format!(
        "<div style=\"font:16px/1.6 Arial,sans-serif;max-width:600px;margin:auto;color:#17253b\">\
         <h1 style=\"font-size:24px\">{title}</h1>\
         <p>Hello {},</p><p>{intro}</p>\
         <p><a style=\"display:inline-block;padding:12px 20px;background:#2563eb;color:white;border-radius:8px;text-decoration:none\" href=\"{}\">{cta}</a></p>\
         <p>{expiry}</p><p>{ignore}</p>\
         <p style=\"font-size:13px;word-break:break-all\">{}</p></div>",
        escape_html(name),
        escape_html(url),
        escape_html(url),
    );
    AccountEmail {
        to: email.to_owned(),
        subject: title.to_owned(),
        html,
        text,
        purpose,
        link: url.to_owned(),
    }
}

#[derive(Clone)]
pub enum AccountMailer {
    EngageLab {
        client: reqwest::Client,
        auth_header: String,
        from: String,
    },
    Smtp {
        transport: AsyncSmtpTransport<Tokio1Executor>,
        from: String,
    },
    Webhook {
        client: reqwest::Client,
        url: String,
        secret: Option<String>,
        from: Option<String>,
    },
    Log,
}

impl AccountMailer {
    pub fn from_env(env: &HashMap<String, String>) -> Result<Option<Self>, String> {
        let provider = env.get("OUTPOST_EMAIL").map(|s| s.trim()).unwrap_or("");
        if provider.is_empty() {
            return Ok(None);
        }
        let get_trimmed = |k: &str| -> Option<String> {
            env.get(k).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
        };
        let require = |names: &[&str]| -> Result<(), String> {
            let missing: Vec<&str> = names.iter().copied().filter(|k| get_trimmed(k).is_none()).collect();
            if missing.is_empty() {
                return Ok(());
            }
            let list = if missing.len() == 1 {
                missing[0].to_owned()
            } else {
                format!("{} and {}", missing[..missing.len() - 1].join(", "), missing[missing.len() - 1])
            };
            Err(format!("OUTPOST_EMAIL={provider} requires {list}."))
        };
        let http_client = || {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(15))
                .build()
                .map_err(|e| format!("HTTP client error: {e}"))
        };

        match provider {
            "engagelab" => {
                require(&["ENGAGE_LAB_USERNAME", "ENGAGE_LAB_API_KEY", "OUTPOST_EMAIL_FROM"])?;
                let user = env.get("ENGAGE_LAB_USERNAME").cloned().unwrap_or_default();
                let key = env.get("ENGAGE_LAB_API_KEY").cloned().unwrap_or_default();
                let from = env.get("OUTPOST_EMAIL_FROM").cloned().unwrap_or_default();
                let auth_header = format!("Basic {}", B64_STD.encode(format!("{user}:{key}")));
                Ok(Some(Self::EngageLab {
                    client: http_client()?,
                    auth_header,
                    from,
                }))
            }
            "smtp" => {
                require(&["OUTPOST_SMTP_HOST", "OUTPOST_EMAIL_FROM"])?;
                let host = get_trimmed("OUTPOST_SMTP_HOST").unwrap();
                let from = get_trimmed("OUTPOST_EMAIL_FROM").unwrap();
                let port_raw = get_trimmed("OUTPOST_SMTP_PORT");
                let security = get_trimmed("OUTPOST_SMTP_SECURITY").unwrap_or_else(|| {
                    if port_raw.as_deref() == Some("465") { "tls".into() } else { "starttls".into() }
                });
                let default_port = match security.as_str() {
                    "tls" => 465u16,
                    "starttls" => 587u16,
                    "none" => 25u16,
                    _ => return Err("OUTPOST_SMTP_SECURITY must be tls, starttls or none.".into()),
                };
                let port: u16 = match port_raw {
                    Some(ref p) => p
                        .parse::<u16>()
                        .ok()
                        .filter(|&n| n >= 1)
                        .ok_or_else(|| "OUTPOST_SMTP_PORT must be an integer between 1 and 65535.".to_owned())?,
                    None => default_port,
                };
                let user = get_trimmed("OUTPOST_SMTP_USERNAME");
                let pass = env.get("OUTPOST_SMTP_PASSWORD").filter(|s| !s.is_empty()).cloned();
                if user.is_some() != pass.is_some() {
                    return Err("Set both OUTPOST_SMTP_USERNAME and OUTPOST_SMTP_PASSWORD, or neither.".into());
                }
                let mut builder = match security.as_str() {
                    "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(&host)
                        .map_err(|e| format!("Invalid SMTP host: {e}"))?
                        .port(port),
                    "starttls" => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&host)
                        .map_err(|e| format!("Invalid SMTP host: {e}"))?
                        .port(port),
                    _ => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&host).port(port),
                }
                .timeout(Some(Duration::from_secs(30)));
                if let (Some(u), Some(p)) = (user, pass) {
                    builder = builder.credentials(Credentials::new(u, p));
                }
                Ok(Some(Self::Smtp { transport: builder.build(), from }))
            }
            "webhook" => {
                require(&["OUTPOST_EMAIL_WEBHOOK_URL"])?;
                let raw = get_trimmed("OUTPOST_EMAIL_WEBHOOK_URL").unwrap();
                let url = Url::parse(&raw).map_err(|_| "OUTPOST_EMAIL_WEBHOOK_URL must be a URL.".to_owned())?;
                if !url.username().is_empty() || url.password().is_some() {
                    return Err("OUTPOST_EMAIL_WEBHOOK_URL must not contain credentials.".into());
                }
                let host = url.host_str().unwrap_or_default();
                if url.scheme() != "https" && !(url.scheme() == "http" && is_loopback_name(host)) {
                    return Err("OUTPOST_EMAIL_WEBHOOK_URL must use HTTPS, or HTTP to this host only.".into());
                }
                Ok(Some(Self::Webhook {
                    client: http_client()?,
                    url: url.into(),
                    secret: get_trimmed("OUTPOST_EMAIL_WEBHOOK_SECRET"),
                    from: get_trimmed("OUTPOST_EMAIL_FROM"),
                }))
            }
            "log" => {
                tracing::warn!(
                    "OUTPOST_EMAIL=log writes verification and password reset links to the server log instead of sending them."
                );
                Ok(Some(Self::Log))
            }
            other => Err(format!(
                "OUTPOST_EMAIL must be {}, not {:?}.",
                EMAIL_PROVIDERS.join(", "),
                other
            )),
        }
    }

    pub async fn send(&self, msg: &AccountEmail) -> ServerResult<()> {
        let res: Result<(), String> = async {
            match self {
                Self::EngageLab { client, auth_header, from } => {
                    let body = serde_json::json!({
                        "from": from,
                        "to": [msg.to],
                        "body": { "subject": msg.subject, "content": { "html": msg.html, "text": msg.text } },
                    });
                    let resp = client
                        .post("https://email.api.engagelab.cc/v1/mail/send")
                        .header("authorization", auth_header)
                        .json(&body)
                        .send()
                        .await
                        .map_err(|e| e.to_string())?;
                    if !resp.status().is_success() {
                        Err(format!("EngageLab answered HTTP {}", resp.status().as_u16()))
                    } else {
                        Ok(())
                    }
                }
                Self::Smtp { transport, from } => {
                    let from_mb = from.parse().map_err(|e| format!("Invalid sender: {e}"))?;
                    let to_mb = msg.to.parse().map_err(|e| format!("Invalid recipient: {e}"))?;
                    let email = Message::builder()
                        .from(from_mb)
                        .to(to_mb)
                        .subject(&msg.subject)
                        .multipart(
                            MultiPart::alternative()
                                .singlepart(
                                    SinglePart::builder()
                                        .header(ContentType::TEXT_PLAIN)
                                        .body(msg.text.clone()),
                                )
                                .singlepart(
                                    SinglePart::builder()
                                        .header(ContentType::TEXT_HTML)
                                        .body(msg.html.clone()),
                                ),
                        )
                        .map_err(|e| e.to_string())?;
                    transport.send(email).await.map(|_| ()).map_err(|e| e.to_string())
                }
                Self::Webhook { client, url, secret, from } => {
                    let mut body = serde_json::json!({
                        "to": msg.to,
                        "subject": msg.subject,
                        "html": msg.html,
                        "text": msg.text,
                        "purpose": msg.purpose,
                        "link": msg.link,
                    });
                    if let Some(f) = from {
                        body["from"] = serde_json::Value::String(f.clone());
                    }
                    let mut req = client.post(url).json(&body);
                    if let Some(sec) = secret {
                        req = req.header("authorization", format!("Bearer {sec}"));
                    }
                    let resp = req.send().await.map_err(|e| e.to_string())?;
                    if !resp.status().is_success() {
                        Err(format!("the webhook answered HTTP {}", resp.status().as_u16()))
                    } else {
                        Ok(())
                    }
                }
                Self::Log => {
                    tracing::info!("Outpost email to {}: {}\n{}", msg.to, msg.subject, msg.link);
                    Ok(())
                }
            }
        }
        .await;
        res.map_err(|detail| {
            tracing::warn!("Could not send {} email: {detail}", msg.purpose);
            ServerError::bad_gateway("Email delivery failed. Please try resending the link later.")
        })
    }
}

// ------------------------------------------------------------------------------------------------
// Deployment (unified Local + Hosted)
// ------------------------------------------------------------------------------------------------

pub struct HostedConfig {
    pub public_url: Url,
    pub production: bool,
    pub mailer: Option<AccountMailer>,
    pub dummy_password_hash: String,
    pub ssh_keys: AccountSshKeys,
}

pub struct LocalConfig {
    pub machine_origin: Option<Url>,
}

pub enum DeploymentKind {
    Local(LocalConfig),
    Hosted(HostedConfig),
}

pub struct Deployment {
    pub directory: PathBuf,
    pub db: ServerDb,
    pub secret: String,
    pub kind: DeploymentKind,
}

impl Deployment {
    pub fn open_local(
        directory: PathBuf,
        machine_origin: Option<&str>,
        seed_local: bool,
        hostname: Option<&str>,
    ) -> ServerResult<Self> {
        let parsed_origin = if let Some(raw) = machine_origin.filter(|s| !s.trim().is_empty()) {
            let u = Url::parse(raw).map_err(|_| {
                ServerError::bad_request(
                    "OUTPOST_MACHINE_ORIGIN must be an HTTPS origin for a machine-only reverse proxy.",
                )
            })?;
            let host = u.host_str().unwrap_or_default();
            if u.scheme() != "https" || u.origin().ascii_serialization() != raw || is_loopback_name(host) {
                return Err(ServerError::bad_request(
                    "OUTPOST_MACHINE_ORIGIN must be an HTTPS origin for a machine-only reverse proxy.",
                ));
            }
            Some(u)
        } else {
            None
        };
        let db = ServerDb::open(&directory)?;
        let secret = db.connection_secret()?;
        if seed_local {
            let host = hostname
                .map(str::to_owned)
                .unwrap_or_else(system_hostname);
            let _ = db.seed_local_if_new_sync("local", &host)?;
        }
        Ok(Self {
            directory,
            db,
            secret,
            kind: DeploymentKind::Local(LocalConfig { machine_origin: parsed_origin }),
        })
    }

    pub async fn open_hosted(
        directory: PathBuf,
        public_url_raw: &str,
        production_override: Option<bool>,
        mailer_override: Option<Option<AccountMailer>>,
        env: &HashMap<String, String>,
    ) -> ServerResult<Self> {
        Self::open_web(directory, public_url_raw, production_override, mailer_override, env, true).await
    }

    pub(crate) async fn open_web(
        directory: PathBuf,
        public_url_raw: &str,
        production_override: Option<bool>,
        mailer_override: Option<Option<AccountMailer>>,
        env: &HashMap<String, String>,
        require_mail: bool,
    ) -> ServerResult<Self> {
        let public_url = Url::parse(public_url_raw).map_err(|_| {
            ServerError::bad_request(
                "PUBLIC_APP_URL must be an HTTP(S) origin without credentials, a path, or a query.",
            )
        })?;
        if !matches!(public_url.scheme(), "http" | "https")
            || !public_url.username().is_empty()
            || public_url.password().is_some()
            || public_url.path() != "/"
            || public_url.query().is_some()
            || public_url.fragment().is_some()
        {
            return Err(ServerError::bad_request(
                "PUBLIC_APP_URL must be an HTTP(S) origin without credentials, a path, or a query.",
            ));
        }
        let host = public_url.host_str().unwrap_or_default();
        let production = production_override.unwrap_or_else(|| {
            env.get("NODE_ENV").map(String::as_str) == Some("production") || !is_loopback_name(host)
        });
        if production && public_url.scheme() != "https" {
            return Err(ServerError::bad_request(
                "Hosted production mode requires an HTTPS PUBLIC_APP_URL.",
            ));
        }
        let mailer = match mailer_override {
            Some(m) => m,
            None => AccountMailer::from_env(env).map_err(ServerError::bad_request)?,
        };
        if production && require_mail && mailer.is_none() {
            return Err(ServerError::bad_request(format!(
                "Hosted production mode requires OUTPOST_EMAIL: {}.",
                EMAIL_PROVIDERS.join(", ")
            )));
        }
        let dummy_password_hash = hash_password(&random_token_b64url()).await?;
        let db = ServerDb::open(&directory)?;
        let secret = db.connection_secret()?;
        let _ = db.cleanup_expired_auth().await;
        let ssh_keys = AccountSshKeys::new(directory.clone());
        Ok(Self {
            directory,
            db,
            secret,
            kind: DeploymentKind::Hosted(HostedConfig {
                public_url,
                production,
                mailer,
                dummy_password_hash,
                ssh_keys,
            }),
        })
    }

    pub fn mode(&self) -> DeploymentMode {
        match self.kind {
            DeploymentKind::Local(_) => DeploymentMode::Local,
            DeploymentKind::Hosted(_) => DeploymentMode::Hosted,
        }
    }

    pub fn local_targets(&self) -> bool {
        matches!(self.kind, DeploymentKind::Local(_))
    }

    pub fn is_production(&self) -> bool {
        matches!(self.kind, DeploymentKind::Hosted(ref h) if h.production)
    }

    pub fn machine_origin(&self) -> Option<String> {
        match &self.kind {
            DeploymentKind::Local(l) => l.machine_origin.as_ref().map(|u| u.origin().ascii_serialization()),
            DeploymentKind::Hosted(_) => None,
        }
    }

    pub fn hosted(&self) -> Option<&HostedConfig> {
        match &self.kind {
            DeploymentKind::Hosted(h) => Some(h),
            DeploymentKind::Local(_) => None,
        }
    }

    /// Enforce deployment network policy (loopback, Host, Origin, `OUTPOST_MACHINE_ORIGIN`).
    pub fn admits(
        &self,
        client_ip: IpAddr,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
    ) -> Option<&'static str> {
        let host_hdr = headers.get(axum::http::header::HOST).and_then(|v| v.to_str().ok());
        let origin_hdr = headers.get(axum::http::header::ORIGIN).and_then(|v| v.to_str().ok());

        match &self.kind {
            DeploymentKind::Local(local) => {
                if !is_loopback_ip(client_ip) {
                    return Some(
                        "Outpost only accepts connections from this computer. Use an SSH tunnel for remote access.",
                    );
                }
                if let Some(ref m_origin) = local.machine_origin
                    && host_hdr == Some(url_host_port(m_origin).as_str())
                    && origin_hdr.is_none()
                    && is_machine_origin_path(method, path)
                {
                    return None;
                }
                let parsed_host = parse_host_header(host_hdr, "http:")?;
                if !is_loopback_name(parsed_host.host_str().unwrap_or_default()) {
                    return Some("Use the configured Outpost address.");
                }
                if let Some(orig) = origin_hdr {
                    let parsed_orig = parse_origin_header(Some(orig));
                    let ok = parsed_orig
                        .as_ref()
                        .and_then(|u| u.host_str())
                        .is_some_and(is_loopback_name);
                    if !ok {
                        return Some("Cross-origin requests are not allowed");
                    }
                }
                None
            }
            DeploymentKind::Hosted(hosted) => {
                if !hosted.production && !is_loopback_ip(client_ip) {
                    return Some("This development instance only accepts loopback connections.");
                }
                let proto = format!("{}:", hosted.public_url.scheme());
                let host_ok = parse_host_header(host_hdr, &proto).is_some_and(|u| {
                    url_host_port(&u) == url_host_port(&hosted.public_url)
                        || (!hosted.production && is_loopback_name(u.host_str().unwrap_or_default()))
                });
                if !host_ok {
                    return Some("Use the configured Outpost address.");
                }
                if let Some(orig) = origin_hdr {
                    let orig_ok = parse_origin_header(Some(orig)).is_some_and(|u| {
                        u.origin().ascii_serialization() == hosted.public_url.origin().ascii_serialization()
                            || (!hosted.production
                                && matches!(u.scheme(), "http" | "https")
                                && is_loopback_name(u.host_str().unwrap_or_default()))
                    });
                    if !orig_ok {
                        return Some("Cross-origin requests are not allowed");
                    }
                }
                None
            }
        }
    }

    pub fn origin_for_request(&self, headers: &HeaderMap) -> String {
        match &self.kind {
            DeploymentKind::Hosted(h) => h.public_url.origin().ascii_serialization(),
            DeploymentKind::Local(_) => {
                let host = headers
                    .get(axum::http::header::HOST)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("127.0.0.1");
                format!("http://{host}")
            }
        }
    }

    pub async fn owner_from_headers(&self, headers: &HeaderMap) -> ServerResult<Owner> {
        match &self.kind {
            DeploymentKind::Local(_) => Ok(Owner::local()),
            DeploymentKind::Hosted(_) => {
                let cookies = parse_cookies(headers);
                let token = cookies.get(SESSION_COOKIE).map(String::as_str).unwrap_or("");
                if !is_base64url_43(token) {
                    return Err(ServerError::unauthorized("Sign in to continue."));
                }
                let sess = self
                    .db
                    .find_web_session(sha256_hex(token.as_bytes()))
                    .await?
                    .ok_or_else(|| ServerError::unauthorized("Sign in to continue."))?;
                Ok(Owner { user_id: sess.user.id, login_id: sess.id })
            }
        }
    }

    pub async fn session_user_from_headers(&self, headers: &HeaderMap) -> ServerResult<Option<AccountUser>> {
        if self.mode() == DeploymentMode::Local {
            return Ok(None);
        }
        let cookies = parse_cookies(headers);
        let token = cookies.get(SESSION_COOKIE).map(String::as_str).unwrap_or("");
        if !is_base64url_43(token) {
            return Ok(None);
        }
        Ok(self
            .db
            .find_web_session(sha256_hex(token.as_bytes()))
            .await?
            .map(|s| s.user))
    }

    pub fn active_web_owner(&self, owner: &Owner) -> bool {
        match &self.kind {
            DeploymentKind::Local(_) => true,
            DeploymentKind::Hosted(_) => {
                if owner.login_id == "background" || owner.via_gateway() {
                    return self.account(&owner.user_id).is_some();
                }
                self.db.web_session_active_sync(&owner.user_id, &owner.login_id)
            }
        }
    }

    pub fn account(&self, user_id: &str) -> Option<AccountIdentity> {
        match &self.kind {
            DeploymentKind::Local(_) => (user_id == "local").then(|| AccountIdentity {
                account: DesktopAccount {
                    id: "local".into(),
                    name: "Local workspace".into(),
                    email: None,
                },
                revision: "local".into(),
            }),
            DeploymentKind::Hosted(_) => {
                let user = self.db.user_by_id_sync(user_id).ok().flatten()?;
                user.user.email_verified_at.as_ref()?;
                Some(AccountIdentity {
                    account: DesktopAccount {
                        id: user.user.id,
                        name: user.user.name,
                        email: Some(user.user.email),
                    },
                    revision: sha256_hex(user.password_hash.as_bytes()),
                })
            }
        }
    }

    pub async fn background_owners(&self) -> ServerResult<Vec<Owner>> {
        match &self.kind {
            DeploymentKind::Local(_) => Ok(vec![Owner::local()]),
            DeploymentKind::Hosted(_) => Ok(self
                .db
                .verified_user_ids()
                .await?
                .into_iter()
                .map(Owner::background)
                .collect()),
        }
    }

    pub async fn ssh_identity(&self, owner: &Owner) -> ServerResult<Option<SshIdentity>> {
        match &self.kind {
            DeploymentKind::Local(_) => Ok(None),
            DeploymentKind::Hosted(h) => Ok(Some(h.ssh_keys.identity(&owner.user_id).await?)),
        }
    }

    pub fn check_target_policy(&self, target: &Target) -> ServerResult<()> {
        if self.mode() == DeploymentMode::Hosted {
            match target {
                Target::Local { .. } | Target::Wsl { .. } => {
                    return Err(ServerError::bad_request(
                        "Hosted accounts cannot run sessions on the Outpost server itself.",
                    ));
                }
                Target::Ssh { identity_file: Some(_), .. } => {
                    return Err(ServerError::bad_request(
                        "Hosted workspaces use your account SSH key.",
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn is_machine_origin_path(method: &Method, path: &str) -> bool {
    if *method == Method::GET {
        if path == "/api/machine/connect"
            || path == "/api/install/machine.sh"
            || path == "/api/install/machine.ps1"
        {
            return true;
        }
        if let Some(rest) = path.strip_prefix("/api/install/")
            && let Some((platform, leaf)) = rest.split_once('/')
            && matches!(leaf, "binary" | "sha256")
            && matches!(
                platform,
                "linux-x64" | "linux-arm64" | "darwin-x64" | "darwin-arm64" | "windows-x64" | "windows-arm64"
            )
        {
            return true;
        }
        false
    } else if *method == Method::POST {
        matches!(path, "/api/machine/enroll" | "/api/machine/revoke")
    } else {
        false
    }
}

pub fn system_hostname() -> String {
    if let Ok(h) = std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME"))
        && !h.trim().is_empty()
    {
        return h.trim().to_owned();
    }
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        unsafe {
            if libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) == 0 {
                let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                if let Ok(s) = std::str::from_utf8(&buf[..end])
                    && !s.is_empty()
                {
                    return s.to_owned();
                }
            }
        }
    }
    "This computer".to_owned()
}

// ------------------------------------------------------------------------------------------------
// DesktopAccess: PKCE S256 app logins persisted in `outpost.sqlite:desktop_logins`
// ------------------------------------------------------------------------------------------------

struct PendingAuth {
    account_id: Option<String>,
    challenge: String,
    state: String,
    expires_at: i64,
    approved: Option<ApprovedAuth>,
}

struct ApprovedAuth {
    code_hash: String,
    user_id: String,
    revision: String,
}

pub struct DesktopAccess {
    deployment: Arc<Deployment>,
    requests: Mutex<HashMap<String, PendingAuth>>,
}

impl DesktopAccess {
    pub fn new(deployment: Arc<Deployment>) -> Self {
        Self { deployment, requests: Mutex::new(HashMap::new()) }
    }

    pub fn start(
        &self,
        challenge: String,
        state: String,
        account_id: Option<String>,
    ) -> ServerResult<DesktopAuthorization> {
        let now = now_ms();
        let mut map = self.requests.lock();
        map.retain(|_, req| req.expires_at > now);
        if map.len() >= 1000 {
            return Err(ServerError::too_many_requests(
                "Too many pending sign-ins. Try again later.",
            ));
        }
        let request_id = random_token_b64url();
        let expires_at = now + DESKTOP_AUTHORIZATION_LIFETIME_MS as i64;
        map.insert(
            request_id.clone(),
            PendingAuth { account_id, challenge, state, expires_at, approved: None },
        );
        Ok(DesktopAuthorization { request_id, expires_at: expires_at as u64 })
    }

    pub fn describe(&self, id: &str) -> ServerResult<(u64, Option<String>)> {
        let now = now_ms();
        let mut map = self.requests.lock();
        let Some(req) = map.get(id) else {
            return Err(ServerError::gone(
                "This sign-in request expired. Start again in Outpost Desktop.",
            ));
        };
        if req.expires_at <= now {
            map.remove(id);
            return Err(ServerError::gone(
                "This sign-in request expired. Start again in Outpost Desktop.",
            ));
        }
        if req.approved.is_some() {
            return Err(ServerError::conflict(
                "This sign-in request has already been approved.",
            ));
        }
        Ok((req.expires_at as u64, req.account_id.clone()))
    }

    pub fn approve(&self, id: &str, owner: &Owner, allow: bool) -> ServerResult<String> {
        let identity = self.deployment.account(&owner.user_id);
        if !self.deployment.active_web_owner(owner) || identity.is_none() {
            return Err(ServerError::unauthorized("Sign in to continue."));
        }
        let identity = identity.unwrap();
        let now = now_ms();
        let mut map = self.requests.lock();
        let Some(req) = map.get_mut(id) else {
            return Err(ServerError::gone(
                "This sign-in request expired. Start again in Outpost Desktop.",
            ));
        };
        if req.expires_at <= now {
            map.remove(id);
            return Err(ServerError::gone(
                "This sign-in request expired. Start again in Outpost Desktop.",
            ));
        }
        if req.approved.is_some() {
            return Err(ServerError::conflict(
                "This sign-in request has already been approved.",
            ));
        }
        if !allow {
            let state = req.state.clone();
            map.remove(id);
            return Ok(desktop_login_callback(&state, "denied"));
        }
        if let Some(ref expected) = req.account_id
            && expected != &owner.user_id
        {
            return Err(ServerError::forbidden(
                "Sign in with the same account as the website that opened the app.",
            ));
        }
        let code = random_token_b64url();
        let state = req.state.clone();
        req.approved = Some(ApprovedAuth {
            code_hash: sha256_b64url(code.as_bytes()),
            user_id: owner.user_id.clone(),
            revision: identity.revision,
        });
        req.expires_at = req.expires_at.min(now + 60_000);
        Ok(desktop_login_callback(&state, &code))
    }

    pub async fn exchange(&self, code: &str, verifier: &str) -> ServerResult<DesktopCredential> {
        let code_hash = sha256_b64url(code.as_bytes());
        let verifier_challenge = sha256_b64url(verifier.as_bytes());
        let now = now_ms();
        let approval = {
            let mut map = self.requests.lock();
            let found_id = map
                .iter()
                .find(|(_, r)| r.approved.as_ref().is_some_and(|a| a.code_hash == code_hash))
                .map(|(k, _)| k.clone());
            let Some(id) = found_id else {
                return Err(ServerError::unauthorized(
                    "This authorization code is invalid or expired. Start sign-in again.",
                ));
            };
            let req = map.remove(&id).unwrap();
            if req.expires_at <= now || req.challenge != verifier_challenge {
                return Err(ServerError::unauthorized(
                    "This authorization code is invalid or expired. Start sign-in again.",
                ));
            }
            req.approved.unwrap()
        };
        let identity = self.deployment.account(&approval.user_id);
        let Some(identity) = identity.filter(|id| id.revision == approval.revision) else {
            return Err(ServerError::unauthorized("Sign in again to continue."));
        };
        let token = format!("op_app_{}", random_token_b64url());
        let login_id = format!("{DESKTOP_OWNER_PREFIX}{}", Uuid::new_v4());
        let expires_at = now_ms() + DESKTOP_LOGIN_LIFETIME_MS as i64;
        self.deployment
            .db
            .insert_desktop_login(
                login_id,
                sha256_b64url(token.as_bytes()),
                approval.user_id,
                identity.revision,
                expires_at,
            )
            .await?;
        Ok(DesktopCredential {
            token,
            account: identity.account,
            expires_at: expires_at as u64,
        })
    }

    /// Unified owner liveness check for BOTH browser sessions and desktop app logins.
    pub fn active(&self, owner: &Owner) -> bool {
        if !owner.login_id.starts_with(DESKTOP_OWNER_PREFIX) {
            return self.deployment.active_web_owner(owner);
        }
        let Ok(Some(row)) = self
            .deployment
            .db
            .desktop_login_by_id_sync(&owner.login_id, &owner.user_id)
        else {
            return false;
        };
        if row.expires_at <= now_ms() {
            return false;
        }
        self.deployment
            .account(&owner.user_id)
            .is_some_and(|id| id.revision == row.revision)
    }

    pub fn authorize(&self, headers: &HeaderMap) -> ServerResult<Owner> {
        let auth = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let token = auth
            .strip_prefix("Bearer ")
            .filter(|t| t.starts_with("op_app_") && is_base64url_43(&t[7..]));
        let Some(token) = token else {
            return Err(ServerError::unauthorized(
                "App sign-in expired. Connect this server again.",
            ));
        };
        let row = self
            .deployment
            .db
            .desktop_login_by_token_hash_sync(&sha256_b64url(token.as_bytes()))?
            .ok_or_else(|| {
                ServerError::unauthorized("App sign-in expired. Connect this server again.")
            })?;
        let owner = Owner { user_id: row.user_id, login_id: row.id };
        if !self.active(&owner) {
            return Err(ServerError::unauthorized(
                "App sign-in expired. Connect this server again.",
            ));
        }
        Ok(owner)
    }

    pub fn describe_login(&self, owner: &Owner) -> ServerResult<DesktopLogin> {
        let row = self
            .deployment
            .db
            .desktop_login_by_id_sync(&owner.login_id, &owner.user_id)?
            .ok_or_else(|| ServerError::unauthorized("App sign-in expired."))?;
        let identity = self
            .deployment
            .account(&owner.user_id)
            .ok_or_else(|| ServerError::unauthorized("App sign-in expired."))?;
        if !self.active(owner) {
            return Err(ServerError::unauthorized("App sign-in expired."));
        }
        Ok(DesktopLogin { account: identity.account, expires_at: row.expires_at as u64 })
    }

    pub async fn revoke(&self, owner: &Owner) -> ServerResult<()> {
        self.deployment
            .db
            .revoke_desktop_login(owner.login_id.clone(), owner.user_id.clone())
            .await
    }

    pub fn close(&self) {
        self.requests.lock().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scrypt_password_and_ed25519_ssh_key_and_pkce_work() {
        let hash = hash_password("correct-horse-battery").await.unwrap();
        assert!(verify_password("correct-horse-battery", &hash).await.unwrap());
        assert!(!verify_password("wrong-password", &hash).await.unwrap());

        let tmp = tempfile::tempdir().unwrap();
        let keys = AccountSshKeys::new(tmp.path().to_path_buf());
        let uid = Uuid::new_v4().to_string();
        let pub1 = keys.public_key(&uid).await.unwrap();
        assert!(pub1.public_key.starts_with("ssh-ed25519 "));
        assert!(pub1.fingerprint.starts_with("SHA256:"));
        let pub2 = keys.public_key(&uid).await.unwrap();
        assert_eq!(pub1, pub2);

        let dep = Arc::new(Deployment::open_local(tmp.path().to_path_buf(), None, false, None).unwrap());
        let access = DesktopAccess::new(dep);
        let verifier = random_token_b64url();
        let challenge = sha256_b64url(verifier.as_bytes());
        let state = random_token_b64url();
        let auth = access.start(challenge, state.clone(), None).unwrap();
        let cb = access.approve(&auth.request_id, &Owner::local(), true).unwrap();
        let code = cb.strip_prefix(&format!("outpost://login/{state}/")).unwrap();
        let cred = access.exchange(code, &verifier).await.unwrap();
        assert!(cred.token.starts_with("op_app_"));
        let mut hdrs = HeaderMap::new();
        hdrs.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", cred.token).parse().unwrap(),
        );
        let owner = access.authorize(&hdrs).unwrap();
        assert!(access.active(&owner));
        access.revoke(&owner).await.unwrap();
        assert!(!access.active(&owner));
    }
}

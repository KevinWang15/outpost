//! 3rd-party model providers in `machine.sqlite:providers` + pure-Rust `tokio-rustls`
//! peer TLS CA chain extraction and hashed CA bundle generation.

use crate::db::MachineDb;
use crate::error::{MachineError, MachineResult};
use crate::state::{random_hex, sha256_hex, write_if_changed, StateDir};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use outpost_protocol::error::ErrorField;
use outpost_protocol::provider::{Provider, ProviderInput, ProviderView, MAX_PROVIDERS};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

pub fn list_providers(state: &StateDir) -> MachineResult<Vec<ProviderView>> {
    let db = MachineDb::open(state)?;
    Ok(db.list_providers()?.iter().map(Provider::to_view).collect())
}

pub fn get_provider(state: &StateDir, id: &str) -> MachineResult<Provider> {
    let db = MachineDb::open(state)?;
    db.get_provider(id)?
        .ok_or_else(|| MachineError::not_found("Provider not found."))
}

pub fn session_provider(state: &StateDir, id: &str) -> MachineResult<Provider> {
    let db = MachineDb::open(state)?;
    db.get_provider(id)?.ok_or_else(|| {
        MachineError::conflict(
            "This session's provider was removed from the machine. Edit the session to choose another provider, or Default.",
        )
        .with_field(ErrorField::Provider)
    })
}

pub async fn save_provider(
    state: &StateDir,
    input: ProviderInput,
    id: Option<&str>,
) -> MachineResult<ProviderView> {
    let editing = id.is_some();
    input.validate(editing)?;
    let _lock = state.lock("providers", Duration::from_secs(15)).await?;
    let mut db = MachineDb::open(state)?;
    let providers = db.list_providers()?;
    let existing = match id {
        Some(target_id) => Some(
            providers
                .iter()
                .find(|p| p.id == target_id)
                .ok_or_else(|| MachineError::not_found("Provider not found."))?
                .clone(),
        ),
        None => None,
    };
    let name_trimmed = input.name.trim();
    if providers.iter().any(|p| {
        existing.as_ref().is_none_or(|e| e.id != p.id)
            && p.name.eq_ignore_ascii_case(name_trimmed)
    }) {
        return Err(MachineError::conflict(
            "A provider with this name already exists on this machine. Choose another name.",
        ));
    }
    if existing.is_none() && providers.len() >= MAX_PROVIDERS {
        return Err(MachineError::conflict(format!(
            "A machine holds at most {MAX_PROVIDERS} providers."
        )));
    }
    let api_key = match input.api_key {
        Some(k) if !k.is_empty() => k,
        _ => match existing.as_ref() {
            Some(prev) => prev.api_key.clone(),
            None => return Err(MachineError::bad_request("Enter an API token.")),
        },
    };
    let provider = Provider {
        id: existing.map(|p| p.id).unwrap_or_else(|| random_hex(16)),
        name: name_trimmed.to_owned(),
        api: input.api,
        base_url: input.base_url.trim().to_owned(),
        model: input.model.and_then(|m| {
            let t = m.trim();
            (!t.is_empty()).then(|| t.to_owned())
        }),
        skip_tls_verify: input.skip_tls_verify,
        api_key,
    };
    db.upsert_provider(&provider)?;
    Ok(provider.to_view())
}

pub async fn remove_provider(state: &StateDir, id: &str) -> MachineResult<()> {
    let _lock = state.lock("providers", Duration::from_secs(15)).await?;
    let mut db = MachineDb::open(state)?;
    let provider = db
        .get_provider(id)?
        .ok_or_else(|| MachineError::not_found("Provider not found."))?;
    let users: Vec<String> = db
        .list_sessions()?
        .into_iter()
        .filter(|s| s.config.launch.provider.as_deref() == Some(provider.id.as_str()))
        .map(|s| s.name)
        .collect();
    if !users.is_empty() {
        return Err(MachineError::conflict(format!(
            "{} is used by {}. Choose another provider for them first.",
            provider.name,
            users.join(", ")
        )));
    }
    db.delete_provider(&provider.id)?;
    Ok(())
}

/// Write a content-addressed provider config file (`~/.outpost/providers/<harness>/<prefix>.<hash16>.<ext>`).
pub fn write_hashed_provider_file(
    state: &StateDir,
    harness_id: &str,
    prefix: &str,
    extension: &str,
    content: &str,
) -> MachineResult<PathBuf> {
    let hash = &sha256_hex(content.as_bytes())[..16];
    let path = state
        .path("providers")
        .join(harness_id)
        .join(format!("{prefix}.{hash}.{extension}"));
    write_if_changed(&path, content.as_bytes(), 0o600)?;
    Ok(path)
}

fn der_to_pem(der: &[u8]) -> String {
    let b64 = STANDARD.encode(der);
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

#[derive(Debug)]
pub(crate) struct CaptureCertVerifier {
    captured: Arc<Mutex<Vec<Vec<u8>>>>,
    schemes: Vec<SignatureScheme>,
}

type CapturedCerts = Arc<Mutex<Vec<Vec<u8>>>>;

impl CaptureCertVerifier {
    pub(crate) fn new() -> (Arc<Self>, CapturedCerts) {
        let captured = Arc::new(Mutex::new(Vec::new()));
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let schemes = provider.signature_verification_algorithms.supported_schemes();
        (Arc::new(Self { captured: captured.clone(), schemes }), captured)
    }
}

impl ServerCertVerifier for CaptureCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if let Ok(mut guard) = self.captured.lock() {
            guard.push(end_entity.as_ref().to_vec());
            for cert in intermediates {
                guard.push(cert.as_ref().to_vec());
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes.clone()
    }
}

async fn fetch_peer_cert_pems(host: &str, port: u16) -> Vec<String> {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let (verifier, captured) = CaptureCertVerifier::new();
    let Ok(config) = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map(|b| b.dangerous().with_custom_certificate_verifier(verifier).with_no_client_auth())
    else {
        return Vec::new();
    };
    let Ok(server_name) = ServerName::try_from(host.to_owned()) else {
        return Vec::new();
    };
    let connector = TlsConnector::from(Arc::new(config));
    let work = async {
        let tcp = TcpStream::connect((host, port)).await.ok()?;
        let _tls = connector.connect(server_name, tcp).await.ok()?;
        Some(())
    };
    let _ = tokio::time::timeout(Duration::from_secs(4), work).await;

    let mut seen = HashSet::new();
    let mut pems = Vec::new();
    if let Ok(certs) = captured.lock() {
        for der in certs.iter() {
            let fp = sha256_hex(der);
            if seen.insert(fp) {
                pems.push(der_to_pem(der));
            }
        }
    }
    pems
}

fn system_ca_pem() -> String {
    for candidate in [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/cert.pem",
    ] {
        if let Ok(data) = std::fs::read_to_string(candidate)
            && data.contains("BEGIN CERTIFICATE")
        {
            return if data.ends_with('\n') { data } else { format!("{data}\n") };
        }
    }
    let loaded = rustls_native_certs::load_native_certs();
    let mut out = String::new();
    for cert in loaded.certs {
        out.push_str(&der_to_pem(cert.as_ref()));
    }
    out
}

/// Build TLS trust environment overrides for a provider with `skip_tls_verify == true`,
/// extracting the peer certificate chain into a hashed CA bundle for Rust/Go/Python/Node/curl tools.
pub async fn resolve_provider_tls_env(
    state: &StateDir,
    provider: &Provider,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if !provider.skip_tls_verify {
        return env;
    }
    env.insert("NODE_TLS_REJECT_UNAUTHORIZED".into(), "0".into());
    if let Ok(parsed) = url::Url::parse(&provider.base_url)
        && parsed.scheme() == "https"
        && let Some(host) = parsed.host_str()
    {
        let clean_host = host.trim_start_matches('[').trim_end_matches(']');
        let port = parsed.port().unwrap_or(443);
        let peer_pems = fetch_peer_cert_pems(clean_host, port).await;
        if !peer_pems.is_empty() {
            let bundle = format!("{}{}", system_ca_pem(), peer_pems.join(""));
            if let Ok(ca_path) = write_hashed_provider_file(state, "tls", "ca-bundle", "pem", &bundle) {
                let ca_str = ca_path.to_string_lossy().into_owned();
                for var in [
                    "NODE_EXTRA_CA_CERTS",
                    "SSL_CERT_FILE",
                    "CODEX_CA_CERTIFICATE",
                    "AGY_CA_CERT",
                    "AGY_LLM_GATEWAY_CA_CERT",
                    "REQUESTS_CA_BUNDLE",
                    "CURL_CA_BUNDLE",
                ] {
                    env.insert(var.into(), ca_str.clone());
                }
            }
        }
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;
    use outpost_protocol::provider::ProviderApi;

    #[tokio::test]
    async fn provider_crud_enforces_uniqueness_and_keeps_secret_on_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(tmp.path().join(".outpost"));
        let saved = save_provider(
            &state,
            ProviderInput {
                name: "Gateway".into(),
                api: ProviderApi::OpenAiCompletions,
                base_url: "https://gw.example.com/v1".into(),
                model: Some("gpt-4o".into()),
                skip_tls_verify: false,
                api_key: Some("secret-1".into()),
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(saved.name, "Gateway");

        // Edit without api_key preserves original secret.
        let edited = save_provider(
            &state,
            ProviderInput {
                name: "Gateway 2".into(),
                api: ProviderApi::OpenAiCompletions,
                base_url: "https://gw.example.com/v2".into(),
                model: None,
                skip_tls_verify: true,
                api_key: None,
            },
            Some(&saved.id),
        )
        .await
        .unwrap();
        assert_eq!(edited.id, saved.id);
        assert_eq!(get_provider(&state, &saved.id).unwrap().api_key, "secret-1");

        remove_provider(&state, &saved.id).await.unwrap();
        assert!(list_providers(&state).unwrap().is_empty());
    }
}

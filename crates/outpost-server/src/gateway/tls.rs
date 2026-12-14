//! The Gateway presents a normal TLS server certificate. Verify the chain
//! and hostname first, then the pin, before sending either kind of token.
use crate::{db::sha256_b64url, error::ServerError, logs::is_internal_ip};
use anyhow::{Context, Result, ensure};
use rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject},
};
use serde::Deserialize;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    net::{TcpStream, lookup_host},
    sync::OnceCell,
};
use tokio_rustls::{TlsAcceptor, TlsConnector, client::TlsStream};
use x509_cert::{
    Certificate,
    der::{Decode, Encode},
};

#[derive(Clone, Deserialize, serde::Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ServerTls {
    pub certificate: PathBuf,
    pub private_key: PathBuf,
}

#[allow(deprecated, reason = "Outpost's cross-platform TLS builds use ring")]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

impl ServerTls {
    pub fn acceptor(&self) -> Result<(TlsAcceptor, Duration, String)> {
        let chain =
            CertificateDer::pem_file_iter(&self.certificate)?.collect::<Result<Vec<_>, _>>()?;
        let key = PrivateKeyDer::from_pem_file(&self.private_key)?;
        let (expires, pin) = inspect(&chain)?;
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(chain, key)?;
        config.send_tls13_tickets = 0;
        Ok((TlsAcceptor::from(Arc::new(config)), expires, pin))
    }
}

fn native_roots() -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    roots
}

#[derive(Clone)]
pub(super) struct Client {
    tls: Arc<OnceCell<TlsConnector>>,
    public_only: bool,
}

impl Client {
    pub fn new(public_only: bool) -> Self {
        Self { tls: Arc::default(), public_only }
    }

    #[cfg(test)]
    pub fn with_roots(roots: RootCertStore) -> Self {
        let client = Self::new(false);
        assert!(client.tls.set(connector(roots).unwrap()).is_ok());
        client
    }

    pub async fn connect(&self, host: String, port: u16) -> Result<TlsStream<TcpStream>> {
        // The token contains a user-supplied destination. On every dial, including
        // reconnects, use exactly the addresses checked here without a second lookup.
        let addresses: Vec<_> = lookup_host((host.as_str(), port)).await?.collect();
        if self.public_only && addresses.iter().any(|addr| is_internal_ip(addr.ip())) {
            return Err(ServerError::bad_request(
                "This server can only connect to a Gateway with a public address.",
            )
            .into());
        }
        let tls = self
            .tls
            .get_or_try_init(|| async {
                connector(tokio::task::spawn_blocking(native_roots).await?)
            })
            .await?;
        let tcp = TcpStream::connect(addresses.as_slice()).await?;
        tcp.set_nodelay(true)?;
        Ok(tls.connect(ServerName::try_from(host)?, tcp).await?)
    }
}

fn connector(roots: RootCertStore) -> Result<TlsConnector> {
    ensure!(!roots.is_empty(), "no trusted TLS roots");
    let mut config = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.resumption = rustls::client::Resumption::disabled();
    Ok(TlsConnector::from(Arc::new(config)))
}

pub(super) fn inspect(chain: &[CertificateDer<'_>]) -> Result<(Duration, String)> {
    let mut end = Duration::MAX;
    let mut pin = None;
    for cert in chain {
        let parsed = Certificate::from_der(cert.as_ref())
            .map_err(|_| anyhow::anyhow!("invalid X.509 certificate"))?;
        if pin.is_none() {
            pin = Some(sha256_b64url(
                &parsed
                    .tbs_certificate
                    .subject_public_key_info
                    .to_der()
                    .map_err(|_| anyhow::anyhow!("invalid Gateway public key"))?,
            ));
        }
        end = end.min(parsed.tbs_certificate.validity.not_after.to_unix_duration());
    }
    Ok((end, pin.context("missing Gateway certificate")?))
}

pub(super) fn lifetime(expires: Duration) -> Result<Duration> {
    expires.checked_sub(std::time::UNIX_EPOCH.elapsed()?).context("Gateway certificate expired")
}

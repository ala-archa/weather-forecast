//! Mutual TLS of the private listener.

use std::error::Error;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rustls::client::danger::HandshakeSignatureValid;
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::time_provider::TimeProvider;
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, RootCertStore, ServerConfig,
    SignatureScheme, version,
};
use tokio_rustls::TlsAcceptor;
use webpki::{EndEntityCert, KeyUsage};

use ala::config::EdgeSync;
use ala::node::log;
use ala::wire::Moment;

use crate::clock::SharedClock;

/// Certificates that end sooner are reported in the log.
const RENEW_BEFORE: Duration = Duration::from_secs(30 * 24 * 3600);

/// Certificates are judged by the clock of the node. An untrusted clock does not make
/// the checks weaker, a wrong time only refuses more.
impl TimeProvider for SharedClock {
    fn current_time(&self) -> Option<UnixTime> {
        let (Moment::Trusted(now) | Moment::Untrusted(now)) = self.moment().ok()?;
        let seconds = u64::try_from(now.second().unix()).ok()?;
        Some(UnixTime::since_unix_epoch(Duration::from_secs(seconds)))
    }
}

/// Certificates of this node.
pub struct Identity {
    chain: Vec<CertificateDer<'static>>,
    roots: Arc<RootCertStore>,
    provider: Arc<CryptoProvider>,
}

impl Identity {
    /// Reads the files and prepares a listener that lets in only the named client.
    pub fn load(
        settings: &EdgeSync,
        clock: Arc<SharedClock>,
    ) -> Result<(Self, TlsAcceptor), Box<dyn Error>> {
        let chain = certificates(&settings.server_cert)?;
        let key = PrivateKeyDer::from_pem_file(&settings.server_key)
            .map_err(|error| format!("{}: {error}", settings.server_key.display()))?;
        let mut roots = RootCertStore::empty();
        // The old and the new authority are both here while they replace each other.
        for authority in certificates(&settings.ca)? {
            roots
                .add(authority)
                .map_err(|error| format!("{}: {error}", settings.ca.display()))?;
        }
        let roots = Arc::new(roots);
        let provider = Arc::new(aws_lc_rs::default_provider());

        let verifier = NamedClient {
            name: settings.client_san.clone(),
            chain: WebPkiClientVerifier::builder_with_provider(
                Arc::clone(&roots),
                Arc::clone(&provider),
            )
            .build()?,
            warned: AtomicBool::new(false),
        };
        let mut config = ServerConfig::builder_with_details(Arc::clone(&provider), clock)
            .with_protocol_versions(&[&version::TLS13])?
            .with_client_cert_verifier(Arc::new(verifier))
            .with_single_cert(chain.clone(), key)?;
        // A resumed session would skip the check of the certificate.
        config.send_tls13_tickets = 0;
        let identity = Self {
            chain,
            roots,
            provider,
        };
        Ok((identity, TlsAcceptor::from(Arc::new(config))))
    }

    /// Warns when the certificate of this node is or soon will be of no use.
    pub fn check(&self, now: UnixTime) {
        for (when, after) in [("now", Duration::ZERO), ("in 30 days", RENEW_BEFORE)] {
            if let Err(error) = self.is_valid_at(later(now, after)) {
                log(
                    "sync",
                    format_args!("own certificate is not valid {when}: {error}"),
                );
                return;
            }
        }
    }

    fn is_valid_at(&self, time: UnixTime) -> Result<(), webpki::Error> {
        let Some((leaf, intermediates)) = self.chain.split_first() else {
            return Err(webpki::Error::BadDer);
        };
        EndEntityCert::try_from(leaf)?.verify_for_usage(
            self.provider.signature_verification_algorithms.all,
            &self.roots.roots,
            intermediates,
            time,
            KeyUsage::server_auth(),
            None,
            None,
        )?;
        Ok(())
    }
}

fn certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    let failed = |error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
    let found: Vec<_> = CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect)
        .map_err(|error| failed(&error))?;
    if found.is_empty() {
        return Err(failed(&"holds no certificates"));
    }
    Ok(found)
}

fn later(time: UnixTime, by: Duration) -> UnixTime {
    UnixTime::since_unix_epoch(Duration::from_secs(time.as_secs()).saturating_add(by))
}

/// Compares the names as they are written, so a wildcard does not stand for our client.
fn is_named(certificate: &CertificateDer<'_>, name: &str) -> bool {
    EndEntityCert::try_from(certificate).is_ok_and(|certificate| {
        certificate
            .valid_dns_names()
            .any(|found| found.eq_ignore_ascii_case(name))
    })
}

/// Any certificate of our authority would pass the usual check, this one also wants
/// the name of the valley server.
#[derive(Debug)]
struct NamedClient {
    name: String,
    chain: Arc<dyn ClientCertVerifier>,
    /// Whether the log already tells that the certificate of the client ends soon.
    warned: AtomicBool,
}

impl ClientCertVerifier for NamedClient {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        self.chain.root_hint_subjects()
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        let verify = |time| {
            self.chain
                .verify_client_cert(end_entity, intermediates, time)
        };
        let verified = verify(now)?;
        if !is_named(end_entity, &self.name) {
            return Err(CertificateError::NotValidForName.into());
        }
        if verify(later(now, RENEW_BEFORE)).is_err() && !self.warned.swap(true, Ordering::Relaxed) {
            log("sync", "certificate of the client ends in 30 days");
        }
        Ok(verified)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.chain.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.chain.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.chain.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests;

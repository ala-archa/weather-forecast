//! Mutual TLS of the private listener.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rustls::client::danger::HandshakeSignatureValid;
use rustls::pki_types::{CertificateDer, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, ServerConfig, SignatureScheme,
    version,
};
use tokio_rustls::TlsAcceptor;
use webpki::EndEntityCert;

use ala::config::EdgeSync;
use ala::node::{SharedClock, log};
use ala::tls::{Identity, RENEW_BEFORE, Role, later};

/// Reads the certificates and prepares a listener that lets in only the named client.
pub fn acceptor(
    settings: &EdgeSync,
    clock: Arc<SharedClock>,
) -> Result<(Identity, TlsAcceptor), Box<dyn Error>> {
    let (identity, key) = Identity::load(
        Role::Server,
        &settings.server_cert,
        &settings.server_key,
        &settings.ca,
    )?;
    let verifier = NamedClient {
        name: settings.client_san.clone(),
        chain: WebPkiClientVerifier::builder_with_provider(
            Arc::clone(&identity.roots),
            Arc::clone(&identity.provider),
        )
        .build()?,
        warned: AtomicBool::new(false),
    };
    let mut config = ServerConfig::builder_with_details(Arc::clone(&identity.provider), clock)
        .with_protocol_versions(&[&version::TLS13])?
        .with_client_cert_verifier(Arc::new(verifier))
        .with_single_cert(identity.chain.clone(), key)?;
    // A resumed session would skip the check of the certificate.
    config.send_tls13_tickets = 0;
    Ok((identity, TlsAcceptor::from(Arc::new(config))))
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

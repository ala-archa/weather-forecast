//! Certificates of a node, the same for both ends of the private link.

use std::error::Error;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::RootCertStore;
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, UnixTime};
use rustls::time_provider::TimeProvider;
use webpki::{EndEntityCert, KeyUsage};

use crate::node::{SharedClock, log};
use crate::wire::Moment;

/// Certificates that end sooner are reported in the log.
pub const RENEW_BEFORE: Duration = Duration::from_secs(30 * 24 * 3600);

/// Certificates are judged by the clock of the node. An untrusted clock does not make
/// the checks weaker, a wrong time only refuses more.
impl TimeProvider for SharedClock {
    fn current_time(&self) -> Option<UnixTime> {
        let (Moment::Trusted(now) | Moment::Untrusted(now)) = self.moment().ok()?;
        let seconds = u64::try_from(now.second().unix()).ok()?;
        Some(UnixTime::since_unix_epoch(Duration::from_secs(seconds)))
    }
}

/// What a node shows to the other one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Client,
    Server,
}

/// Certificates of this node and the authorities it trusts.
pub struct Identity {
    pub chain: Vec<CertificateDer<'static>>,
    pub roots: Arc<RootCertStore>,
    pub provider: Arc<CryptoProvider>,
    role: Role,
}

impl Identity {
    /// Reads the files. The key goes to the connection and is not kept here.
    pub fn load(
        role: Role,
        certificate: &Path,
        key: &Path,
        authorities: &Path,
    ) -> Result<(Self, PrivateKeyDer<'static>), Box<dyn Error>> {
        let chain = certificates(certificate)?;
        let key = PrivateKeyDer::from_pem_file(key)
            .map_err(|error| format!("{}: {error}", key.display()))?;
        let mut roots = RootCertStore::empty();
        // The old and the new authority are both here while they replace each other.
        for authority in certificates(authorities)? {
            roots
                .add(authority)
                .map_err(|error| format!("{}: {error}", authorities.display()))?;
        }
        let identity = Self {
            chain,
            roots: Arc::new(roots),
            provider: Arc::new(aws_lc_rs::default_provider()),
            role,
        };
        Ok((identity, key))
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
        let usage = match self.role {
            Role::Client => KeyUsage::client_auth(),
            Role::Server => KeyUsage::server_auth(),
        };
        EndEntityCert::try_from(leaf)?.verify_for_usage(
            self.provider.signature_verification_algorithms.all,
            &self.roots.roots,
            intermediates,
            time,
            usage,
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

pub fn later(time: UnixTime, by: Duration) -> UnixTime {
    UnixTime::since_unix_epoch(Duration::from_secs(time.as_secs()).saturating_add(by))
}

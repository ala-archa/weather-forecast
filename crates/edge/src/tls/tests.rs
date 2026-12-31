#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use rustls::pki_types::ServerName;
use rustls::pki_types::pem::PemObject;

use super::*;

/// Holds the names `*.hut.test` and `Plain.hut.test`, its dates and key do not matter.
const CERTIFICATE: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIIBozCCAUigAwIBAgIUMDTlffuRmgjqrw/CJ9dzugOLTFgwCgYIKoZIzj0EAwIw\n\
EzERMA8GA1UEAwwId2lsZGNhcmQwHhcNMjYxMjMxMDYxNzQ2WhcNMjcwMTAxMDYx\n\
NzQ2WjATMREwDwYDVQQDDAh3aWxkY2FyZDBZMBMGByqGSM49AgEGCCqGSM49AwEH\n\
A0IABNirWYSTxP0ulRtFTrobxbmhabUiOi/JDaWf++rxmf/13/f6k3R8818Om9JW\n\
4xwMNXF4sVJn7Ltbas3a3MsVzL2jejB4MB0GA1UdDgQWBBRtBAlVe4bXyo509Tp/\n\
/nRH0LjjazAfBgNVHSMEGDAWgBRtBAlVe4bXyo509Tp//nRH0LjjazAPBgNVHRMB\n\
Af8EBTADAQH/MCUGA1UdEQQeMByCCiouaHV0LnRlc3SCDlBsYWluLmh1dC50ZXN0\n\
MAoGCCqGSM49BAMCA0kAMEYCIQCR4Lb+guKd4bYwnSSZrjP+/xgLoRUac9vBgbxk\n\
XTR8lwIhAI4XsJg2B5XUZBSoK5ncKi1VH7aKwKF/0V9ZgHNhqmuf\n\
-----END CERTIFICATE-----\n";

#[test]
fn client_is_known_by_its_exact_name() {
    let certificate = CertificateDer::from_pem_slice(CERTIFICATE.as_bytes()).unwrap();
    assert!(is_named(&certificate, "plain.hut.test"));
    assert!(!is_named(&certificate, "hut.test"));
    assert!(!is_named(&certificate, "wildcard"));

    // The library alone would take the wildcard for our client.
    let name = ServerName::try_from("valley.hut.test").unwrap();
    let parsed = EndEntityCert::try_from(&certificate).unwrap();
    assert!(parsed.verify_is_valid_for_subject_name(&name).is_ok());
    assert!(!is_named(&certificate, "valley.hut.test"));

    assert!(!is_named(
        &CertificateDer::from(vec![0; 10]),
        "plain.hut.test"
    ));
}

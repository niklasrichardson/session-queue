//! Computers for the tests of the network part.

use std::sync::Arc;

use rcgen::{
    CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, PKCS_ED25519,
    SignatureAlgorithm,
};
use rustls::client::ResolvesClientCert;
use rustls::crypto::SupportedKxGroup;
use rustls::crypto::aws_lc_rs::{default_provider, kx_group};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::sign::{CertifiedKey, Signer, SigningKey, SingleCertAndKey};
use rustls::{ClientConfig, SignatureScheme};

use super::tls::{self, Identity, Pins};
use crate::values::Fingerprint;

type Groups = &'static [&'static dyn SupportedKxGroup];
pub static HYBRID: Groups = &[kx_group::X25519MLKEM768];
pub static CLASSIC: Groups = &[kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1];

/// One computer, with a key that only this test has.
pub struct Side {
    pub cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

impl Side {
    pub fn new() -> Self {
        Self::with(&PKCS_ED25519, |_| {})
    }

    pub fn ecdsa() -> Self {
        Self::with(&PKCS_ECDSA_P256_SHA256, |_| {})
    }

    pub fn expired() -> Self {
        Self::with(&PKCS_ED25519, |params| {
            params.not_before = rcgen::date_time_ymd(1990, 1, 1);
            params.not_after = rcgen::date_time_ymd(1991, 1, 1);
        })
    }

    fn with(algorithm: &'static SignatureAlgorithm, edit: impl Fn(&mut CertificateParams)) -> Self {
        let key = KeyPair::generate_for(algorithm).unwrap();
        let mut params = CertificateParams::new(Vec::new()).unwrap();
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, "cq-bridge");
        edit(&mut params);
        let cert = params.self_signed(&key).unwrap();
        Self {
            cert: cert.der().clone(),
            key: PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        }
    }

    pub fn pin(&self) -> Fingerprint {
        Fingerprint::of(&self.cert)
    }

    /// Accepts this computer only.
    pub fn pinned(&self) -> Arc<Pins> {
        Pins::new(vec![self.pin()])
    }

    pub fn identity(&self) -> Identity {
        self.offering(HYBRID)
    }

    pub fn offering(&self, groups: Groups) -> Identity {
        let (cert, key) = (self.cert.clone(), self.key.clone_key());
        Identity::with_groups(cert, key, groups.to_vec()).unwrap()
    }

    /// Send `chain` with this key, whatever it holds: the usual functions of
    /// the library refuse a certificate and a key that do not belong
    /// together.
    pub fn showing(&self, chain: Vec<CertificateDer<'static>>) -> Arc<SingleCertAndKey> {
        let key = default_provider()
            .key_provider
            .load_private_key(self.key.clone_key())
            .unwrap();
        let key = Arc::new(Stubborn(key));
        Arc::new(SingleCertAndKey::from(CertifiedKey::new(chain, key)))
    }
}

/// The settings of a dialler that shows no certificate.
pub fn anonymous(listener: &Side) -> ClientConfig {
    let mut config = tls::dialler(&Side::new().identity(), listener.pinned()).unwrap();
    config.client_auth_cert_resolver = Arc::new(Nothing);
    config
}

#[derive(Debug)]
struct Nothing;

impl ResolvesClientCert for Nothing {
    fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        None
    }

    fn has_certs(&self) -> bool {
        false
    }
}

/// A key that signs also when the other side accepts none of its schemes.
#[derive(Debug)]
struct Stubborn(Arc<dyn SigningKey>);

impl SigningKey for Stubborn {
    fn choose_scheme(&self, _: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        self.0.choose_scheme(&[
            SignatureScheme::ED25519,
            SignatureScheme::ECDSA_NISTP256_SHA256,
        ])
    }

    fn algorithm(&self) -> rustls::SignatureAlgorithm {
        self.0.algorithm()
    }
}

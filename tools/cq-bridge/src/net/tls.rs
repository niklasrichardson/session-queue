//! The TLS settings of `docs/BRIDGE.md`, sections 5.5 and 5.6. Everything that
//! decides who may connect is here: TLS 1.3 only, one key exchange group, one
//! certificate on each side, compared with the fingerprints in force.

#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::{Arc, OnceLock};

use rustls::client::Resumption;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::aws_lc_rs::{default_provider, kx_group};
use rustls::crypto::{
    CryptoProvider, SupportedKxGroup, WebPkiSupportedAlgorithms, verify_tls13_signature,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::NoServerSessionStorage;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{
    AlertDescription, CertificateError, ClientConfig, ClientConnection, CommonState,
    DigitallySignedStruct, DistinguishedName, Error, NamedGroup, PeerIncompatible, ProtocolVersion,
    ServerConfig, ServerConnection, SignatureScheme,
};

use crate::keys::KeyFile;
use crate::pem;
use crate::values::Fingerprint;

/// The name of the protocol, with its main version (section 6.7).
const ALPN: &[u8] = b"cq-bridge/1";
/// The only key exchange group of `cq-bridge/1`.
const GROUP: NamedGroup = NamedGroup::X25519MLKEM768;

/// The key and the certificate that this computer shows, ready for use. Made
/// once for each key, not for each connection or each look at the rules. The
/// private key is inside the TLS library and cannot be read out of it here.
pub struct Identity {
    pub fingerprint: Fingerprint,
    provider: Arc<CryptoProvider>,
    shown: Arc<SingleCertAndKey>,
}

impl Identity {
    /// Takes the file, so its text with the private key does not stay.
    pub fn new(file: KeyFile) -> Result<Self, String> {
        let text = std::str::from_utf8(&file.bytes).map_err(|_| "the key file is not text")?;
        let (key, certificate) = pem::read(text)?;
        let key = PrivatePkcs8KeyDer::from(key).into();
        let groups = vec![kx_group::X25519MLKEM768];
        Self::with_groups(certificate.into(), key, groups)
    }

    /// The tests make other sides with it, which offer what `cq-bridge`
    /// never does.
    pub(super) fn with_groups(
        certificate: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
        groups: Vec<&'static dyn SupportedKxGroup>,
    ) -> Result<Self, String> {
        let fingerprint = Fingerprint::of(&certificate);
        let provider = CryptoProvider {
            kx_groups: groups,
            ..default_provider()
        };
        // The text of the library is not passed on: it is about the key.
        let pair = CertifiedKey::from_der(vec![certificate], key, &provider)
            .map_err(|_| "the TLS library does not accept the key file")?;
        Ok(Self {
            fingerprint,
            provider: Arc::new(provider),
            shown: Arc::new(SingleCertAndKey::from(pair)),
        })
    }

    /// A random number below `end`, for waits. Not for a secret.
    pub fn random_below(&self, end: u32) -> u32 {
        let mut bytes = [0; 4];
        // Without a random number, every wait is the shortest one.
        let _ = self.provider.secure_random.fill(&mut bytes);
        u32::from_be_bytes(bytes) % end.max(1)
    }
}

/// Without the key.
impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

/// The verifier of both sides: exactly one certificate, and it is one of the
/// `allowed`. Its names and dates are not looked at. The proof that the other
/// side has the key stays with the library.
#[derive(Debug)]
pub struct Pins {
    allowed: Vec<Fingerprint>,
    schemes: WebPkiSupportedAlgorithms,
    refused: OnceLock<Problem>,
}

impl Pins {
    pub fn new(allowed: Vec<Fingerprint>) -> Arc<Self> {
        Arc::new(Self {
            allowed,
            schemes: only_ed25519(),
            refused: OnceLock::new(),
        })
    }

    /// What was not accepted, for the log.
    pub fn refused(&self) -> Option<Problem> {
        self.refused.get().copied()
    }

    fn check(&self, cert: &CertificateDer, others: &[CertificateDer]) -> Result<(), Error> {
        let fingerprint = Fingerprint::of(cert);
        let problem = if !others.is_empty() {
            Problem::MoreThanOneCertificate
        } else if self.allowed.contains(&fingerprint) {
            return Ok(());
        } else {
            Problem::UnknownCertificate(fingerprint)
        };
        let _ = self.refused.set(problem);
        // The other side gets the alert `access_denied`.
        Err(CertificateError::ApplicationVerificationFailure.into())
    }

    fn signature(
        &self,
        message: &[u8],
        cert: &CertificateDer,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, signed, &self.schemes)
    }
}

/// The offer to the other side is only a request, so the check itself must
/// know no other kind of key.
pub fn only_ed25519() -> WebPkiSupportedAlgorithms {
    let mapping = default_provider()
        .signature_verification_algorithms
        .mapping
        .split(|(scheme, _)| *scheme != SignatureScheme::ED25519)
        .find(|found| !found.is_empty())
        .expect("the TLS library knows Ed25519");
    WebPkiSupportedAlgorithms {
        all: mapping[0].1,
        mapping,
    }
}

/// TLS 1.2 is not compiled in, so nothing can ask for it.
fn no_tls12() -> Result<HandshakeSignatureValid, Error> {
    Err(Error::General("TLS 1.2 is off".to_owned()))
}

impl ServerCertVerifier for Pins {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        others: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(cert, others)
            .map(|()| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        no_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.signature(message, cert, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

impl ClientCertVerifier for Pins {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        cert: &CertificateDer<'_>,
        others: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(cert, others)
            .map(|()| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        no_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.signature(message, cert, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// The settings of the listener. They are made for each connection, with the
/// fingerprints that are in force at that moment.
pub fn listener(own: &Identity, pins: Arc<Pins>) -> Result<ServerConfig, Error> {
    let mut config = ServerConfig::builder_with_provider(own.provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(pins)
        .with_cert_resolver(own.shown.clone());
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.max_tls13_tickets = 0;
    config.max_early_data_size = 0;
    config.send_half_rtt_data = false;
    Ok(config)
}

/// The settings of the dialler, with the fingerprints of the one computer
/// that it dials.
pub fn dialler(own: &Identity, pins: Arc<Pins>) -> Result<ClientConfig, Error> {
    let mut config = ClientConfig::builder_with_provider(own.provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(pins)
        .with_client_cert_resolver(own.shown.clone());
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.resumption = Resumption::disabled();
    config.enable_sni = false;
    config.enable_early_data = false;
    Ok(config)
}

pub fn accept(own: &Identity, pins: Arc<Pins>) -> Result<ServerConnection, Error> {
    ServerConnection::new(Arc::new(listener(own, pins)?))
}

pub fn dial(own: &Identity, pins: Arc<Pins>) -> Result<ClientConnection, Error> {
    // Not sent and not checked, but the library wants one.
    let name = ServerName::try_from("cq-bridge").expect("a valid name");
    ClientConnection::new(Arc::new(dialler(own, pins)?), name)
}

/// What both sides check after the handshake. A dialler may offer no protocol
/// name, and then the library lets it in.
pub fn agreed(tls: &CommonState) -> bool {
    tls.alpn_protocol() == Some(ALPN)
        && tls.protocol_version() == Some(ProtocolVersion::TLSv1_3)
        && tls.negotiated_key_exchange_group().map(|g| g.name()) == Some(GROUP)
}

/// For the state of the bridge.
pub fn group_name(tls: &CommonState) -> String {
    let group = tls.negotiated_key_exchange_group();
    group.map_or_else(String::new, |g| format!("{:?}", g.name()))
}

pub fn protocol_name(tls: &CommonState) -> String {
    String::from_utf8_lossy(tls.alpn_protocol().unwrap_or_default()).into_owned()
}

/// The certificate that the other side has proved to own.
pub fn proved(tls: &CommonState) -> Option<Fingerprint> {
    match tls.peer_certificates()? {
        [only] => Some(Fingerprint::of(only)),
        _ => None,
    }
}

/// Why TLS failed, in words of this program. The text of the library can have
/// something of the other side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    NotTls,
    NoCommonVersion,
    NoCommonGroup,
    /// No common protocol name.
    NoCommonProtocol,
    NoCertificate,
    /// Also when the first one is in the rules.
    MoreThanOneCertificate,
    /// Its fingerprint. The other side has not proved yet that it has the key.
    UnknownCertificate(Fingerprint),
    /// The certificate is right, but the other side does not have its key.
    BadProof,
    /// The other side does not accept our certificate.
    CertificateRefused,
    Other,
}

impl Problem {
    pub fn of(error: &Error, pins: &Pins) -> Self {
        match error {
            Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure) => {
                pins.refused().unwrap_or(Problem::Other)
            }
            Error::InvalidCertificate(CertificateError::BadSignature) => Problem::BadProof,
            Error::InvalidMessage(_) | Error::PeerSentOversizedRecord => Problem::NotTls,
            Error::NoCertificatesPresented => Problem::NoCertificate,
            Error::NoApplicationProtocol => Problem::NoCommonProtocol,
            Error::PeerIncompatible(p) => match p {
                PeerIncompatible::NoKxGroupsInCommon => Problem::NoCommonGroup,
                PeerIncompatible::SupportedVersionsExtensionRequired
                | PeerIncompatible::Tls12NotOffered
                | PeerIncompatible::Tls12NotOfferedOrEnabled
                | PeerIncompatible::ServerDoesNotSupportTls12Or13 => Problem::NoCommonVersion,
                _ => Problem::Other,
            },
            Error::AlertReceived(alert) => match alert {
                AlertDescription::AccessDenied | AlertDescription::CertificateRequired => {
                    Problem::CertificateRefused
                }
                // Both ends are our own program, with the same suites. So
                // only the group can be the reason.
                AlertDescription::HandshakeFailure => Problem::NoCommonGroup,
                AlertDescription::NoApplicationProtocol => Problem::NoCommonProtocol,
                AlertDescription::ProtocolVersion => Problem::NoCommonVersion,
                _ => Problem::Other,
            },
            _ => Problem::Other,
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Problem::NotTls => "not-tls",
            Problem::NoCommonVersion => "no-common-version",
            Problem::NoCommonGroup => "no-common-group",
            Problem::NoCommonProtocol => "no-common-protocol",
            Problem::NoCertificate => "no-certificate",
            Problem::MoreThanOneCertificate => "more-than-one-certificate",
            Problem::UnknownCertificate(fingerprint) => {
                return write!(f, "unknown-certificate fingerprint={fingerprint}");
            }
            Problem::BadProof => "bad-proof",
            Problem::CertificateRefused => "certificate-refused",
            Problem::Other => "tls",
        })
    }
}

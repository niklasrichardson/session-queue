//! One handshake with the TLS settings of `docs/BRIDGE.md`, sections 5.5 and
//! 5.6, in memory: no socket is opened. It shows that the TLS libraries
//! build and do what the bridge will need, before its network code is
//! written.
//!
//! The settings and the verifier here are of this test only, so they prove
//! nothing about the product. Slice 9 must build the configs of these tests
//! with the product's own functions, and remove the copies here.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use rcgen::{
    CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, PKCS_ED25519,
    SignatureAlgorithm,
};
use rustls::client::Resumption;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::aws_lc_rs::{default_provider, kx_group};
use rustls::crypto::{
    CryptoProvider, SupportedKxGroup, WebPkiSupportedAlgorithms, verify_tls13_signature,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::sign::{CertifiedKey, Signer, SigningKey, SingleCertAndKey};
use rustls::{
    AlertDescription, ClientConfig, ClientConnection, DigitallySignedStruct,
    DistinguishedName as RootHint, Error, HandshakeKind, NamedGroup, PeerIncompatible,
    PeerMisbehaved, ProtocolVersion, ServerConfig, ServerConnection, SignatureScheme,
};
use sha2::{Digest, Sha256};

const ALPN: &[u8] = b"cq-bridge/1";
type Groups = &'static [&'static dyn SupportedKxGroup];
static HYBRID: Groups = &[kx_group::X25519MLKEM768];
static CLASSIC: Groups = &[kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1];

/// One computer, with a key that only this test has.
struct Side {
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

impl Side {
    fn new() -> Self {
        Self::with(&PKCS_ED25519)
    }

    fn with(algorithm: &'static SignatureAlgorithm) -> Self {
        let key = KeyPair::generate_for(algorithm).unwrap();
        let mut params = CertificateParams::new(Vec::new()).unwrap();
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, "cq-bridge");
        let cert = params.self_signed(&key).unwrap();
        Self {
            cert: cert.der().clone(),
            key: PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        }
    }

    fn pin(&self) -> [u8; 32] {
        Sha256::digest(&self.cert).into()
    }

    /// Send `chain` with this key, whatever it holds: the usual functions of
    /// the library refuse a certificate and a key that do not belong
    /// together.
    fn showing(&self, chain: Vec<CertificateDer<'static>>) -> Arc<SingleCertAndKey> {
        let key = default_provider()
            .key_provider
            .load_private_key(self.key.clone_key())
            .unwrap();
        let key = Arc::new(Stubborn(key));
        Arc::new(SingleCertAndKey::from(CertifiedKey::new(chain, key)))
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

/// Connect a dialler that shows `chain` to a good listener, and give the
/// error of the listener. It pins the first certificate of the chain.
fn dial_showing(own: &Side, chain: Vec<CertificateDer<'static>>) -> (Option<Error>, usize) {
    let mac = Side::new();
    let pinned = Pinned::new(Sha256::digest(&chain[0]).into());
    let mut config = dialler(None, Pinned::new(mac.pin()), HYBRID);
    config.client_auth_cert_resolver = own.showing(chain);
    let pair = connect(config, listener(&mac, pinned.clone(), HYBRID));
    assert!(pair.server.is_handshaking());
    (pair.server_error, pinned.seen())
}

/// The same for a listener that shows `chain`, and the error of the dialler.
fn listen_showing(own: &Side, chain: Vec<CertificateDer<'static>>) -> (Option<Error>, usize) {
    let pc = Side::new();
    let pinned = Pinned::new(Sha256::digest(&chain[0]).into());
    let mut config = listener(own, Pinned::new(pc.pin()), HYBRID);
    config.cert_resolver = own.showing(chain);
    let pair = connect(dialler(Some(&pc), pinned.clone(), HYBRID), config);
    assert!(pair.client.is_handshaking() && pair.server.is_handshaking());
    (pair.client_error, pinned.seen())
}

/// Exactly one certificate, and it is the pinned one. The proof of the key
/// stays with the library.
#[derive(Debug)]
struct Pinned {
    pin: [u8; 32],
    schemes: WebPkiSupportedAlgorithms,
    /// How many certificates it was asked about.
    seen: Mutex<usize>,
}

impl Pinned {
    fn new(pin: [u8; 32]) -> Arc<Self> {
        Arc::new(Self {
            pin,
            schemes: only_ed25519(),
            seen: Mutex::new(0),
        })
    }

    fn seen(&self) -> usize {
        *self.seen.lock().unwrap()
    }

    fn check(&self, cert: &CertificateDer, others: &[CertificateDer]) -> Result<(), Error> {
        *self.seen.lock().unwrap() += 1;
        let digest: [u8; 32] = Sha256::digest(cert).into();
        if others.is_empty() && digest == self.pin {
            Ok(())
        } else {
            Err(Error::General("not the pinned certificate".to_owned()))
        }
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
fn only_ed25519() -> WebPkiSupportedAlgorithms {
    let mapping = default_provider()
        .signature_verification_algorithms
        .mapping
        .split(|(scheme, _)| *scheme != SignatureScheme::ED25519)
        .find(|found| !found.is_empty())
        .unwrap();
    WebPkiSupportedAlgorithms {
        all: mapping[0].1,
        mapping,
    }
}

/// TLS 1.2 is not compiled in, so nothing can ask for it.
fn no_tls12() -> Result<HandshakeSignatureValid, Error> {
    Err(Error::General("TLS 1.2 is off".to_owned()))
}

impl ServerCertVerifier for Pinned {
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

impl ClientCertVerifier for Pinned {
    fn root_hint_subjects(&self) -> &[RootHint] {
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

fn provider(groups: Groups) -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        kx_groups: groups.to_vec(),
        ..default_provider()
    })
}

fn listener(own: &Side, pinned: Arc<Pinned>, groups: Groups) -> ServerConfig {
    let mut config = ServerConfig::builder_with_provider(provider(groups))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_client_cert_verifier(pinned)
        .with_single_cert(vec![own.cert.clone()], own.key.clone_key())
        .unwrap();
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.max_tls13_tickets = 0;
    config
}

fn dialler(own: Option<&Side>, pinned: Arc<Pinned>, groups: Groups) -> ClientConfig {
    let builder = ClientConfig::builder_with_provider(provider(groups))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(pinned);
    let mut config = match own {
        Some(own) => builder
            .with_client_auth_cert(vec![own.cert.clone()], own.key.clone_key())
            .unwrap(),
        None => builder.with_no_client_auth(),
    };
    config.alpn_protocols = vec![ALPN.to_vec()];
    config.resumption = Resumption::disabled();
    config.enable_sni = false;
    config
}

/// The two ends of one connection, and how it ended for each.
struct Pair {
    client: ClientConnection,
    server: ServerConnection,
    client_error: Option<Error>,
    server_error: Option<Error>,
}

/// Carry everything both ways until neither has more to say.
fn connect(client: ClientConfig, server: ServerConfig) -> Pair {
    // Not sent and not checked, but the library wants one.
    let name = ServerName::try_from("cq-bridge").unwrap();
    let mut pair = Pair {
        client: ClientConnection::new(Arc::new(client), name).unwrap(),
        server: ServerConnection::new(Arc::new(server)).unwrap(),
        client_error: None,
        server_error: None,
    };
    pair.carry();
    pair
}

impl Pair {
    fn carry(&mut self) {
        loop {
            let mut to_server = Vec::new();
            while self.client.wants_write() {
                self.client.write_tls(&mut to_server).unwrap();
            }
            let mut to_client = Vec::new();
            while self.server.wants_write() {
                self.server.write_tls(&mut to_client).unwrap();
            }
            if to_server.is_empty() && to_client.is_empty() {
                return;
            }
            let mut rest = to_server.as_slice();
            while !rest.is_empty() && self.server_error.is_none() {
                self.server.read_tls(&mut rest).unwrap();
                self.server_error = self.server.process_new_packets().err();
            }
            let mut rest = to_client.as_slice();
            while !rest.is_empty() && self.client_error.is_none() {
                self.client.read_tls(&mut rest).unwrap();
                self.client_error = self.client.process_new_packets().err();
            }
        }
    }
}

#[test]
fn both_sides_prove_who_they_are_over_tls_1_3_with_the_hybrid_group_only() {
    let (pc, mac) = (Side::new(), Side::new());
    let mut pair = connect(
        dialler(Some(&pc), Pinned::new(mac.pin()), HYBRID),
        listener(&mac, Pinned::new(pc.pin()), HYBRID),
    );
    assert_eq!((&pair.client_error, &pair.server_error), (&None, &None));
    assert!(!pair.client.is_handshaking() && !pair.server.is_handshaking());

    let tls13 = Some(ProtocolVersion::TLSv1_3);
    assert_eq!(pair.client.protocol_version(), tls13);
    assert_eq!(pair.server.protocol_version(), tls13);
    let group = |g: Option<&dyn SupportedKxGroup>| g.map(|g| g.name());
    let hybrid = Some(NamedGroup::X25519MLKEM768);
    assert_eq!(group(pair.client.negotiated_key_exchange_group()), hybrid);
    assert_eq!(group(pair.server.negotiated_key_exchange_group()), hybrid);
    assert_eq!(pair.client.alpn_protocol(), Some(ALPN));
    assert_eq!(pair.server.alpn_protocol(), Some(ALPN));
    let only = |c: &Side| Some(vec![c.cert.clone()]);
    assert_eq!(
        pair.client.peer_certificates().map(<[_]>::to_vec),
        only(&mac)
    );
    assert_eq!(
        pair.server.peer_certificates().map(<[_]>::to_vec),
        only(&pc)
    );
    assert_eq!(pair.server.server_name(), None);
    // A hybrid key share in the first message: no second round.
    assert_eq!(pair.client.handshake_kind(), Some(HandshakeKind::Full));

    pair.client.writer().write_all(b"from pc").unwrap();
    pair.server.writer().write_all(b"from mac").unwrap();
    pair.carry();
    let mut got = [0; 7];
    pair.server.reader().read_exact(&mut got).unwrap();
    assert_eq!(&got, b"from pc");
    let mut got = [0; 8];
    pair.client.reader().read_exact(&mut got).unwrap();
    assert_eq!(&got, b"from mac");
    assert_eq!(pair.client.tls13_tickets_received(), 0);
}

#[test]
fn a_wrong_certificate_is_refused_on_each_side() {
    let (pc, mac, other) = (Side::new(), Side::new(), Side::new());
    let refused = Some(Error::General("not the pinned certificate".to_owned()));

    let pair = connect(
        dialler(Some(&pc), Pinned::new(other.pin()), HYBRID),
        listener(&mac, Pinned::new(pc.pin()), HYBRID),
    );
    assert_eq!(pair.client_error, refused);
    assert!(pair.server_error.is_some() && pair.server.is_handshaking());

    let pair = connect(
        dialler(Some(&other), Pinned::new(mac.pin()), HYBRID),
        listener(&mac, Pinned::new(pc.pin()), HYBRID),
    );
    assert_eq!(pair.server_error, refused);
    // The dialler is ready before it learns that it was refused, so the end
    // of its own handshake is no proof (section 5.5).
    assert!(!pair.client.is_handshaking());
    assert!(matches!(pair.client_error, Some(Error::AlertReceived(_))));
}

#[test]
fn a_dialler_without_a_certificate_is_refused() {
    let (pc, mac) = (Side::new(), Side::new());
    let pair = connect(
        dialler(None, Pinned::new(mac.pin()), HYBRID),
        listener(&mac, Pinned::new(pc.pin()), HYBRID),
    );
    assert_eq!(pair.server_error, Some(Error::NoCertificatesPresented));
}

/// The pin alone is no proof: the certificate is public.
#[test]
fn the_right_certificate_without_its_key_is_refused_on_each_side() {
    let (owner, thief) = (Side::new(), Side::new());
    let refused = Some(Error::InvalidCertificate(
        rustls::CertificateError::BadSignature,
    ));
    let stolen = || vec![owner.cert.clone()];
    assert_eq!(dial_showing(&thief, stolen()), (refused.clone(), 1));
    assert_eq!(listen_showing(&thief, stolen()), (refused, 1));
}

/// The pin is right and the key is its own, but of another kind.
#[test]
fn a_pinned_certificate_that_is_not_ed25519_is_refused_on_each_side() {
    let other = Side::with(&PKCS_ECDSA_P256_SHA256);
    let refused = Some(Error::PeerMisbehaved(
        PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme,
    ));
    let own = || vec![other.cert.clone()];
    assert_eq!(dial_showing(&other, own()), (refused.clone(), 1));
    assert_eq!(listen_showing(&other, own()), (refused, 1));
}

#[test]
fn a_certificate_after_the_pinned_one_is_refused_on_each_side() {
    let (own, extra) = (Side::new(), Side::new());
    let refused = Some(Error::General("not the pinned certificate".to_owned()));
    // Alone it is accepted, so the refusal is for the second one.
    let mac = Side::new();
    let mut config = dialler(None, Pinned::new(mac.pin()), HYBRID);
    config.client_auth_cert_resolver = own.showing(vec![own.cert.clone()]);
    let pair = connect(config, listener(&mac, Pinned::new(own.pin()), HYBRID));
    assert_eq!((pair.client_error, pair.server_error), (None, None));

    for second in [&extra, &own] {
        let chain = || vec![own.cert.clone(), second.cert.clone()];
        assert_eq!(dial_showing(&own, chain()), (refused.clone(), 1));
        assert_eq!(listen_showing(&own, chain()), (refused.clone(), 1));
    }
}

#[test]
fn a_side_with_only_classic_groups_is_refused_before_any_certificate_is_sent() {
    let (pc, mac) = (Side::new(), Side::new());
    for (dialling, listening) in [(CLASSIC, HYBRID), (HYBRID, CLASSIC)] {
        let (by_client, by_server) = (Pinned::new(mac.pin()), Pinned::new(pc.pin()));
        let pair = connect(
            dialler(Some(&pc), by_client.clone(), dialling),
            listener(&mac, by_server.clone(), listening),
        );
        assert_eq!(
            pair.server_error,
            Some(Error::PeerIncompatible(
                PeerIncompatible::NoKxGroupsInCommon
            ))
        );
        assert_eq!(
            pair.client_error,
            Some(Error::AlertReceived(AlertDescription::HandshakeFailure))
        );
        assert!(pair.client.is_handshaking() && pair.server.is_handshaking());
        assert_eq!((by_client.seen(), by_server.seen()), (0, 0));
    }
}

/// The listener must look at the name itself: the library lets a dialler
/// without one in.
#[test]
fn a_missing_protocol_name_shows_only_after_the_handshake() {
    let (pc, mac) = (Side::new(), Side::new());
    let mut client = dialler(Some(&pc), Pinned::new(mac.pin()), HYBRID);
    client.alpn_protocols.clear();
    let pair = connect(client, listener(&mac, Pinned::new(pc.pin()), HYBRID));
    assert_eq!((&pair.client_error, &pair.server_error), (&None, &None));
    assert_eq!(pair.server.alpn_protocol(), None);
}

#[test]
fn only_tls_1_3_is_compiled_in_and_no_certificate_compression() {
    assert!(
        rustls::ALL_VERSIONS
            .iter()
            .all(|v| v.version == ProtocolVersion::TLSv1_3)
    );
    let suites = default_provider().cipher_suites;
    assert!(!suites.is_empty() && suites.iter().all(|s| s.tls13().is_some()));
    assert!(rustls::compress::default_cert_compressors().is_empty());
    assert!(rustls::compress::default_cert_decompressors().is_empty());
}

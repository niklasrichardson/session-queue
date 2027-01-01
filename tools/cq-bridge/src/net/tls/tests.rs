//! One handshake with the settings of this module, in memory: no socket is
//! opened. Where one side does what `cq-bridge` never does, only that part of
//! its settings is made here.

use std::io::{Read, Write};

use rustls::pki_types::CertificateDer;
use rustls::server::ServerSessionMemoryCache;
use rustls::{HandshakeKind, PeerMisbehaved};

use super::super::fixtures::{CLASSIC, HYBRID, Side, anonymous};
use super::*;

fn dialler(own: &Side, pins: Arc<Pins>) -> ClientConfig {
    super::dialler(&own.identity(), pins).unwrap()
}

fn listener(own: &Side, pins: Arc<Pins>) -> ServerConfig {
    super::listener(&own.identity(), pins).unwrap()
}

/// Connect a dialler that shows `chain` to a good listener, and give the
/// error of the listener. It pins the first certificate of the chain.
fn dial_showing(own: &Side, chain: Vec<CertificateDer<'static>>) -> (Error, Problem) {
    let mac = Side::new();
    let pins = Pins::new(vec![Fingerprint::of(&chain[0])]);
    let mut config = dialler(own, mac.pinned());
    config.client_auth_cert_resolver = own.showing(chain);
    let pair = connect(config, listener(&mac, pins.clone()));
    assert!(pair.server.is_handshaking());
    let error = pair.server_error.unwrap();
    (error.clone(), Problem::of(&error, &pins))
}

/// The same for a listener that shows `chain`, and the error of the dialler.
fn listen_showing(own: &Side, chain: Vec<CertificateDer<'static>>) -> (Error, Problem) {
    let pc = Side::new();
    let pins = Pins::new(vec![Fingerprint::of(&chain[0])]);
    let mut config = listener(own, pc.pinned());
    config.cert_resolver = own.showing(chain);
    let pair = connect(dialler(&pc, pins.clone()), config);
    assert!(pair.client.is_handshaking() && pair.server.is_handshaking());
    let error = pair.client_error.unwrap();
    (error.clone(), Problem::of(&error, &pins))
}

fn refused() -> Error {
    CertificateError::ApplicationVerificationFailure.into()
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
    connect_shared(Arc::new(client), Arc::new(server))
}

fn connect_shared(client: Arc<ClientConfig>, server: Arc<ServerConfig>) -> Pair {
    // Not sent and not checked, but the library wants one.
    let name = ServerName::try_from("cq-bridge").unwrap();
    let mut pair = Pair {
        client: ClientConnection::new(client, name).unwrap(),
        server: ServerConnection::new(server).unwrap(),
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
    let mut pair = connect(dialler(&pc, mac.pinned()), listener(&mac, pc.pinned()));
    assert_eq!((&pair.client_error, &pair.server_error), (&None, &None));
    assert!(!pair.client.is_handshaking() && !pair.server.is_handshaking());

    assert!(agreed(&pair.client) && agreed(&pair.server));
    let tls13 = Some(ProtocolVersion::TLSv1_3);
    assert_eq!(pair.client.protocol_version(), tls13);
    assert_eq!(pair.server.protocol_version(), tls13);
    let group = |g: Option<&dyn SupportedKxGroup>| g.map(|g| g.name());
    let hybrid = Some(NamedGroup::X25519MLKEM768);
    assert_eq!(group(pair.client.negotiated_key_exchange_group()), hybrid);
    assert_eq!(group(pair.server.negotiated_key_exchange_group()), hybrid);
    assert_eq!(pair.client.alpn_protocol(), Some(ALPN));
    assert_eq!(pair.server.alpn_protocol(), Some(ALPN));
    assert_eq!(proved(&pair.client), Some(mac.pin()));
    assert_eq!(proved(&pair.server), Some(pc.pin()));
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

/// Nothing of one connection is used for the next one.
#[test]
fn a_second_connection_with_the_same_settings_is_a_full_handshake_again() {
    let (pc, mac) = (Side::new(), Side::new());
    let client = Arc::new(dialler(&pc, mac.pinned()));
    let server = Arc::new(listener(&mac, pc.pinned()));
    for _ in 0..2 {
        let pair = connect_shared(client.clone(), server.clone());
        assert_eq!((pair.client_error, pair.server_error), (None, None));
        assert_eq!(pair.client.handshake_kind(), Some(HandshakeKind::Full));
        assert_eq!(pair.server.handshake_kind(), Some(HandshakeKind::Full));
        assert!(!pair.client.is_early_data_accepted());
    }
}

/// Section 4.1: the pin decides, not the date.
#[test]
fn a_pinned_certificate_with_an_old_date_is_accepted_on_each_side() {
    let (pc, mac) = (Side::expired(), Side::expired());
    let pair = connect(dialler(&pc, mac.pinned()), listener(&mac, pc.pinned()));
    assert_eq!((pair.client_error, pair.server_error), (None, None));
}

#[test]
fn a_wrong_certificate_is_refused_on_each_side() {
    let (pc, mac, other) = (Side::new(), Side::new(), Side::new());

    let pins = other.pinned();
    let pair = connect(dialler(&pc, pins.clone()), listener(&mac, pc.pinned()));
    assert_eq!(pair.client_error, Some(refused()));
    let unknown = Problem::UnknownCertificate(mac.pin());
    assert_eq!(Problem::of(&refused(), &pins), unknown);
    let error = pair.server_error.unwrap();
    assert_eq!(Problem::of(&error, &pins), Problem::CertificateRefused);
    assert!(pair.server.is_handshaking());

    let pins = pc.pinned();
    let pair = connect(dialler(&other, mac.pinned()), listener(&mac, pins.clone()));
    assert_eq!(pair.server_error, Some(refused()));
    let unknown = Problem::UnknownCertificate(other.pin());
    assert_eq!(Problem::of(&refused(), &pins), unknown);
    // The dialler is ready before it learns that it was refused, so the end
    // of its own handshake is no proof (section 5.5).
    assert!(!pair.client.is_handshaking());
    let error = pair.client_error.unwrap();
    assert_eq!(Problem::of(&error, &pins), Problem::CertificateRefused);
}

#[test]
fn a_dialler_without_a_certificate_is_refused() {
    let (pc, mac) = (Side::new(), Side::new());
    let pins = pc.pinned();
    let pair = connect(anonymous(&mac), listener(&mac, pins.clone()));
    let error = pair.server_error.unwrap();
    assert_eq!(error, Error::NoCertificatesPresented);
    assert_eq!(Problem::of(&error, &pins), Problem::NoCertificate);
}

/// The pin alone is no proof: the certificate is public.
#[test]
fn the_right_certificate_without_its_key_is_refused_on_each_side() {
    let (owner, thief) = (Side::new(), Side::new());
    let refused = Error::InvalidCertificate(CertificateError::BadSignature);
    let refused = (refused, Problem::BadProof);
    let stolen = || vec![owner.cert.clone()];
    assert_eq!(dial_showing(&thief, stolen()), refused);
    assert_eq!(listen_showing(&thief, stolen()), refused);
}

/// The pin is right and the key is its own, but of another kind.
#[test]
fn a_pinned_certificate_that_is_not_ed25519_is_refused_on_each_side() {
    let other = Side::ecdsa();
    let refused = PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme;
    let refused = (Error::PeerMisbehaved(refused), Problem::Other);
    let own = || vec![other.cert.clone()];
    assert_eq!(dial_showing(&other, own()), refused);
    assert_eq!(listen_showing(&other, own()), refused);
}

#[test]
fn a_certificate_after_the_pinned_one_is_refused_on_each_side() {
    let (own, extra) = (Side::new(), Side::new());
    // Alone it is accepted, so the refusal is for the second one.
    let mac = Side::new();
    let mut config = dialler(&own, mac.pinned());
    config.client_auth_cert_resolver = own.showing(vec![own.cert.clone()]);
    let pair = connect(config, listener(&mac, own.pinned()));
    assert_eq!((pair.client_error, pair.server_error), (None, None));

    let refused = (refused(), Problem::MoreThanOneCertificate);
    for second in [&extra, &own] {
        let chain = || vec![own.cert.clone(), second.cert.clone()];
        assert_eq!(dial_showing(&own, chain()), refused);
        assert_eq!(listen_showing(&own, chain()), refused);
    }
}

#[test]
fn a_side_with_only_classic_groups_is_refused_before_any_certificate_is_sent() {
    let (pc, mac) = (Side::new(), Side::new());
    for (dialling, listening) in [(CLASSIC, HYBRID), (HYBRID, CLASSIC)] {
        // They accept nothing, so they would note a certificate.
        let (by_client, by_server) = (Pins::new(Vec::new()), Pins::new(Vec::new()));
        let pair = connect(
            super::dialler(&pc.offering(dialling), by_client.clone()).unwrap(),
            super::listener(&mac.offering(listening), by_server.clone()).unwrap(),
        );
        let error = pair.server_error.unwrap();
        let no_group = PeerIncompatible::NoKxGroupsInCommon;
        assert_eq!(error, Error::PeerIncompatible(no_group));
        assert_eq!(Problem::of(&error, &by_server), Problem::NoCommonGroup);
        let error = pair.client_error.unwrap();
        assert_eq!(
            error,
            Error::AlertReceived(AlertDescription::HandshakeFailure)
        );
        assert_eq!(Problem::of(&error, &by_client), Problem::NoCommonGroup);
        assert!(pair.client.is_handshaking() && pair.server.is_handshaking());
        assert_eq!((by_client.refused(), by_server.refused()), (None, None));
    }
}

/// The listener must look at the name itself: the library lets a dialler
/// without one in.
#[test]
fn a_missing_protocol_name_shows_only_after_the_handshake() {
    let (pc, mac) = (Side::new(), Side::new());
    let mut client = dialler(&pc, mac.pinned());
    client.alpn_protocols.clear();
    let pair = connect(client, listener(&mac, pc.pinned()));
    assert_eq!((&pair.client_error, &pair.server_error), (&None, &None));
    assert_eq!(pair.server.alpn_protocol(), None);
    assert!(!agreed(&pair.server) && !agreed(&pair.client));
}

/// Each side must look at the group itself too. Here both have the same
/// wrong setting, so the handshake works.
#[test]
fn another_group_shows_only_after_the_handshake() {
    let (pc, mac) = (Side::new(), Side::new());
    let pair = connect(
        super::dialler(&pc.offering(CLASSIC), mac.pinned()).unwrap(),
        super::listener(&mac.offering(CLASSIC), pc.pinned()).unwrap(),
    );
    assert_eq!((&pair.client_error, &pair.server_error), (&None, &None));
    assert_eq!(pair.server.alpn_protocol(), Some(ALPN));
    assert!(!agreed(&pair.server) && !agreed(&pair.client));
}

/// A dialler that keeps tickets and offers one. Another listener, which gives
/// and takes them, shows that it does.
#[test]
fn a_dialler_that_offers_resumption_gets_a_full_handshake() {
    let (pc, mac) = (Side::new(), Side::new());
    let mut client = dialler(&pc, mac.pinned());
    client.resumption = Resumption::in_memory_sessions(8);
    client.enable_early_data = true;
    let client = Arc::new(client);
    let mut giving = listener(&mac, pc.pinned());
    giving.session_storage = ServerSessionMemoryCache::new(8);
    giving.send_tls13_tickets = 4;
    giving.max_tls13_tickets = 4;
    let giving = Arc::new(giving);
    let kind = |server: &Arc<ServerConfig>| {
        let pair = connect_shared(client.clone(), server.clone());
        assert_eq!((pair.client_error, pair.server_error), (None, None));
        assert!(!pair.client.is_early_data_accepted());
        assert_eq!(pair.client.handshake_kind(), pair.server.handshake_kind());
        pair.client.handshake_kind().unwrap()
    };
    assert_eq!(kind(&giving), HandshakeKind::Full);
    // So it has a ticket, and offers it.
    assert_eq!(kind(&giving), HandshakeKind::Resumed);
    let ours = Arc::new(listener(&mac, pc.pinned()));
    assert_eq!(kind(&ours), HandshakeKind::Full);
    // It has not given one either.
    assert_eq!(kind(&ours), HandshakeKind::Full);
}

#[test]
fn another_protocol_name_is_refused() {
    let (pc, mac) = (Side::new(), Side::new());
    let (pins, mut client) = (pc.pinned(), dialler(&pc, mac.pinned()));
    client.alpn_protocols = vec![b"cq-bridge/2".to_vec()];
    let pair = connect(client, listener(&mac, pins.clone()));
    let ends = [pair.server_error, pair.client_error].map(Option::unwrap);
    for error in ends {
        assert_eq!(Problem::of(&error, &pins), Problem::NoCommonProtocol);
    }
}

#[test]
fn the_private_key_is_in_no_debug_output() {
    let file = KeyFile::make().unwrap();
    let text = String::from_utf8(file.bytes.clone()).unwrap();
    let own = Identity::new(file).unwrap();
    let shown = format!("{own:?}");
    assert_eq!(
        shown,
        format!("Identity {{ fingerprint: {:?}, .. }}", own.fingerprint)
    );
    // The settings have the key too.
    let pins = Pins::new(Vec::new());
    let shown = format!("{:?}", super::listener(&own, pins.clone()).unwrap())
        + &format!("{:?}", super::dialler(&own, pins).unwrap());
    let (key, _) = pem::read(&text).unwrap();
    // The key itself, after the 16 bytes that say what it is.
    let seed = &key[16..48];
    let list = format!("{seed:?}");
    assert!(!shown.contains(list.trim_matches(['[', ']'])));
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

//! The dialling side of a connection (`docs/BRIDGE.md`, sections 5 and 6),
//! written from the spec and without the code of `cq-bridge`. It does not
//! check whom it has reached, because the test started that program.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

use cq::timefmt;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{
    CryptoProvider, WebPkiSupportedAlgorithms, aws_lc_rs, verify_tls13_signature,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, Error, SignatureScheme, StreamOwned,
};
use serde_json::{Value, json};

use super::{LONG, Side, until};

/// The type of a frame, as its fifth byte.
pub const HELLO: u8 = 1;
pub const MESSAGE: u8 = 2;
pub const RECEIPT: u8 = 3;
pub const QUERY: u8 = 4;

pub struct Dialler(StreamOwned<ClientConnection, TcpStream>);

impl Dialler {
    /// Log in at `to` with the key of `from`.
    pub fn connect(from: &Side, to: &Side) -> Self {
        let pem = fs::read(from.path("settings/keys/bridge.pem")).unwrap();
        let key = PrivateKeyDer::from_pem_slice(&pem).unwrap();
        let certificate = CertificateDer::from_pem_slice(&pem).unwrap();
        let provider = Arc::new(CryptoProvider {
            kx_groups: vec![aws_lc_rs::kx_group::X25519MLKEM768],
            ..aws_lc_rs::default_provider()
        });
        let anyone = Anyone(provider.signature_verification_algorithms);
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(anyone))
            .with_client_auth_cert(vec![certificate], key)
            .unwrap();
        config.alpn_protocols = vec![b"cq-bridge/1".to_vec()];

        let mut tcp = None;
        until("a connection", || {
            tcp = TcpStream::connect(("127.0.0.1", to.port)).ok();
            tcp.is_some()
        });
        let tcp = tcp.unwrap();
        tcp.set_read_timeout(Some(LONG)).unwrap();
        let name = ServerName::try_from("cq-bridge").unwrap();
        let tls = ClientConnection::new(Arc::new(config), name).unwrap();
        let mut new = Self(StreamOwned::new(tls, tcp));
        let hello = json!({
            "protocol": 1,
            "program": "0.1.0",
            "purpose": "queue",
            "time": timefmt::rfc3339(timefmt::now()),
        });
        let (kind, _) = new.ask(HELLO, &hello).expect("a hello");
        assert_eq!(kind, HELLO);
        new
    }

    /// Send a frame, and read the next one. `None` when the connection ends.
    pub fn ask(&mut self, kind: u8, payload: &Value) -> Option<(u8, Value)> {
        let payload = payload.to_string();
        let length = u32::try_from(payload.len()).unwrap();
        let mut bytes = length.to_be_bytes().to_vec();
        bytes.push(kind);
        bytes.extend(payload.as_bytes());
        self.0.write_all(&bytes).ok()?;
        self.0.flush().ok()?;

        let mut header = [0; 5];
        self.0.read_exact(&mut header).ok()?;
        let length = u32::from_be_bytes(header[..4].try_into().unwrap());
        let mut payload = vec![0; length as usize];
        self.0.read_exact(&mut payload).ok()?;
        Some((header[4], serde_json::from_slice(&payload).unwrap()))
    }
}

#[derive(Debug)]
struct Anyone(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for Anyone {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        unreachable!("only TLS 1.3 is offered")
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, certificate, signature, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

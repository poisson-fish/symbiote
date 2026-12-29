//! TLS runs inside the browser. The outer WebSocket only carries TLS records.
//! The caller checks the locally paired SHA-256 pin before constructing Tunnel.
use rustls::{ClientConfig, ClientConnection, RootCertStore, pki_types::CertificateDer};
use std::{
    io::{Read, Write},
    sync::Arc,
};
use wasm_bindgen::prelude::*;

const PROTOCOL: &[u8] = b"symbiote-browser/1";
const INVALID: &str = "Invalid gateway stream";

#[wasm_bindgen]
pub struct Tunnel {
    tls: ClientConnection,
    peer: CertificateDer<'static>,
}

#[wasm_bindgen]
impl Tunnel {
    #[wasm_bindgen(constructor)]
    #[allow(deprecated)] // Use the same TLS provider as the gateway.
    pub fn new(der: Vec<u8>) -> Result<Tunnel, String> {
        let peer = CertificateDer::from(der);
        let mut roots = RootCertStore::empty();
        roots.add(peer.clone()).map_err(|_| INVALID)?;
        let mut cfg =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .map_err(|_| INVALID)?
                .with_root_certificates(roots)
                .with_no_client_auth();
        cfg.resumption = rustls::client::Resumption::disabled();
        cfg.alpn_protocols = vec![PROTOCOL.to_vec()];
        let tls =
            ClientConnection::new(Arc::new(cfg), "device.symbiote.invalid".try_into().unwrap())
                .map_err(|_| INVALID)?;
        Ok(Self { tls, peer })
    }

    pub fn ready(&self) -> bool {
        !self.tls.is_handshaking()
            && self.tls.alpn_protocol() == Some(PROTOCOL)
            && self.tls.peer_certificates().and_then(|v| v.first()) == Some(&self.peer)
    }

    pub fn challenge(&self) -> Result<Vec<u8>, String> {
        if !self.ready() {
            return Err(INVALID.into());
        }
        self.tls
            .export_keying_material(vec![0; 32], b"EXPORTER-Symbiote-Browser-v1", None)
            .map_err(|_| INVALID.into())
    }

    pub fn receive(&mut self, mut input: &[u8]) -> Result<Vec<u8>, String> {
        let mut output = vec![];
        while !input.is_empty() {
            if self.tls.read_tls(&mut input).map_err(|_| INVALID)? == 0 {
                return Err(INVALID.into());
            }
            let state = self.tls.process_new_packets().map_err(|_| INVALID)?;
            if !self.tls.is_handshaking() && !self.ready() {
                return Err(INVALID.into());
            }
            let len = state.plaintext_bytes_to_read();
            let pos = output.len();
            output.resize(pos + len, 0);
            self.tls
                .reader()
                .read_exact(&mut output[pos..])
                .map_err(|_| INVALID)?;
        }
        Ok(output)
    }

    pub fn send(&mut self, input: &[u8]) -> Result<Vec<u8>, String> {
        let mut output = vec![];
        if !input.is_empty() {
            if !self.ready() || input.len() > 16384 {
                return Err(INVALID.into());
            }
            self.tls.writer().write_all(input).map_err(|_| INVALID)?;
        }
        while self.tls.wants_write() {
            self.tls.write_tls(&mut output).map_err(|_| INVALID)?;
        }
        Ok(output)
    }
}

#[wasm_bindgen]
#[derive(Default)]
pub struct Parser(super::Session);

#[wasm_bindgen]
impl Parser {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Parser {
        Self::default()
    }

    pub fn process(&mut self, input: &str) -> Result<String, String> {
        if input.len() > symbioted::protocol::MAX_FRAME * 3 {
            return Err(INVALID.into());
        }
        let value = serde_json::from_str(input).map_err(|_| INVALID)?;
        Ok(self.0.handle(value).map_err(|_| INVALID)?.to_string())
    }
}

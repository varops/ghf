//! HTTPS for the server.
//!
//! rustls with the aws-lc-rs provider, TLS 1.3 only. Key exchange prefers
//! the post-quantum hybrid X25519MLKEM768; with `--tls-require-pq` it is the
//! only group offered, so clients that cannot do it are refused instead of
//! falling back to a classical exchange. Certificates may use ML-DSA, as well
//! as RSA or ECDSA keys.

use std::path::Path;
use std::sync::Arc;

use rustls::ServerConfig;
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

/// The crypto provider. With `require_pq`, X25519MLKEM768 is the only key
/// exchange group.
pub fn provider(require_pq: bool) -> CryptoProvider {
    let mut p = aws_lc_rs::default_provider();
    if require_pq {
        p.kx_groups = vec![aws_lc_rs::kx_group::X25519MLKEM768];
    }
    p
}

pub fn server_config(
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    require_pq: bool,
) -> Result<ServerConfig, String> {
    let mut c = ServerConfig::builder_with_provider(Arc::new(provider(require_pq)))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("certificate or key: {e}"))?;
    c.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(c)
}

/// Load a PEM certificate chain and private key.
pub fn load(cert: &Path, key: &Path, require_pq: bool) -> Result<ServerConfig, String> {
    let certs = CertificateDer::pem_file_iter(cert)
        .and_then(|i| i.collect::<Result<Vec<_>, _>>())
        .map_err(|e| format!("{}: {e}", cert.display()))?;
    if certs.is_empty() {
        return Err(format!("{}: no certificate found", cert.display()));
    }
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| format!("{}: {e}", key.display()))?;
    server_config(certs, key, require_pq)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::ServerName;
    use rustls::{ClientConfig, ClientConnection, NamedGroup, RootCertStore, ServerConnection};

    /// A CA and a `localhost` certificate it signed, both with `alg`.
    fn pki(
        alg: &'static rcgen::SignatureAlgorithm,
    ) -> (
        CertificateDer<'static>,
        CertificateDer<'static>,
        PrivateKeyDer<'static>,
    ) {
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca = rcgen::CertifiedIssuer::self_signed(
            ca_params,
            rcgen::KeyPair::generate_for(alg).unwrap(),
        )
        .unwrap();
        let key = rcgen::KeyPair::generate_for(alg).unwrap();
        let leaf = rcgen::CertificateParams::new(vec!["localhost".to_string()])
            .unwrap()
            .signed_by(&key, &ca)
            .unwrap();
        (
            ca.der().clone(),
            leaf.der().clone(),
            PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
        )
    }

    fn client(ca: &CertificateDer<'static>, provider: CryptoProvider, tls12: bool) -> ClientConfig {
        let mut roots = RootCertStore::empty();
        roots.add(ca.clone()).unwrap();
        let versions: &[&rustls::SupportedProtocolVersion] = if tls12 {
            &[&rustls::version::TLS12]
        } else {
            &[&rustls::version::TLS13]
        };
        ClientConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(versions)
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth()
    }

    /// Move everything `from` has to send into `to`.
    fn transfer(
        from: &mut impl std::ops::DerefMut<Target = rustls::ConnectionCommon<impl Sized>>,
        to: &mut impl std::ops::DerefMut<Target = rustls::ConnectionCommon<impl Sized>>,
    ) -> Result<(), rustls::Error> {
        while from.wants_write() {
            let mut buf = Vec::new();
            from.write_tls(&mut buf).unwrap();
            let mut rd = buf.as_slice();
            while !rd.is_empty() {
                to.read_tls(&mut rd).unwrap();
                to.process_new_packets()?;
            }
        }
        Ok(())
    }

    /// Run a full handshake in memory; return the negotiated group.
    fn handshake(c: ClientConfig, s: ServerConfig) -> Result<NamedGroup, rustls::Error> {
        let mut cl =
            ClientConnection::new(Arc::new(c), ServerName::try_from("localhost").unwrap())?;
        let mut sv = ServerConnection::new(Arc::new(s))?;
        for _ in 0..10 {
            transfer(&mut cl, &mut sv)?;
            transfer(&mut sv, &mut cl)?;
            if !cl.is_handshaking() && !sv.is_handshaking() {
                return Ok(cl.negotiated_key_exchange_group().unwrap().name());
            }
        }
        panic!("handshake did not finish");
    }

    fn classical_only() -> CryptoProvider {
        let mut p = aws_lc_rs::default_provider();
        p.kx_groups = vec![aws_lc_rs::kx_group::X25519];
        p
    }

    #[test]
    fn post_quantum_hybrid_is_negotiated() {
        let (ca, leaf, key) = pki(&rcgen::PKCS_ECDSA_P384_SHA384);
        let s = server_config(vec![leaf], key, false).unwrap();
        let g = handshake(client(&ca, aws_lc_rs::default_provider(), false), s).unwrap();
        assert_eq!(g, NamedGroup::X25519MLKEM768);
    }

    #[test]
    fn classical_clients_still_connect_by_default() {
        let (ca, leaf, key) = pki(&rcgen::PKCS_ECDSA_P384_SHA384);
        let s = server_config(vec![leaf], key, false).unwrap();
        let g = handshake(client(&ca, classical_only(), false), s).unwrap();
        assert_eq!(g, NamedGroup::X25519);
    }

    #[test]
    fn require_pq_refuses_classical_clients() {
        let (ca, leaf, key) = pki(&rcgen::PKCS_ECDSA_P384_SHA384);
        let s = server_config(vec![leaf.clone()], key.clone_key(), true).unwrap();
        assert!(handshake(client(&ca, classical_only(), false), s).is_err());
        let s = server_config(vec![leaf], key, true).unwrap();
        let g = handshake(client(&ca, aws_lc_rs::default_provider(), false), s).unwrap();
        assert_eq!(g, NamedGroup::X25519MLKEM768);
    }

    #[test]
    fn ml_dsa_certificates_authenticate() {
        let (ca, leaf, key) = pki(&rcgen::PKCS_ML_DSA_65);
        let s = server_config(vec![leaf], key, true).unwrap();
        let g = handshake(client(&ca, aws_lc_rs::default_provider(), false), s).unwrap();
        assert_eq!(g, NamedGroup::X25519MLKEM768);
    }

    #[test]
    fn tls12_is_refused() {
        let (ca, leaf, key) = pki(&rcgen::PKCS_ECDSA_P384_SHA384);
        let s = server_config(vec![leaf], key, false).unwrap();
        assert!(handshake(client(&ca, aws_lc_rs::default_provider(), true), s).is_err());
    }
}

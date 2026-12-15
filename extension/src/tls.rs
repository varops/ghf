//! TLS for every connection the client makes.
//!
//! rustls with the aws-lc-rs provider. Key exchange is the post-quantum
//! hybrid X25519MLKEM768 (ML-KEM-768 combined with X25519) only, so a
//! recorded session cannot be decrypted later by a quantum computer.
//! `GHF_TLS_ALLOW_CLASSICAL=1` adds the classical groups back for a server or
//! proxy that cannot do the hybrid yet. `ring` has no ML-KEM, so it is not
//! compiled in, and the provider is set explicitly rather than picked up from
//! crate features.
//!
//! Server certificates are checked against the public WebPKI roots, or
//! against a private CA: the one saved for that server by
//! `ghf trust --ca-cert`, else the one in `GHF_CA_CERT`. A private CA is how
//! a server gets an ML-DSA certificate today.

use std::path::Path;
use std::sync::Arc;

use rustls::crypto::{CryptoProvider, aws_lc_rs};
use ureq::tls::{Certificate, PemItem, RootCerts, TlsConfig, TlsProvider};

use crate::err;
use crate::error::Result;

/// Whether `GHF_TLS_ALLOW_CLASSICAL=1` permits classical key exchange.
pub fn allow_classical() -> bool {
    std::env::var("GHF_TLS_ALLOW_CLASSICAL").as_deref() == Ok("1")
}

pub fn provider(allow_classical: bool) -> CryptoProvider {
    let mut p = aws_lc_rs::default_provider();
    if !allow_classical {
        p.kx_groups = vec![aws_lc_rs::kx_group::X25519MLKEM768];
    }
    p
}

/// The CA certificates (PEM) to trust for `url` instead of the public roots:
/// the CA saved with `ghf trust --ca-cert`, else `GHF_CA_CERT`, else none.
pub fn ca_for(url: &str) -> Result<Option<String>> {
    if let Some(pem) = crate::config::trusted(url)?.and_then(|t| t.ca_cert) {
        return Ok(Some(pem));
    }
    match std::env::var_os("GHF_CA_CERT").filter(|p| !p.is_empty()) {
        Some(path) => read_ca(Path::new(&path), "GHF_CA_CERT ").map(Some),
        None => Ok(None),
    }
}

/// Read a PEM file of CA certificates, checking that it holds at least one.
/// `label` prefixes error messages.
pub fn read_ca(path: &Path, label: &str) -> Result<String> {
    let pem = std::fs::read_to_string(path)
        .map_err(|e| err!(Config, "{label}{}: {e}", path.display()))?;
    ca_certs(pem.as_bytes()).map_err(|e| err!(Config, "{label}{}: {e}", path.display()))?;
    Ok(pem)
}

/// TLS settings that trust `ca` (PEM) if given, else the public roots.
pub fn config(ca: Option<&str>) -> Result<TlsConfig> {
    let mut b = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(Arc::new(provider(allow_classical())));
    if let Some(pem) = ca {
        let certs = ca_certs(pem.as_bytes()).map_err(|e| err!(Config, "CA certificates: {e}"))?;
        b = b.root_certs(RootCerts::new_with_certs(&certs));
    }
    Ok(b.build())
}

/// The certificates in a PEM bundle.
fn ca_certs(pem: &[u8]) -> std::result::Result<Vec<Certificate<'static>>, String> {
    let mut certs = Vec::new();
    for item in ureq::tls::parse_pem(pem) {
        if let PemItem::Certificate(c) = item.map_err(|e| e.to_string())? {
            certs.push(c);
        }
    }
    if certs.is_empty() {
        return Err("no certificate found".into());
    }
    Ok(certs)
}

/// A hint to add to a connection error that looks like a failed TLS
/// handshake, which is what a server without X25519MLKEM768 produces.
pub fn hint(e: &ureq::Error) -> &'static str {
    let s = e.to_string();
    let handshake = s.contains("HandshakeFailure")
        || s.contains("PeerIncompatible")
        || s.contains("peer is incompatible");
    if handshake && !allow_classical() {
        " (the server may not support post-quantum key exchange X25519MLKEM768; \
         upgrade it, or set GHF_TLS_ALLOW_CLASSICAL=1)"
    } else if s.contains("UnknownIssuer") {
        " (if the server uses a private CA, run `ghf trust --ca-cert FILE` or set GHF_CA_CERT)"
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::NamedGroup;

    #[test]
    fn only_the_post_quantum_hybrid_is_offered_by_default() {
        let p = provider(false);
        let groups: Vec<_> = p.kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(groups, [NamedGroup::X25519MLKEM768]);
    }

    #[test]
    fn classical_groups_are_a_fallback_when_allowed() {
        let p = provider(true);
        assert_eq!(p.kx_groups[0].name(), NamedGroup::X25519MLKEM768);
        assert!(p.kx_groups.iter().any(|g| g.name() == NamedGroup::X25519));
    }

    #[test]
    fn a_ca_file_without_certificates_is_refused() {
        assert!(ca_certs(b"not a certificate").is_err());
    }
}

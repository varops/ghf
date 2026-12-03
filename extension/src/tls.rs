//! TLS for every connection the client makes.
//!
//! rustls with the aws-lc-rs provider. Its key exchange prefers the
//! post-quantum hybrid X25519MLKEM768 (ML-KEM-768 combined with X25519) and
//! falls back to classical groups only for servers that do not offer it.
//! `ring` has no ML-KEM, so it is not compiled in, and the provider is set
//! explicitly rather than picked up from crate features.

use std::sync::Arc;

use rustls::crypto::CryptoProvider;

pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

pub fn config() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(provider())
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::NamedGroup;

    #[test]
    fn post_quantum_hybrid_is_offered_first() {
        let p = provider();
        assert_eq!(p.kx_groups[0].name(), NamedGroup::X25519MLKEM768);
    }
}

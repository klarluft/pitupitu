//! The pitupitu box agent as a library: what `main.rs` wires into commands,
//! and what the tests under `tests/` drive.

pub mod calls;
pub mod config;
pub mod device;
pub mod harness;
pub mod herdr_box;
pub mod history;
pub mod home;
pub mod inventory;
pub mod jobs;
pub mod link;
pub mod list;
pub(crate) mod logs;
pub mod mac_folders;
pub mod service;
pub mod sessions;
pub mod settings;
pub mod skill;
#[cfg(test)]
pub mod testhost;
pub mod update;

/// Install rustls's `aws-lc-rs` crypto provider (with hybrid post-quantum
/// key exchange preferred) as the process default. Idempotent so both
/// `main` and tests can call it safely.
pub fn install_tls_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

pub(crate) fn http_client() -> reqwest::Client {
    install_tls_provider();
    reqwest::Client::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_provider_prefers_post_quantum_key_exchange() {
        install_tls_provider();
        let provider = rustls::crypto::CryptoProvider::get_default()
            .expect("default rustls crypto provider installed");
        assert_eq!(
            provider.kx_groups.first().map(|g| g.name()),
            Some(rustls::NamedGroup::X25519MLKEM768)
        );
        let _ = http_client();
    }
}

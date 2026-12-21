//! The HTTP client for Jira, Xray and the AI server. It trusts the certificates this computer
//! trusts, so a server with a certificate of the company's own authority works.
use std::sync::Once;

/// A client to set up further (time limits).
pub fn builder() -> reqwest::ClientBuilder {
    static TLS: Once = Once::new();
    // ring, as the desktop app's updater uses, builds without extra tools on every system; an
    // error here: the updater chose it already
    #[allow(deprecated)]
    TLS.call_once(|| drop(rustls::crypto::ring::default_provider().install_default()));
    reqwest::Client::builder()
}

/// A client without a time limit.
pub fn client() -> reqwest::Client {
    builder().build().expect("the HTTP client starts")
}

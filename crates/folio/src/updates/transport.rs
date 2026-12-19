//! Network access for the updater. HTTPS only, every request has a timeout and
//! every size is bounded.

use std::{io::Read, sync::Arc, time::Duration};

use url::Url;

use super::UpdateError;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(30);
const ARTIFACT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// A manifest is a few hundred bytes; anything this large is not one.
pub(super) const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_SIGNATURE_BYTES: u64 = 1024;

/// Where manifests and artifacts come from. A trait so that the update flow
/// can be tested without a network.
pub(super) trait UpdateSource {
    /// Fetches a small text file (the manifest or its signature), at most
    /// `limit` bytes.
    fn fetch_small(&self, url: &Url, limit: u64) -> Result<Vec<u8>, UpdateError>;

    /// Starts downloading an artifact. The caller enforces the signed size.
    fn open_artifact(&self, url: &Url) -> Result<Box<dyn Read>, UpdateError>;
}

pub(super) struct HttpsSource {
    agent: ureq::Agent,
}

impl HttpsSource {
    pub(super) fn new() -> Self {
        // ureq's own `rustls` feature would add a second crypto library
        // (aws-lc); the workspace already builds `ring`. The deprecation only
        // concerns post-quantum key exchange, which does not matter here
        // because trust comes from the manifest signature, not from TLS.
        #[allow(deprecated, reason = "see above")]
        let provider = rustls::crypto::ring::default_provider();
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(Arc::new(provider))
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            // Checked again for every redirect, so an HTTPS URL cannot bounce
            // the client to plain HTTP.
            .https_only(true)
            .max_redirects(3)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            // The request carries only the version, platform and channel,
            // in its path.
            .user_agent("Folio-updater")
            .build()
            .new_agent();
        Self { agent }
    }

    fn get(
        &self,
        url: &Url,
        timeout: Duration,
    ) -> Result<ureq::http::Response<ureq::Body>, UpdateError> {
        self.agent
            .get(url.as_str())
            .config()
            .timeout_global(Some(timeout))
            .build()
            .call()
            .map_err(|error| UpdateError::Network(format!("{url}: {error}")))
    }
}

impl UpdateSource for HttpsSource {
    fn fetch_small(&self, url: &Url, limit: u64) -> Result<Vec<u8>, UpdateError> {
        let mut response = self.get(url, MANIFEST_TIMEOUT)?;
        response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|error| UpdateError::Network(format!("{url}: {error}")))
    }

    fn open_artifact(&self, url: &Url) -> Result<Box<dyn Read>, UpdateError> {
        let response = self.get(url, ARTIFACT_TIMEOUT)?;
        Ok(Box::new(response.into_body().into_reader()))
    }
}

pub(super) fn fetch_manifest(
    source: &dyn UpdateSource,
    manifest_url: &Url,
    signature_url: &Url,
) -> Result<(Vec<u8>, String), UpdateError> {
    let manifest = source.fetch_small(manifest_url, MAX_MANIFEST_BYTES)?;
    let signature = source.fetch_small(signature_url, MAX_SIGNATURE_BYTES)?;
    let signature = String::from_utf8(signature)
        .map_err(|_| UpdateError::Untrusted("the signature is not text".to_owned()))?;
    Ok((manifest, signature))
}

#[cfg(test)]
mod tests;

//! Outbound HTTP for plugins.
//!
//! The shared async client honors proxy environment variables and follows at
//! most five redirects. A per-request deadline covers redirects and the body;
//! the body is streamed into a size-capped buffer. HTTP error statuses are
//! returned unchanged. Logs omit URL credentials, query strings and fragments.

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method, Url};
use tracing::{info, warn};

/// Maximum number of redirect hops per `fetch` call.
pub const MAX_REDIRECTS: u32 = 5;

/// Operational caps for plugin `fetch` calls (timeout/size only).
#[derive(Debug, Clone, Copy)]
pub struct FetchPolicy {
    /// Hard overall timeout per `fetch` call (ms). The plugin's requested
    /// timeout is clamped to this.
    pub timeout_ms: u64,
    /// Response body size cap (bytes). Oversized responses are aborted
    /// with `FetchError::SizeLimit` — no partial data is returned.
    pub max_bytes: u64,
}

impl Default for FetchPolicy {
    fn default() -> Self {
        FetchPolicy {
            timeout_ms: 30_000,
            max_bytes: 64 * 1024 * 1024,
        }
    }
}

impl FetchPolicy {
    /// Read the caps from the standard environment variables:
    ///
    /// - `MANDARA_PLUGIN_FETCH_TIMEOUT_MS` — hard timeout cap
    ///   (default 30 000).
    /// - `MANDARA_PLUGIN_FETCH_MAX_BYTES` — response size cap
    ///   (default 64 MiB, aligned with `MANDARA_MAX_UPLOAD_MB`).
    pub fn from_env() -> Self {
        let parse = |name: &str, default: u64| -> u64 {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(default)
        };
        FetchPolicy {
            timeout_ms: parse("MANDARA_PLUGIN_FETCH_TIMEOUT_MS", 30_000),
            max_bytes: parse("MANDARA_PLUGIN_FETCH_MAX_BYTES", 64 * 1024 * 1024),
        }
    }
}

/// A request as the plugin described it (decoded from the WIT `request`).
#[derive(Debug, Clone)]
pub struct FetchRequest {
    pub method: String,
    pub url: String,
    /// (name, value) pairs, exactly what the plugin sent.
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// The plugin's desired timeout; clamped to the policy cap.
    pub timeout_ms: Option<u64>,
}

/// The response as received. `status` is the raw HTTP status — 4xx/5xx
/// are responses, not errors (the plugin decides what they mean).
#[derive(Debug, Clone)]
pub struct FetchResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// URL after all redirect hops.
    pub final_url: String,
}

/// Transport-level outcome (the WIT `fetch-error` variant).
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// Permanent: URL parse/protocol problem.
    #[error("invalid URL or request: {0}")]
    InvalidUrl(#[source] anyhow::Error),
    /// Permanent: host policy rejected the URL. Never produced today —
    /// kept for WIT compat.
    #[error("request denied: {0}")]
    Denied(String),
    /// Permanent: too many redirect hops.
    #[error("redirect limit exceeded: {0}")]
    RedirectLimit(u32),
    /// Transient: the call exceeded its (capped) timeout.
    #[error("request timed out after {0} ms")]
    Timeout(u64),
    /// Permanent: response exceeded the size cap.
    #[error("response exceeds the {0} byte size cap")]
    SizeLimit(u64),
    /// Transient-if-connect: DNS/TLS/connection problem.
    #[error("transport error: {0}")]
    Transport(#[source] anyhow::Error),
}

/// Headers the host manages itself; forwarding the plugin's own copies
/// would be ignored at best and conflict at worst.
fn is_host_managed_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host" | "content-length" | "transfer-encoding" | "connection"
    )
}

/// Shared async client and operational limits for the `http.fetch` import.
#[derive(Clone)]
pub struct HttpFetcher {
    client: Client,
    policy: FetchPolicy,
}

impl HttpFetcher {
    pub fn new(policy: FetchPolicy) -> Result<Self, reqwest::Error> {
        // Keep the ring provider and bundled roots used by the old client.
        let roots =
            rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls = rustls::ClientConfig::builder_with_provider(
            rustls::crypto::ring::default_provider().into(),
        )
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        let client = Client::builder()
            .tls_backend_preconfigured(tls)
            .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS as usize))
            .referer(false)
            .build()?;
        Ok(Self { client, policy })
    }

    pub async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
        let timeout_ms = request
            .timeout_ms
            .unwrap_or(self.policy.timeout_ms)
            .min(self.policy.timeout_ms);
        let method = match request.method.trim() {
            "" => Method::GET,
            method => method
                .to_ascii_uppercase()
                .parse::<Method>()
                .map_err(|e| FetchError::InvalidUrl(e.into()))?,
        };
        let url = Url::parse(&request.url).map_err(|e| FetchError::InvalidUrl(e.into()))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(FetchError::InvalidUrl(anyhow::anyhow!(
                "expected an HTTP(S) URL"
            )));
        }
        let log_url = format!("{}{}", url.origin().ascii_serialization(), url.path());
        let mut headers = HeaderMap::new();
        let mut invalid_header = false;
        for (name, value) in request.headers {
            if is_host_managed_header(&name) {
                continue;
            }
            match (name.parse::<HeaderName>(), value.parse::<HeaderValue>()) {
                (Ok(name), Ok(value)) => {
                    headers.append(name, value);
                }
                _ => invalid_header = true,
            }
        }
        if invalid_header {
            warn!(fetch = %log_url, "plugin fetch: dropping invalid header(s)");
        }
        let mut req = self
            .client
            .request(method, url)
            .headers(headers)
            .timeout(Duration::from_millis(timeout_ms));
        if let Some(bytes) = request.body.filter(|bytes| !bytes.is_empty()) {
            req = req.body(bytes);
        }
        let result = self.receive(req, timeout_ms).await;
        match &result {
            Ok(resp) => {
                info!(fetch = %log_url, status = resp.status, bytes = resp.body.len(), "plugin fetch ok")
            }
            Err(FetchError::Timeout(_)) => warn!(fetch = %log_url, "plugin fetch timed out"),
            // Do not log the error chain: it can include unsanitized redirect URLs.
            Err(_) => warn!(fetch = %log_url, "plugin fetch failed"),
        }
        result
    }

    async fn receive(
        &self,
        request: reqwest::RequestBuilder,
        timeout_ms: u64,
    ) -> Result<FetchResponse, FetchError> {
        let transport_error = |e: reqwest::Error| {
            if e.is_timeout() {
                FetchError::Timeout(timeout_ms)
            } else if e.is_redirect() {
                FetchError::RedirectLimit(MAX_REDIRECTS)
            } else {
                FetchError::Transport(e.without_url().into())
            }
        };
        let mut response = request.send().await.map_err(transport_error)?;
        let max_bytes = self.policy.max_bytes;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            if chunk.len() as u64 > max_bytes.saturating_sub(body.len() as u64) {
                return Err(FetchError::SizeLimit(max_bytes));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(FetchResponse {
            status: response.status().as_u16(),
            headers: response
                .headers()
                .iter()
                .map(|(name, value)| {
                    (
                        name.to_string(),
                        value.to_str().unwrap_or_default().to_string(),
                    )
                })
                .collect(),
            body,
            final_url: response.url().to_string(),
        })
    }
}

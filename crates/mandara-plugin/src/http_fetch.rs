//! Outbound HTTP for plugins.
//!
//! The shared async client honors proxy environment variables. One deadline
//! covers all redirects and the full response body. Logs omit URL credentials,
//! query strings and fragments.

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method, Url};
use tracing::{info, warn};

/// Timeout policy for plugin `fetch` calls.
#[derive(Debug, Clone, Copy)]
pub struct FetchPolicy {
    /// Hard overall timeout per `fetch` call (ms). The plugin's requested
    /// timeout is clamped to this.
    pub timeout_ms: u64,
}

impl Default for FetchPolicy {
    fn default() -> Self {
        Self { timeout_ms: 30_000 }
    }
}

impl FetchPolicy {
    /// Read the per-request deadline from the environment.
    pub fn from_env() -> Self {
        Self {
            timeout_ms: std::env::var("MANDARA_PLUGIN_FETCH_TIMEOUT_MS")
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or_else(|| Self::default().timeout_ms),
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
    /// Permanent: invalid HTTP method or URL.
    #[error("invalid URL or request")]
    InvalidUrl,
    /// Permanent: host policy rejected the URL. Never produced today —
    /// kept for WIT compat.
    #[error("request denied: {0}")]
    Denied(String),
    /// Transient: the call exceeded its (capped) timeout.
    #[error("request timed out after {0} ms")]
    Timeout(u64),
    /// Transient-if-connect: DNS/TLS/connection problem.
    #[error("transport error: {0}")]
    Transport(#[source] reqwest::Error),
}

/// Headers the host manages itself; forwarding the plugin's own copies
/// would be ignored at best and conflict at worst.
fn is_host_managed_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host" | "content-length" | "transfer-encoding" | "connection"
    )
}

/// Shared async client for the `http.fetch` import.
#[derive(Clone)]
pub struct HttpFetcher {
    client: Client,
    policy: FetchPolicy,
}

impl HttpFetcher {
    pub fn new(policy: FetchPolicy) -> Result<Self, reqwest::Error> {
        let client = Client::builder()
            // Replace reqwest's default hop limit; the request deadline still applies.
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                attempt.follow()
            }))
            .build()?;
        Ok(Self { client, policy })
    }

    pub async fn fetch(&self, request: FetchRequest) -> Result<FetchResponse, FetchError> {
        let timeout_ms = request
            .timeout_ms
            .unwrap_or(self.policy.timeout_ms)
            .min(self.policy.timeout_ms);
        let method = request
            .method
            .parse::<Method>()
            .map_err(|_| FetchError::InvalidUrl)?;
        let url = Url::parse(&request.url).map_err(|_| FetchError::InvalidUrl)?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(FetchError::InvalidUrl);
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
            } else {
                FetchError::Transport(e.without_url())
            }
        };
        let mut response = request.send().await.map_err(transport_error)?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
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

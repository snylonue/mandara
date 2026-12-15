//! Behavioral tests for the plugin `fetch` implementation: statuses,
//! headers, bodies, redirects and timeouts. There is no
//! destination policy to test — the host provides plain network access.

use std::time::Duration;

use mandara_plugin::http_fetch::{
    FetchError, FetchPolicy, FetchRequest, FetchResponse, HttpFetcher,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

mod common;

async fn fetch(policy: FetchPolicy, request: FetchRequest) -> Result<FetchResponse, FetchError> {
    HttpFetcher::new(policy)
        .expect("create client")
        .fetch(request)
        .await
}

async fn get(url: &str) -> Result<FetchResponse, FetchError> {
    fetch(
        FetchPolicy::default(),
        FetchRequest {
            method: "GET".into(),
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout_ms: None,
        },
    )
    .await
}

async fn request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<Vec<u8>>,
) -> Result<FetchResponse, FetchError> {
    fetch(
        FetchPolicy::default(),
        FetchRequest {
            method: method.into(),
            url: url.into(),
            headers: headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
            body,
            timeout_ms: None,
        },
    )
    .await
}

fn router() -> Box<common::HttpHandler> {
    Box::new(
        move |target: &str, method: &str, headers: &[(String, String)], body: &[u8]| {
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            match path {
                "/hello" => (
                    200,
                    vec![("Content-Type".into(), "text/plain".into())],
                    b"hello world".to_vec(),
                ),
                "/status/404" => (404, vec![], b"not found".to_vec()),
                "/status/500" => (500, vec![], b"boom".to_vec()),
                "/redirect" => {
                    let hops: u32 = query.parse().unwrap();
                    let next = if hops == 1 {
                        "/hello".into()
                    } else {
                        format!("/redirect?{}", hops - 1)
                    };
                    (302, vec![("Location".into(), next)], vec![])
                }
                "/echo" => {
                    // Reflect method, headers and body as JSON, so tests can
                    // assert exactly what the host forwarded.
                    let mut json = String::from("{");
                    json.push_str(&format!(" \"method\": \"{method}\""));
                    for (name, value) in headers {
                        json.push_str(&format!(", \"{name}\": \"{value}\""));
                    }
                    json.push_str(&format!(
                        ", \"body\": \"{}\" }}",
                        String::from_utf8_lossy(body)
                    ));
                    (
                        200,
                        vec![("Content-Type".into(), "application/json".into())],
                        json.into_bytes(),
                    )
                }
                "/slow" => {
                    let ms: u64 = query
                        .split('=')
                        .nth(1)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(1000);
                    std::thread::sleep(Duration::from_millis(ms));
                    (200, vec![], b"finally".to_vec())
                }
                "/big" => {
                    let n: usize = query
                        .split('=')
                        .nth(1)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(1024);
                    (200, vec![], vec![b'x'; n])
                }
                _ => (404, vec![], b"no route".to_vec()),
            }
        },
    )
}

/// Return 404 and 500 responses to the guest rather than converting them into transport failures.
#[tokio::test]
async fn application_level_statuses_are_not_errors() {
    let server = common::MockServer::start(router());
    let resp = get(&server.url("/status/404"))
        .await
        .expect("404 is a response, not an error");
    assert_eq!(resp.status, 404);
    assert_eq!(resp.body, b"not found");

    let resp = get(&server.url("/status/500"))
        .await
        .expect("500 is a response, not an error");
    assert_eq!(resp.status, 500);
}

/// A successful fetch exposes the status, content type and original body bytes together.
#[tokio::test]
async fn response_headers_and_body_are_returned() {
    let server = common::MockServer::start(router());
    let resp = get(&server.url("/hello")).await.expect("ok");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"hello world");
    assert!(
        resp.headers
            .iter()
            .any(|(n, v)| n.eq_ignore_ascii_case("content-type") && v == "text/plain")
    );
}

/// The upstream echo server must receive both the requested POST method and payload.
#[tokio::test]
async fn post_body_and_method_are_sent() {
    let server = common::MockServer::start(router());
    let resp = request("POST", &server.url("/echo"), &[], Some(b"data".to_vec()))
        .await
        .expect("POST reaches the server");
    let echoed: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(echoed["method"], "POST");
    assert_eq!(echoed["body"], "data");
}

/// Custom HTTP method tokens must reach the server without case normalization.
#[tokio::test]
async fn method_tokens_keep_their_case() {
    let server = common::MockServer::start(router());
    let response = request("Custom-Method", &server.url("/echo"), &[], None)
        .await
        .unwrap();
    let echoed: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(echoed["method"], "Custom-Method");
}

/// Reject empty or whitespace-containing method names
/// rather than trimming them into valid requests.
#[tokio::test]
async fn invalid_method_tokens_are_rejected() {
    let server = common::MockServer::start(router());
    for method in ["", " GET ", "BAD METHOD"] {
        let err = request(method, &server.url("/echo"), &[], None)
            .await
            .expect_err("invalid method must not be sent");
        assert!(matches!(err, FetchError::InvalidUrl));
    }
}

/// Malformed addresses and non-HTTP schemes fail with the public invalid URL error.
#[tokio::test]
async fn malformed_and_unsupported_urls_are_rejected() {
    for url in ["not a URL", "file:///example"] {
        assert!(matches!(get(url).await, Err(FetchError::InvalidUrl)));
    }
}

/// A slow upstream cannot keep a request alive past the host timeout cap.
#[tokio::test]
async fn slow_source_hits_the_timeout_cap() {
    let server = common::MockServer::start(router());
    let p = FetchPolicy { timeout_ms: 300 };
    let err = fetch(
        p,
        FetchRequest {
            method: "GET".into(),
            url: server.url("/slow?ms=2000"),
            headers: vec![],
            body: None,
            timeout_ms: None,
        },
    )
    .await
    .expect_err("must time out");
    assert!(matches!(err, FetchError::Timeout(300)));
}

/// Receiving response headers must not stop the requested deadline while the body is stalled.
#[tokio::test]
async fn requested_timeout_covers_a_stalled_response_body() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut conn, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(conn.read_u8().await.unwrap());
        }
        conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\na")
            .await
            .unwrap();
        // Keep the connection open without completing the body.
        std::future::pending::<()>().await;
    });
    let err = fetch(
        FetchPolicy::default(),
        FetchRequest {
            method: "GET".into(),
            url,
            headers: vec![],
            body: None,
            timeout_ms: Some(300),
        },
    )
    .await
    .expect_err("the deadline must apply to the body");
    server.abort();
    assert!(matches!(err, FetchError::Timeout(300)));
}

/// A large response must arrive intact even when it exceeds the former default body limit.
#[tokio::test]
async fn response_body_can_exceed_the_former_default_limit() {
    let server = common::MockServer::start(router());
    let size = 64 * 1024 * 1024 + 1;
    let response = get(&server.url(&format!("/big?n={size}"))).await.unwrap();
    assert_eq!(response.body.len(), size);
}

/// After twelve redirects the guest receives the destination body and final URL.
#[tokio::test]
async fn redirect_chains_are_followed_and_reported() {
    let server = common::MockServer::start(router());
    let resp = get(&server.url("/redirect?12"))
        .await
        .expect("redirects followed");
    assert_eq!(resp.body, b"hello world");
    assert!(resp.final_url.ends_with("/hello"));
}

/// A redirect to another origin must not carry the original request's credentials.
#[tokio::test]
async fn cross_origin_redirects_do_not_forward_credentials() {
    let destination = common::MockServer::start(router());
    let location = destination.url("/echo");
    let source = common::MockServer::start(move |_, _, _, _| {
        (302, vec![("Location".into(), location.clone())], vec![])
    });
    let response = request(
        "POST",
        &source.url("/redirect"),
        &[
            ("Authorization", "Bearer secret"),
            ("Cookie", "token=secret"),
        ],
        Some(b"private-body".to_vec()),
    )
    .await
    .unwrap();
    let echoed: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(echoed["method"], "GET");
    assert_eq!(echoed["body"], "");
    for header in ["authorization", "cookie"] {
        assert!(echoed.get(header).is_none(), "{header} was forwarded");
    }
}

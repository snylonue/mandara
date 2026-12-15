use super::*;

/// API errors must send both the expected HTTP status and the matching JSON error payload.
#[tokio::test]
async fn errors_keep_status_and_structured_body() {
    let cases = [
        (
            ApiError::BadRequest("invalid".into()),
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error":"invalid"}),
        ),
        (
            ApiError::NotFound("chapter".into()),
            StatusCode::NOT_FOUND,
            serde_json::json!({"error":"chapter"}),
        ),
        (
            ApiError::ConflictWithFiles(vec!["file".into()]),
            StatusCode::CONFLICT,
            serde_json::json!({"error":"still has 1 file(s); delete the files first","files":["file"]}),
        ),
        (
            ApiError::invalid_input(anyhow::anyhow!("bad input")),
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error":"bad input"}),
        ),
        (
            ApiError::ConfigErrors(mandara_plugin::ConfigErrors(vec![])),
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error":"invalid plugin configuration","errors":[]}),
        ),
        (
            ApiError::internal(anyhow::anyhow!("private details")),
            StatusCode::INTERNAL_SERVER_ERROR,
            serde_json::json!({"error":"internal server error"}),
        ),
    ];
    for (error, status, body) in cases {
        let response = error.into_response();
        assert_eq!(response.status(), status);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            body
        );
    }
}

/// Wrapping a failure preserves its diagnostic context and the message from the underlying cause.
#[test]
fn diagnostic_errors_keep_their_original_cause() {
    let error = ApiError::internal(anyhow::anyhow!("root cause").context("cache write"));
    assert_eq!(
        std::error::Error::source(&error).unwrap().to_string(),
        "cache write"
    );
    assert!(error.to_string().contains("root cause"));
}

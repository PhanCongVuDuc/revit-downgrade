//! HTTP API error representation and mapping from transport-neutral domain errors.

use crate::model::{DomainError, ErrorStatus};
use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

/// An API error rendered as `{"error":{"code","message","retry_after_s"}}`.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub retry_after_s: Option<u64>,
}

impl ApiError {
    /// Constructs a structured API error without a `Retry-After` header.
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            retry_after_s: None,
        }
    }

    /// Attaches a `Retry-After` duration in seconds.
    pub fn retry_after(mut self, secs: u64) -> Self {
        self.retry_after_s = Some(secs);
        self
    }
}

impl From<ErrorStatus> for StatusCode {
    fn from(status: ErrorStatus) -> Self {
        match status {
            ErrorStatus::BadRequest => StatusCode::BAD_REQUEST,
            ErrorStatus::Forbidden => StatusCode::FORBIDDEN,
            ErrorStatus::NotFound => StatusCode::NOT_FOUND,
            ErrorStatus::Conflict => StatusCode::CONFLICT,
            ErrorStatus::Gone => StatusCode::GONE,
            ErrorStatus::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            ErrorStatus::UnprocessableEntity => StatusCode::UNPROCESSABLE_ENTITY,
            ErrorStatus::TooManyRequests => StatusCode::TOO_MANY_REQUESTS,
            ErrorStatus::InsufficientStorage => StatusCode::INSUFFICIENT_STORAGE,
            ErrorStatus::ServiceUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            ErrorStatus::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl From<DomainError> for ApiError {
    fn from(err: DomainError) -> Self {
        Self {
            status: err.status.into(),
            code: err.code,
            message: err.message,
            retry_after_s: err.retry_after_s,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = serde_json::json!({
            "error": {
                "code": self.code,
                "message": self.message,
                "retry_after_s": self.retry_after_s,
            }
        });
        let mut resp = (self.status, Json(body)).into_response();
        if let Some(s) = self.retry_after_s {
            resp.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(s));
        }
        resp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn api_error_json_shape() {
        let r = ApiError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "Slow down")
            .retry_after(42)
            .into_response();
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(r.headers()["retry-after"], "42");
        let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"error":{"code":"rate_limited","message":"Slow down","retry_after_s":42}})
        );

        let r = ApiError::new(StatusCode::NOT_FOUND, "not_found", "x").into_response();
        assert!(r.headers().get("retry-after").is_none());
        let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["error"]["retry_after_s"], serde_json::Value::Null);
    }

    #[test]
    fn domain_error_maps_all_status_variants_to_http() {
        let cases = [
            (ErrorStatus::BadRequest, StatusCode::BAD_REQUEST),
            (ErrorStatus::Forbidden, StatusCode::FORBIDDEN),
            (ErrorStatus::NotFound, StatusCode::NOT_FOUND),
            (ErrorStatus::Conflict, StatusCode::CONFLICT),
            (ErrorStatus::Gone, StatusCode::GONE),
            (ErrorStatus::PayloadTooLarge, StatusCode::PAYLOAD_TOO_LARGE),
            (
                ErrorStatus::UnprocessableEntity,
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (ErrorStatus::TooManyRequests, StatusCode::TOO_MANY_REQUESTS),
            (
                ErrorStatus::InsufficientStorage,
                StatusCode::INSUFFICIENT_STORAGE,
            ),
            (
                ErrorStatus::ServiceUnavailable,
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (ErrorStatus::Internal, StatusCode::INTERNAL_SERVER_ERROR),
        ];
        for (domain_status, http_status) in cases {
            let api_err: ApiError = DomainError::new(domain_status, "code", "msg")
                .retry_after(15)
                .into();
            assert_eq!(api_err.status, http_status);
            assert_eq!(api_err.code, "code");
            assert_eq!(api_err.message, "msg");
            assert_eq!(api_err.retry_after_s, Some(15));
        }
    }
}

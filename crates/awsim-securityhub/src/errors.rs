use awsim_core::AwsError;
use awsim_core::error::ErrorType;
use axum::http::StatusCode;
use serde_json::{Map, Value};

/// Build a Security Hub error. Security Hub's error shapes carry `Code`
/// and `Message` members, so both ride along next to the standard
/// `__type` and `message` envelope.
fn error(status: StatusCode, code: &str, message: impl Into<String>) -> AwsError {
    let message = message.into();
    let mut extras = Map::new();
    extras.insert("Code".to_string(), Value::String(code.to_string()));
    extras.insert("Message".to_string(), Value::String(message.clone()));
    AwsError {
        status,
        code: code.to_string(),
        message,
        error_type: if status.is_server_error() {
            ErrorType::Receiver
        } else {
            ErrorType::Sender
        },
        extras: None,
    }
    .with_extras(extras)
}

/// `InvalidInputException` (HTTP 400).
pub fn invalid_input(message: impl Into<String>) -> AwsError {
    error(StatusCode::BAD_REQUEST, "InvalidInputException", message)
}

/// `InvalidAccessException` (HTTP 401).
pub fn invalid_access(message: impl Into<String>) -> AwsError {
    error(StatusCode::UNAUTHORIZED, "InvalidAccessException", message)
}

/// The refusal every operation returns while the hub is off.
pub fn not_subscribed(account_id: &str) -> AwsError {
    invalid_access(format!(
        "Account {account_id} is not subscribed to AWS Security Hub"
    ))
}

/// `ResourceNotFoundException` (HTTP 404).
pub fn resource_not_found(message: impl Into<String>) -> AwsError {
    error(StatusCode::NOT_FOUND, "ResourceNotFoundException", message)
}

/// `ResourceConflictException` (HTTP 409).
pub fn resource_conflict(message: impl Into<String>) -> AwsError {
    error(StatusCode::CONFLICT, "ResourceConflictException", message)
}

/// `InternalException` (HTTP 500).
pub fn internal(message: impl Into<String>) -> AwsError {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "InternalException",
        message,
    )
}

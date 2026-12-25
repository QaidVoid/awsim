use awsim_core::AwsError;
use axum::http::StatusCode;

/// Result of a step of a query.
pub type QueryResult<T> = Result<T, QueryError>;

/// A Neptune engine error: the exception name and its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryError {
    /// Name of the Neptune exception, such as `MalformedQueryException`.
    pub code: &'static str,
    /// Text for the caller.
    pub message: String,
}

impl QueryError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// The query is not valid, or uses a construct that Neptune refuses.
    pub fn malformed(message: impl Into<String>) -> Self {
        Self::new("MalformedQueryException", message)
    }

    /// The query is valid, but Neptune cannot run it.
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new("UnsupportedOperationException", message)
    }

    /// The query failed on the data that it met.
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new("BadRequestException", message)
    }

    /// A number is out of the range of its type.
    pub fn numeric(message: impl Into<String>) -> Self {
        Self::new("InvalidNumericDataException", message)
    }

    /// A custom id is already in use.
    pub fn duplicate_id(kind: &str, id: &str) -> Self {
        Self::new(
            "DuplicateDataException",
            format!("A {kind} with the id '{id}' already exists."),
        )
    }

    /// A request field is missing.
    pub fn missing_parameter(message: impl Into<String>) -> Self {
        Self::new("MissingParameterException", message)
    }

    /// A request field has a value that cannot be read.
    pub fn invalid_parameter(message: impl Into<String>) -> Self {
        Self::new("InvalidParameterException", message)
    }

    /// A write reached a reader endpoint.
    pub fn read_only() -> Self {
        Self::new(
            "ReadOnlyViolationException",
            "openCypher update attempted on a read-only replica",
        )
    }

    /// The query ran longer than the timeout.
    pub fn deadline() -> Self {
        Self::new(
            "TimeLimitExceededException",
            "Operation terminated (deadline exceeded)",
        )
    }

    /// The query needs more rows than one query may hold.
    pub fn out_of_memory() -> Self {
        Self::new(
            "MemoryLimitExceededException",
            "Operation terminated (out of memory)",
        )
    }

    /// The query failed for a reason that is a defect of the emulator.
    pub fn internal() -> Self {
        Self::new(
            "InternalFailureException",
            "Operation terminated (internal error)",
        )
    }

    fn status(&self) -> StatusCode {
        match self.code {
            "TimeLimitExceededException"
            | "MemoryLimitExceededException"
            | "InternalFailureException" => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::BAD_REQUEST,
        }
    }
}

impl From<QueryError> for AwsError {
    fn from(error: QueryError) -> Self {
        let status = error.status();
        let mut aws = if status.is_server_error() {
            AwsError::server_error(error.code, error.message)
        } else {
            AwsError::bad_request(error.code, error.message)
        };
        aws.status = status;
        aws
    }
}

use serde::{Deserialize, Serialize};

/// Code of a `401` answer.
pub const UNAUTHENTICATED: &str = "unauthenticated";
/// Code of a `403` answer.
pub const FORBIDDEN: &str = "forbidden";
/// Code of a `404` answer.
pub const NOT_FOUND: &str = "not_found";
/// Code of a `400` answer.
pub const BAD_REQUEST: &str = "bad_request";

/// The body of every error answer. A response type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

/// The code and message of an error. A response type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorDetail {
    pub code: String,
    pub message: String,
}

impl ErrorBody {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            error: ErrorDetail {
                code: code.to_string(),
                message: message.to_string(),
            },
        }
    }
}

#[derive(Debug)]
/// An error that can occur when interacting with the client.
///
/// The [`Display`](std::fmt::Display) output is a lowercase fragment that
/// reads correctly after "failed to", e.g. "failed to parse the server
/// response: ...".
pub enum ClientError {
    /// An error that occurred when making a request.
    ReqwestError(reqwest::Error),
    /// An error that occurred when deserializing a response.
    DeserializationError(serde_json::Error),
    /// The server answered with an HTTP error status, e.g. from a wrong base
    /// URL or a proxy in front of the server.
    HttpStatus(reqwest::StatusCode),
    /// The server answered with something other than the requested JSON or
    /// binary data (audio or an image), of this MIME type, such as an HTML
    /// login page from a proxy in front of the server.
    UnexpectedContentType(String),
    /// The server answered with a Subsonic error response.
    SubsonicError {
        /// The Subsonic error code, e.g. 40 for a wrong username or password.
        code: i32,
        /// The error message, if the server sent one.
        message: Option<String>,
    },
}
impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::ReqwestError(e) => write!(f, "perform the HTTP request: {e}"),
            ClientError::DeserializationError(e) => write!(f, "parse the server response: {e}"),
            ClientError::HttpStatus(status) => {
                write!(
                    f,
                    "complete the request: the server responded with HTTP {status}"
                )
            }
            ClientError::UnexpectedContentType(content_type) => write!(
                f,
                "complete the request: the server responded with `{content_type}` instead of the requested data"
            ),
            ClientError::SubsonicError { code, message } => {
                write!(f, "complete the request: the server returned error {code}")?;
                if let Some(message) = message {
                    write!(f, " ({message})")?;
                }
                Ok(())
            }
        }
    }
}
impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ClientError::ReqwestError(e) => Some(e),
            ClientError::DeserializationError(e) => Some(e),
            ClientError::HttpStatus(_)
            | ClientError::UnexpectedContentType(_)
            | ClientError::SubsonicError { .. } => None,
        }
    }
}
impl From<reqwest::Error> for ClientError {
    fn from(e: reqwest::Error) -> Self {
        // Request URLs carry the authentication token and salt as query
        // parameters, so they must not reach logs through error messages.
        ClientError::ReqwestError(e.without_url())
    }
}
impl From<serde_json::Error> for ClientError {
    fn from(e: serde_json::Error) -> Self {
        ClientError::DeserializationError(e)
    }
}
/// A result type for the client.
pub type ClientResult<T> = Result<T, ClientError>;

/// A client for the Subsonic API.
pub struct Client {
    pub(crate) base_url: String,
    pub(crate) username: String,
    pub(crate) password: String,
    pub(crate) client_id: String,
    pub(crate) client: reqwest::Client,
}
impl Client {
    /// The Subsonic API version that the client reports with every request.
    pub const API_VERSION: &str = "1.16.1";

    /// Create a new client. `client_id` identifies the application to the
    /// server (the Subsonic `c` parameter).
    pub fn new(
        base_url: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
        client_id: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            username: username.into(),
            password: password.into(),
            client_id: client_id.into(),
            client: reqwest::Client::new(),
        }
    }
}

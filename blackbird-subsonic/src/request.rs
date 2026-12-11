use rand::seq::IndexedRandom as _;
use reqwest::{Response as HttpResponse, header::CONTENT_TYPE};
use serde::{Deserialize, de::DeserializeOwned};

use crate::{Client, ClientError, ClientResult};

/// Making requests to the Subsonic API.
impl Client {
    /// Make a request to the Subsonic API. `T` must contain a field corresponding to
    /// the actual value you want from the endpoint: that is, for `getAlbum`,
    /// `T` should be `{ album: AlbumWithSongsID3 }`.
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails, the server answers with an
    /// HTTP error status or a Subsonic error, or the response is not valid.
    pub async fn request<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        parameters: &[(&str, String)],
    ) -> ClientResult<T> {
        let (_, bytes) = self.fetch(endpoint, parameters).await?;
        Self::parse_response::<T>(&bytes)
    }

    /// Requests binary data (audio or an image) from `endpoint`. The server
    /// answers a failed request with a Subsonic error instead of the data,
    /// which is told apart from the data by its content type, so that an
    /// error is never mistaken for the data.
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails, the server answers with an
    /// HTTP error status or a Subsonic error, or the response isn't binary
    /// data (e.g. an HTML page from a proxy in front of the server).
    pub(crate) async fn request_binary(
        &self,
        endpoint: &str,
        parameters: &[(&str, String)],
    ) -> ClientResult<Vec<u8>> {
        let (content_type, bytes) = self.fetch(endpoint, parameters).await?;
        match content_type {
            ContentType::Json => Err(match Self::parse_response::<()>(&bytes) {
                Err(error) => error,
                Ok(()) => ClientError::UnexpectedContentType("application/json".to_string()),
            }),
            ContentType::Text(content_type) => {
                Err(ClientError::UnexpectedContentType(content_type))
            }
            ContentType::Binary => Ok(bytes),
        }
    }

    /// The error for a response with the HTTP error `status`: the Subsonic
    /// error in its body, if it carries one, as that says more.
    fn error_for_status(
        status: reqwest::StatusCode,
        content_type: ContentType,
        bytes: &[u8],
    ) -> ClientError {
        if content_type == ContentType::Json
            && let Err(error @ ClientError::SubsonicError { .. }) =
                Self::parse_response::<()>(bytes)
        {
            return error;
        }
        ClientError::HttpStatus(status)
    }

    /// Requests `endpoint`, returning the response's content type and body,
    /// or an error for an HTTP error status.
    async fn fetch(
        &self,
        endpoint: &str,
        parameters: &[(&str, String)],
    ) -> ClientResult<(ContentType, Vec<u8>)> {
        let (salt, token) = self.generate_salt_and_token();
        let request = self
            .client
            .get(format!("{}/rest/{endpoint}", self.base_url))
            .query(&[
                ("u", self.username.clone()),
                ("v", Self::API_VERSION.to_string()),
                ("c", self.client_id.clone()),
                ("f", "json".to_string()),
                ("t", token),
                ("s", salt),
            ])
            .query(parameters);

        let response = request.send().await?;
        let content_type = ContentType::of(&response);
        let status = response.status();
        let bytes = response.bytes().await?;
        if status.is_client_error() || status.is_server_error() {
            return Err(Self::error_for_status(status, content_type, &bytes));
        }
        Ok((content_type, bytes.into()))
    }

    fn parse_response<T: DeserializeOwned>(bytes: &[u8]) -> ClientResult<T> {
        // Check the status first, so a failed response is recognized before
        // the endpoint-specific body is parsed. The typed body uses
        // `#[serde(flatten)]`, which would otherwise try to parse the body
        // first and report a confusing "missing field" error instead of the
        // server's actual error. The status pass skips the body without
        // building anything from it.
        let response: Response<Status> = serde_json::from_slice(bytes)?;
        if response.subsonic_response.status == ResponseStatus::Failed {
            return Err(match response.subsonic_response.error {
                Some(error) => ClientError::SubsonicError {
                    code: error.code,
                    message: error.message,
                },
                None => ClientError::SubsonicError {
                    code: 0,
                    message: Some("server returned an error with no details".to_string()),
                },
            });
        }

        let response: Response<Body<T>> = serde_json::from_slice(bytes)?;
        Ok(response.subsonic_response.body)
    }

    fn generate_salt_and_token(&self) -> (String, String) {
        let mut rng = rand::rng();

        let password = &self.password;
        const CHARSET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let salt = String::from_iter(CHARSET.choose_multiple(&mut rng, 16).map(|c| *c as char));

        let token = format!("{password}{salt}");
        let token = format!("{:x}", md5::compute(token));

        (salt, token)
    }
}

/// What a response's `Content-Type` says it holds.
#[derive(Debug, PartialEq, Eq)]
enum ContentType {
    /// JSON, which is what Subsonic responses (including errors) are, as
    /// every request asks for JSON.
    Json,
    /// Text that isn't JSON, such as an HTML error page or a Subsonic
    /// response in XML, with its MIME type.
    Text(String),
    /// Anything else, which is taken to be the binary data requested. A
    /// response without a content type is taken to be binary data too.
    Binary,
}

impl ContentType {
    fn of(response: &HttpResponse) -> Self {
        let Some(value) = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
        else {
            return ContentType::Binary;
        };
        let mime = value
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        match mime.as_str() {
            "application/json" | "text/json" => ContentType::Json,
            "application/xml" => ContentType::Text(mime),
            _ if mime.starts_with("text/") => ContentType::Text(mime),
            _ => ContentType::Binary,
        }
    }
}

/// The envelope every response comes in.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Response<T> {
    subsonic_response: T,
}

/// Whether a response succeeded, ignoring its body.
#[derive(Debug, Deserialize)]
struct Status {
    status: ResponseStatus,
    error: Option<ResponseError>,
}

/// The body of a successful response, made of the envelope's fields. A body
/// without fields of its own (e.g. that of `ping`) is `()`.
#[derive(Debug, Deserialize)]
struct Body<T> {
    #[serde(flatten)]
    body: T,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
/// The status of a response.
enum ResponseStatus {
    /// The request was successful.
    Ok,
    /// The request failed.
    Failed,
}

#[derive(Debug, Deserialize)]
/// An error that occurred when making a request.
struct ResponseError {
    /// The error code.
    code: i32,
    /// The error message.
    message: Option<String>,
}

#[cfg(test)]
mod tests {
    use crate::Client;

    #[test]
    fn token_is_lowercase_hex_md5_of_password_and_salt() {
        let client = Client::new("http://localhost", "user", "password", "test");
        let (salt, token) = client.generate_salt_and_token();
        let digest = md5::compute(format!("password{salt}"));
        assert_eq!(salt.len(), 16);
        assert!(salt.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        assert_eq!(token.len(), 32);
        assert!(
            token
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        );
        for (pair, byte) in token.as_bytes().as_chunks::<2>().0.iter().zip(digest.0) {
            assert_eq!(
                u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap(),
                byte
            );
        }
    }
}

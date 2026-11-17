use rand::seq::IndexedRandom as _;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{Client, ClientError, ClientResult};

/// Making requests to the Subsonic API.
impl Client {
    /// Make a request to the Subsonic API. `T` must contain a field corresponding to
    /// the actual value you want from the endpoint: that is, for `getAlbum`,
    /// `T` should be `{ album: AlbumWithSongsID3 }`.
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails or the response is not valid.
    pub async fn request<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        parameters: &[(&str, String)],
    ) -> ClientResult<T> {
        let bytes = self.request_raw(endpoint, parameters).await?;
        Self::parse_response::<T>(&bytes)
    }

    pub(crate) async fn request_raw(
        &self,
        endpoint: &str,
        parameters: &[(&str, String)],
    ) -> ClientResult<Vec<u8>> {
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

        Ok(request.send().await?.bytes().await?.into())
    }

    /// Check if the response contains a Subsonic error. Used for
    /// binary data endpoints.
    ///
    /// # Errors
    ///
    /// Returns an error if the response contains a Subsonic error.
    pub fn check_for_subsonic_error_in_bytes(bytes: Vec<u8>) -> Result<Vec<u8>, ClientError> {
        match Self::parse_response::<()>(&bytes) {
            Err(err @ ClientError::SubsonicError { .. }) => Err(err),
            _ => Ok(bytes),
        }
    }

    fn parse_response<T: DeserializeOwned>(bytes: &[u8]) -> ClientResult<T> {
        // Deserialize into an untyped body first so a failed response is
        // recognized before the endpoint-specific body is parsed. The typed
        // `SubsonicResponse<T>` uses `#[serde(flatten)]`, which would
        // otherwise try to parse the body first and report a confusing
        // "missing field" error instead of the server's actual error.
        let response: Response<serde_json::Value> = serde_json::from_slice(bytes)?;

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

        // For successful responses, re-parse with the typed body. This keeps
        // the original semantics for unit-tupled bodies (e.g. `ping` uses
        // `T = ()`, where the body is derived from the envelope's remaining
        // fields rather than a `null` literal) and for `#[serde(flatten)]`
        // bodies in general.
        let response: Response<T> = serde_json::from_slice(bytes)?;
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Response<T> {
    pub subsonic_response: SubsonicResponse<T>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubsonicResponse<T> {
    status: ResponseStatus,
    version: String,
    error: Option<ResponseError>,

    // Response body
    #[serde(flatten)]
    body: T,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
/// The status of a response.
enum ResponseStatus {
    /// The request was successful.
    Ok,
    /// The request failed.
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

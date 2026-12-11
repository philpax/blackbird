use serde::{Deserialize, Serialize};

use crate::{Client, ClientResult};

/// A server-advertised OpenSubsonic extension, as returned by the
/// `getOpenSubsonicExtensions` endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OpenSubsonicExtension {
    /// The extension name, e.g. `sonicSimilarity`.
    pub name: String,
    /// The versions of the extension that the server supports.
    #[serde(default)]
    pub versions: Vec<u32>,
}

/// OpenSubsonic extension discovery.
impl Client {
    /// Query the server for the OpenSubsonic extensions it supports.
    ///
    /// This endpoint is part of OpenSubsonic itself. Servers that do not
    /// implement OpenSubsonic return an error instead, which callers can treat
    /// the same as an empty list.
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails or the response is not valid.
    pub async fn get_open_subsonic_extensions(&self) -> ClientResult<Vec<OpenSubsonicExtension>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct OpenSubsonicExtensionsApiResponse {
            #[serde(default)]
            open_subsonic_extensions: Vec<OpenSubsonicExtension>,
        }

        Ok(self
            .request::<OpenSubsonicExtensionsApiResponse>("getOpenSubsonicExtensions", &[])
            .await?
            .open_subsonic_extensions)
    }
}

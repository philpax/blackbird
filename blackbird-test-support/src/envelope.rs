//! Subsonic response bodies, built in one place so that every mock serves the
//! same shapes as a real server.
//!
//! A response body is a `subsonic-response` object holding the status, the
//! API version, and the endpoint's own fields. The helpers here take those
//! fields as a JSON fragment (e.g. `"song":[...]`), the way the Subsonic and
//! OpenSubsonic specifications write them.

use serde_json::json;

/// The API version reported in every mock response, which must match
/// `blackbird_subsonic::Client::API_VERSION` (pinned by a test there).
pub const API_VERSION: &str = "1.16.1";

/// A successful response carrying the given fields, which may be empty (as
/// for `ping`).
pub fn ok(fields: &str) -> String {
    if fields.is_empty() {
        format!(r#"{{"subsonic-response":{{"status":"ok","version":"{API_VERSION}"}}}}"#)
    } else {
        format!(r#"{{"subsonic-response":{{"status":"ok","version":"{API_VERSION}",{fields}}}}}"#)
    }
}

/// A failed response with the given Subsonic error code and message.
pub fn error(code: u32, message: &str) -> String {
    json!({
        "subsonic-response": {
            "status": "failed",
            "version": API_VERSION,
            "error": { "code": code, "message": message },
        }
    })
    .to_string()
}

/// The response served for an endpoint that a test didn't register.
pub fn not_stubbed() -> String {
    error(0, "not stubbed")
}

/// The `getOpenSubsonicExtensions` field for the given extension names and
/// their supported versions. Per the OpenSubsonic specification, this is a
/// bare array of `{ name, versions }` objects.
pub fn open_subsonic_extensions(extensions: &[(&str, &[u32])]) -> String {
    let extensions: Vec<_> = extensions
        .iter()
        .map(|(name, versions)| json!({ "name": name, "versions": versions }))
        .collect();
    format!(r#""openSubsonicExtensions":{}"#, json!(extensions))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pinned to the shape in the OpenSubsonic specification, which is what
    /// `blackbird-subsonic` parses.
    #[test]
    fn open_subsonic_extensions_are_a_bare_array_of_names_and_versions() {
        assert_eq!(
            ok(&open_subsonic_extensions(&[
                ("sonicSimilarity", &[1]),
                ("songLyrics", &[1, 2]),
            ])),
            r#"{"subsonic-response":{"status":"ok","version":"1.16.1","openSubsonicExtensions":[{"name":"sonicSimilarity","versions":[1]},{"name":"songLyrics","versions":[1,2]}]}}"#
        );
    }

    #[test]
    fn errors_carry_their_code_and_message() {
        let body: serde_json::Value = serde_json::from_str(&error(70, "not found")).unwrap();
        assert_eq!(body["subsonic-response"]["status"], "failed");
        assert_eq!(body["subsonic-response"]["error"]["code"], 70);
        assert_eq!(body["subsonic-response"]["error"]["message"], "not found");
    }
}

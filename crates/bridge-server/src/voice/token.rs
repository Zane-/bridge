//! LiveKit access tokens: `HS256` JSON Web Tokens signed with the server's API secret.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

/// What an identity may do in a call's room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoGrant {
    /// A person: speaks through their microphone and hears the others.
    Person,
    /// The worker's ear: hears the others and says nothing.
    Listener,
    /// One agent's voice: speaks and hears nothing.
    Speaker,
}

impl VideoGrant {
    /// The `video` claim for `room`.
    #[must_use]
    pub fn to_claim(self, room: &str) -> Value {
        let (publish, subscribe, hidden) = match self {
            Self::Person => (true, true, false),
            Self::Listener => (false, true, true),
            Self::Speaker => (true, false, false),
        };
        json!({
            "roomJoin": true,
            "room": room,
            "canPublish": publish,
            "canPublishSources": ["microphone"],
            "canSubscribe": subscribe,
            "canPublishData": false,
            "hidden": hidden,
        })
    }
}

fn sign(secret: &[u8], message: &[u8]) -> Vec<u8> {
    // HMAC takes a key of any length, so this cannot fail.
    Hmac::<Sha256>::new_from_slice(secret).map_or_else(
        |_| Vec::new(),
        |mut mac| {
            mac.update(message);
            mac.finalize().into_bytes().to_vec()
        },
    )
}

/// Signs a token for `identity` that is valid until `expires` (Unix seconds).
#[must_use]
pub fn mint(
    api_key: &str,
    api_secret: &str,
    identity: &str,
    name: &str,
    video: &Value,
    now: i64,
    expires: i64,
) -> String {
    let header = json!({ "alg": "HS256", "typ": "JWT" });
    let claims = json!({
        "iss": api_key,
        "sub": identity,
        "name": name,
        // Allows for a LiveKit server whose clock runs a little behind.
        "nbf": now - 10,
        "exp": expires,
        "video": video,
    });
    let signed = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header.to_string()),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let signature = URL_SAFE_NO_PAD.encode(sign(api_secret.as_bytes(), signed.as_bytes()));
    format!("{signed}.{signature}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_as_hmac_sha256() {
        // RFC 4231, test case 2.
        let expected = [
            0x5b, 0xdc, 0xc1, 0x46, 0xbf, 0x60, 0x75, 0x4e, 0x6a, 0x04, 0x24, 0x26, 0x08, 0x95,
            0x75, 0xc7, 0x5a, 0x00, 0x3f, 0x08, 0x9d, 0x27, 0x39, 0x83, 0x9d, 0xec, 0x58, 0xb9,
            0x64, 0xec, 0x38, 0x43,
        ];
        assert_eq!(sign(b"Jefe", b"what do ya want for nothing?"), expected);
    }

    #[test]
    fn grants_keep_each_identity_to_its_job() {
        for (grant, publish, subscribe) in [
            (VideoGrant::Person, true, true),
            (VideoGrant::Listener, false, true),
            (VideoGrant::Speaker, true, false),
        ] {
            let claim = grant.to_claim("room");
            assert_eq!(claim["canPublish"], publish);
            assert_eq!(claim["canSubscribe"], subscribe);
            assert_eq!(claim["canPublishData"], false);
            assert_eq!(claim["canPublishSources"], json!(["microphone"]));
        }
    }
}

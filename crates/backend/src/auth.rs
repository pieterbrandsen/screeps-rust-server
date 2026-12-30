//! Stateless HMAC-SHA1 tokens (300 s TTL) + PBKDF2-HMAC-SHA1/SHA256 verification.

use util::base64;
use util::hmac::{ct_eq, hmac_sha1, pbkdf2_hmac_sha1, pbkdf2_hmac_sha256, to_hex};

pub const TOKEN_TTL_SECS: u64 = 300;

pub fn issue_token(secret: &[u8], user_id: &str, now_secs: u64) -> String {
    let payload = format!("{user_id}:{now_secs}");
    let sig = hmac_sha1(secret, payload.as_bytes());
    format!(
        "{}.{}",
        base64::encode_url_nopad(payload.as_bytes()),
        base64::encode_url_nopad(&sig)
    )
}

pub fn verify_token(secret: &[u8], token: &str, now_secs: u64) -> Option<String> {
    let (p_b64, s_b64) = token.split_once('.')?;
    let payload = base64::decode(p_b64).ok()?;
    let sig = base64::decode(s_b64).ok()?;
    let expected = hmac_sha1(secret, &payload);
    if !ct_eq(&sig, &expected) {
        return None;
    }
    let text = std::str::from_utf8(&payload).ok()?;
    let (uid, ts_str) = text.rsplit_once(':')?;
    let issued: u64 = ts_str.parse().ok()?;
    if now_secs.saturating_sub(issued) > TOKEN_TTL_SECS {
        return None;
    }
    Some(uid.to_string())
}

pub fn hash_password_sha256(password: &str, salt: &str, iterations: u32) -> String {
    to_hex(&pbkdf2_hmac_sha256(
        password.as_bytes(),
        salt.as_bytes(),
        iterations,
        32,
    ))
}

pub fn verify_password(password: &str, salt: &str, algo: &str, expected_hex: &str, iterations: u32) -> bool {
    let computed = match algo {
        "pbkdf2-sha1" => to_hex(&pbkdf2_hmac_sha1(
            password.as_bytes(),
            salt.as_bytes(),
            iterations,
            expected_hex.len() / 2,
        )),
        "pbkdf2-sha256" => to_hex(&pbkdf2_hmac_sha256(
            password.as_bytes(),
            salt.as_bytes(),
            iterations,
            expected_hex.len() / 2,
        )),
        _ => return false,
    };
    ct_eq(computed.as_bytes(), expected_hex.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_roundtrip_and_expiry() {
        let secret = b"test-secret-key";
        let tok = issue_token(secret, "u1", 1000);
        assert_eq!(verify_token(secret, &tok, 1200).as_deref(), Some("u1"));
        assert_eq!(verify_token(secret, &tok, 1301), None);
        assert_eq!(verify_token(b"wrong", &tok, 1001), None);
    }
}

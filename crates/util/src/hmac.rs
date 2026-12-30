//! HMAC-SHA1/256 (RFC 2104) and PBKDF2-HMAC-SHA1/256 (RFC 2898 / RFC 6070).

use crate::sha1::{self, Sha1};
use crate::sha256::{self, Sha256};

pub fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; sha1::DIGEST_LEN] {
    let mut k_pad = [0u8; sha1::BLOCK_LEN];
    if key.len() > sha1::BLOCK_LEN {
        let h = sha1::digest(key);
        k_pad[..sha1::DIGEST_LEN].copy_from_slice(&h);
    } else {
        k_pad[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; sha1::BLOCK_LEN];
    let mut opad = [0x5cu8; sha1::BLOCK_LEN];
    for i in 0..sha1::BLOCK_LEN {
        ipad[i] ^= k_pad[i];
        opad[i] ^= k_pad[i];
    }
    let mut inner = Sha1::new();
    inner.update(&ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();

    let mut outer = Sha1::new();
    outer.update(&opad);
    outer.update(&inner_digest);
    outer.finalize()
}

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; sha256::DIGEST_LEN] {
    let mut k_pad = [0u8; sha256::BLOCK_LEN];
    if key.len() > sha256::BLOCK_LEN {
        let h = sha256::digest(key);
        k_pad[..sha256::DIGEST_LEN].copy_from_slice(&h);
    } else {
        k_pad[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; sha256::BLOCK_LEN];
    let mut opad = [0x5cu8; sha256::BLOCK_LEN];
    for i in 0..sha256::BLOCK_LEN {
        ipad[i] ^= k_pad[i];
        opad[i] ^= k_pad[i];
    }
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_digest);
    outer.finalize()
}

pub fn pbkdf2_hmac_sha1(password: &[u8], salt: &[u8], iterations: u32, dk_len: usize) -> Vec<u8> {
    pbkdf2_generic::<{ sha1::DIGEST_LEN }>(password, salt, iterations, dk_len, hmac_sha1)
}

pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32, dk_len: usize) -> Vec<u8> {
    pbkdf2_generic::<{ sha256::DIGEST_LEN }>(password, salt, iterations, dk_len, hmac_sha256)
}

fn pbkdf2_generic<const HLEN: usize>(
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    dk_len: usize,
    prf: fn(&[u8], &[u8]) -> [u8; HLEN],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(dk_len);
    let mut block_idx = 1u32;
    let mut salt_buf = Vec::with_capacity(salt.len() + 4);
    salt_buf.extend_from_slice(salt);
    salt_buf.extend_from_slice(&[0u8; 4]);

    while out.len() < dk_len {
        let len = salt.len();
        salt_buf[len..len + 4].copy_from_slice(&block_idx.to_be_bytes());
        let mut u = prf(password, &salt_buf);
        let mut t = u;
        for _ in 1..iterations {
            u = prf(password, &u);
            for i in 0..HLEN {
                t[i] ^= u[i];
            }
        }
        let take = (dk_len - out.len()).min(HLEN);
        out.extend_from_slice(&t[..take]);
        block_idx += 1;
    }
    out
}

/// Constant-time slice equality check for token/hash comparisons.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6070_pbkdf2_sha1_vectors() {
        assert_eq!(
            to_hex(&pbkdf2_hmac_sha1(b"password", b"salt", 1, 20)),
            "0c60c80f961f0e71f3a9b524af6012062fe037a6"
        );
        assert_eq!(
            to_hex(&pbkdf2_hmac_sha1(b"password", b"salt", 2, 20)),
            "ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957"
        );
        assert_eq!(
            to_hex(&pbkdf2_hmac_sha1(b"password", b"salt", 4096, 20)),
            "4b007901b765489abead49d926f721d065a429c1"
        );
        assert_eq!(
            to_hex(&pbkdf2_hmac_sha1(
                b"passwordPASSWORDpassword",
                b"saltSALTsaltSALTsaltSALTsaltSALTsalt",
                4096,
                25
            )),
            "3d2eec4fe41c849b80c8d83662c0e44a8b291a964cf2f07038"
        );
        assert_eq!(
            to_hex(&pbkdf2_hmac_sha1(b"pass\0word", b"sa\0lt", 4096, 16)),
            "56fa6aa75548099dcc37d7f03425e0c3"
        );
    }

    #[test]
    fn pbkdf2_sha256_vector() {
        assert_eq!(
            to_hex(&pbkdf2_hmac_sha256(b"password", b"salt", 1, 32)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        assert_eq!(
            to_hex(&pbkdf2_hmac_sha256(b"password", b"salt", 2, 32)),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
    }

    #[test]
    fn ct_eq_works() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}

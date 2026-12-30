//! Zero-dependency core utilities for krebs-rs.
//!
//! Includes order-preserving JSON, ECMAScript number formatting, UTF-16/Latin-1
//! `JsStr`, deflate/zlib/gzip/CRC32, base64, SHA-1, SHA-256, HMAC, PBKDF2,
//! FxHash, seeded deterministic PRNGs, a work-stealing thread pool, OS CPU/sys
//! primitives, and minimal PNG encoding.

pub mod base64;
pub mod date;
pub mod deflate;
pub mod hash;
pub mod hmac;
pub mod json;
pub mod jsstr;
pub mod num;
pub mod png;
pub mod pool;
pub mod rng;
pub mod sha1;
pub mod sha256;
pub mod sys;

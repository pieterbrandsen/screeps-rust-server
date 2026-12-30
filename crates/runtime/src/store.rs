//! Fast-path Rust deserializer for JSON-shaped V8 `ValueSerializer` bytes (Phase 3).

/// Placeholder tag indicating whether bytes can be decoded directly in Rust or must
/// fall back to the worker's system isolate.
#[derive(Debug, PartialEq, Eq)]
pub enum StoreDecodeResult {
    NeedsSystemIsolate,
}

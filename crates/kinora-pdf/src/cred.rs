//! Compatibility shim: API keys moved to `kinora-ai` (one per provider, Windows Credential
//! Manager `Kinora/AI/<provider>`). Kept for callers outside the reader (the screenshot editor
//! asks whether translation is available).

/// The provider chosen for screenshot translation is ready (key saved, or none needed).
pub fn has_api_key() -> bool {
    kinora_ai::configured(kinora_ai::Feature::Screenshot)
}

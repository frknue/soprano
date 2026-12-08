//! Read-only JSON and JWT helpers for inspecting other tools' login files.

use std::fs;
use std::path::Path;

use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use serde_json::{Map, Value};

/// A JSON object, as the other tools' login files hold them.
pub type JsonObject = Map<String, Value>;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AccountFileError {
    #[error("{0} is not valid JSON.")]
    Unreadable(String),
}

/// The JSON object in `path`; None when the file does not exist. Fails when it
/// exists but is not a JSON object.
pub fn json_object_at(path: &Path) -> Result<Option<JsonObject>, AccountFileError> {
    if !path.exists() {
        return Ok(None);
    }
    let unreadable = || AccountFileError::Unreadable(path.display().to_string());
    let data = fs::read(path).map_err(|_| unreadable())?;
    match serde_json::from_slice::<Value>(&data) {
        Ok(Value::Object(object)) => Ok(Some(object)),
        _ => Err(unreadable()),
    }
}

/// The JSON object in `text`, if it is one.
pub fn json_object(text: &str) -> Option<JsonObject> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(object)) => Some(object),
        _ => None,
    }
}

/// The claims of a JWT, without verifying it: only used to read who a token
/// says it belongs to and when it expires.
pub fn jwt_claims(token: &str) -> Option<JsonObject> {
    let payload = token.split('.').filter(|part| !part.is_empty()).nth(1)?;
    let normalized = payload.replace('+', "-").replace('/', "_");
    let engine = GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let data = engine.decode(normalized.as_bytes()).ok()?;
    match serde_json::from_slice::<Value>(&data) {
        Ok(Value::Object(object)) => Some(object),
        _ => None,
    }
}

/// The string at `key`, if it is one.
pub(crate) fn string<'a>(object: Option<&'a JsonObject>, key: &str) -> Option<&'a str> {
    object?.get(key)?.as_str()
}

/// The object at `key`, if it is one.
pub(crate) fn object<'a>(object: Option<&'a JsonObject>, key: &str) -> Option<&'a JsonObject> {
    object?.get(key)?.as_object()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_is_not_a_json_object_is_unreadable_not_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.json");
        assert_eq!(json_object_at(&path), Ok(None));
        fs::write(&path, b"[1]").unwrap();
        assert!(matches!(json_object_at(&path), Err(AccountFileError::Unreadable(_))));
    }

    #[test]
    fn jwt_claims_are_read_without_padding() {
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"email":"a@b.c"}"#);
        let claims = jwt_claims(&format!("eyJhbGciOiJub25lIn0.{payload}.signature")).unwrap();
        assert_eq!(claims["email"], "a@b.c");
        assert!(jwt_claims("not-a-jwt").is_none());
    }
}

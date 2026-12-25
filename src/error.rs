//! Structured error payloads for agent callers.
//!
//! Human-readable `anyhow` messages stay on stderr; when `--json` is set the
//! same failure is printed to stdout as `{ "error": { code, message,
//! available, fix_hint } }` so an agent can recover programmatically.

use std::sync::atomic::Ordering;

use serde::Serialize;

#[derive(Debug, Serialize)]
pub(crate) struct ErrorPayload {
    pub(crate) code: String,
    pub(crate) message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) available: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) fix_hint: Option<String>,
}

#[derive(Debug)]
pub(crate) struct MemrouteError {
    pub(crate) code: String,
    pub(crate) message: String,
    pub(crate) available: Vec<String>,
    pub(crate) fix_hint: Option<String>,
}

impl MemrouteError {
    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            available: Vec::new(),
            fix_hint: None,
        }
    }

    pub(crate) fn with_available(mut self, available: Vec<String>) -> Self {
        self.available = available;
        self
    }

    pub(crate) fn with_fix_hint(mut self, fix_hint: impl Into<String>) -> Self {
        self.fix_hint = Some(fix_hint.into());
        self
    }

    pub(crate) fn payload(&self) -> ErrorPayload {
        ErrorPayload {
            code: self.code.clone(),
            message: self.message.clone(),
            available: self.available.clone(),
            fix_hint: self.fix_hint.clone(),
        }
    }
}

impl std::fmt::Display for MemrouteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for MemrouteError {}

/// Build a structured error from an error code and message; attach
/// `available` / `fix_hint` before converting into `anyhow::Error`.
pub(crate) fn fail(code: &str, message: impl Into<String>) -> MemrouteError {
    MemrouteError::new(code, message)
}

/// Extract the structured payload from an error chain, if present.
pub(crate) fn payload_of(error: &anyhow::Error) -> Option<ErrorPayload> {
    error
        .downcast_ref::<MemrouteError>()
        .map(MemrouteError::payload)
}

/// Report a failure: structured JSON on stdout in `--json` mode, human message
/// on stderr otherwise.
pub(crate) fn report(error: &anyhow::Error) {
    if crate::util::JSON_OUTPUT.load(Ordering::Relaxed) {
        let payload = payload_of(error).unwrap_or_else(|| ErrorPayload {
            code: "internal_error".to_owned(),
            message: error.to_string(),
            available: Vec::new(),
            fix_hint: None,
        });
        if let Ok(rendered) = serde_json::to_string_pretty(&serde_json::json!({
            "error": payload
        })) {
            println!("{rendered}");
        }
    } else {
        eprintln!("Error: {error}");
    }
}

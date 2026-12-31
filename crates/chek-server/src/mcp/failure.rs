//! What a failed tool call tells the assistant: a code, a message and what
//! to try next, as text and as data in `structuredContent.error`.

use serde_json::{Map, Value, json};

/// A tool call that failed. `code` is the API's own error code when the API
/// answered, or `invalid_arguments`, `unknown_operation`, `unsupported` or
/// `export_failed` when the call never reached it.
pub struct Failure {
    code: String,
    message: String,
    status: Option<u16>,
    operation_id: Option<String>,
    hint: Option<String>,
    /// What else the API said, such as `current` on a `progress_conflict`.
    /// Boxed so a `Result` that carries a failure stays small.
    details: Option<Box<Value>>,
}

impl Failure {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            status: None,
            operation_id: None,
            hint: None,
            details: None,
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_arguments", message)
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn operation(mut self, id: &str) -> Self {
        self.operation_id = Some(id.to_owned());
        self
    }

    /// The API's refusal, with its own `code` and `message` when it sent them.
    pub fn refused(status: u16, body: &[u8], operation_id: Option<&str>) -> Self {
        let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let code = match parsed.get("code").and_then(Value::as_str) {
            Some(code) => code.to_owned(),
            None => format!("http_{status}"),
        };
        let said = match parsed.get("message").and_then(Value::as_str) {
            Some(message) => message.to_owned(),
            None => String::from_utf8_lossy(body).chars().take(500).collect(),
        };
        let details = match parsed {
            Value::Object(mut object) => {
                object.remove("code");
                object.remove("message");
                (!object.is_empty()).then(|| Box::new(Value::Object(object)))
            }
            _ => None,
        };
        Self {
            details,
            hint: hint_for(&code, operation_id),
            code,
            message: format!("Chek answered {status}: {said}"),
            status: Some(status),
            operation_id: operation_id.map(str::to_owned),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    /// The tool result MCP expects for a failure.
    pub fn into_result(self) -> Value {
        let mut text = self.message.clone();
        if let Some(details) = &self.details {
            text.push_str(&format!("\n\n{details}"));
        }
        if let Some(hint) = &self.hint {
            text.push_str(&format!("\n\n{hint}"));
        }
        let mut error = Map::new();
        error.insert("code".to_owned(), json!(self.code));
        error.insert("message".to_owned(), json!(self.message));
        if let Some(status) = self.status {
            error.insert("status".to_owned(), json!(status));
        }
        if let Some(id) = self.operation_id {
            error.insert("operationId".to_owned(), json!(id));
        }
        if let Some(hint) = self.hint {
            error.insert("hint".to_owned(), json!(hint));
        }
        if let Some(details) = self.details {
            error.insert("details".to_owned(), *details);
        }
        json!({
            "content": [{ "type": "text", "text": text }],
            "isError": true,
            "structuredContent": { "error": error }
        })
    }
}

/// What to try after the API refuses a call, by its error code.
fn hint_for(code: &str, operation_id: Option<&str>) -> Option<String> {
    let hint = match code {
        // `http_` codes are refusals without the API's JSON, such as an id that isn't a number.
        "bad_request" | "http_400" | "http_422" => {
            return operation_id.map(|id| {
                format!("Read the arguments {id} takes with describeOperation, then call it again.")
            });
        }
        "forbidden" => {
            "This account isn't allowed to do this. Operations only an admin may run say so in describeOperation."
        }
        "not_found" | "http_404" => {
            "Check the id. Ids come from list and search operations such as searchPublications, listLibraries and listInstalledExtensions."
        }
        "scan_in_progress" => {
            "The library is being scanned. Wait, then read its scan status with getLibrary."
        }
        "progress_conflict" => {
            "A newer position is saved, in details.current. To replace it, save again with its revision as expectedRevision."
        }
        "too_many_attempts" | "too_many_sign_ins" => {
            "The server is limiting attempts. Wait a minute before trying again."
        }
        "source_failed" | "source_unavailable" | "source_check_failed" => {
            "The extension's source failed, not Chek. Try again later, or check the extension with listInstalledExtensions."
        }
        "extension_missing" => {
            "The server lost this extension's file and couldn't fetch it again. Installing the extension again with installExtension puts it back."
        }
        _ => return None,
    };
    Some(hint.to_owned())
}

/// The letters two names differ by.
fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut current = vec![i];
        for j in 1..=b.len() {
            let substitution = previous[j - 1] + usize::from(a[i - 1] != b[j - 1]);
            current.push(substitution.min(previous[j] + 1).min(current[j - 1] + 1));
        }
        previous = current;
    }
    previous[b.len()]
}

/// Up to three of `names` close to `wanted`, closest first, to suggest the
/// one that was meant.
pub fn closest<'a>(wanted: &str, names: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let lower = wanted.to_lowercase();
    let limit = (wanted.chars().count() / 5).max(2);
    let mut near: Vec<(usize, &str)> = names
        .filter_map(|name| {
            let other = name.to_lowercase();
            let contains = lower.len() > 2 && (other.contains(&lower) || lower.contains(&other));
            let distance = if contains {
                1
            } else {
                edit_distance(&lower, &other)
            };
            (distance <= limit).then_some((distance, name))
        })
        .collect();
    near.sort_by_key(|(distance, _)| *distance);
    near.into_iter().take(3).map(|(_, name)| name).collect()
}

/// A failure while making an export, which carries no code of the API's.
impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::new("export_failed", message)
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self::new("export_failed", message)
    }
}

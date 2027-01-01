//! The API's operations, read from `openapi.yaml`, for MCP clients to find,
//! read about and call.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde_json::{Map, Value, json};

/// The contract, built into the server so its tools always match its routes.
const SPEC: &str = include_str!("../../../../openapi.yaml");

/// Routes that make no sense for an assistant: browser-only sign-in steps,
/// the verification page, and OPDS, which repeats the catalog for other apps.
const SKIPPED_OPERATIONS: &[&str] = &["verificationPage", "signInCallback"];
const SKIPPED_TAGS: &[&str] = &["OPDS", "MCP"];

pub struct Operation {
    pub id: String,
    pub method: String,
    pub path: String,
    pub tag: String,
    pub summary: String,
    pub description: String,
    pub parameters: Vec<Parameter>,
    pub body: Option<Body>,
}

pub struct Parameter {
    pub name: String,
    pub in_path: bool,
    pub required: bool,
    schema: Value,
}

pub enum Body {
    Json {
        schema: Value,
        required: bool,
    },
    /// A file's raw bytes, which MCP clients can't send.
    File,
}

pub static OPERATIONS: LazyLock<Vec<Operation>> = LazyLock::new(|| {
    let spec: Value = serde_yaml_ng::from_str(SPEC).expect("openapi.yaml is valid YAML");
    read_operations(&spec)
});

pub fn find(id: &str) -> Option<&'static Operation> {
    OPERATIONS.iter().find(|operation| operation.id == id)
}

fn resolve<'a>(spec: &'a Value, pointer: &str) -> Option<&'a Value> {
    spec.pointer(pointer.strip_prefix('#')?)
}

/// Inlines every `$ref`, cutting a schema that contains itself at its second
/// appearance, and drops examples, which only cost the model tokens.
fn inline(spec: &Value, node: &Value, open: &mut Vec<String>) -> Value {
    match node {
        Value::Array(items) => Value::Array(items.iter().map(|i| inline(spec, i, open)).collect()),
        Value::Object(object) => {
            if let Some(Value::String(pointer)) = object.get("$ref") {
                if open.contains(pointer) {
                    let name = pointer.rsplit('/').next().unwrap_or(pointer);
                    return json!({ "description": format!("Recursive {name}") });
                }
                let Some(target) = resolve(spec, pointer) else {
                    return json!({});
                };
                open.push(pointer.clone());
                let value = inline(spec, target, open);
                open.pop();
                return value;
            }
            let mut out = Map::new();
            for (key, value) in object {
                if key == "example" || key == "examples" {
                    continue;
                }
                out.insert(key.clone(), inline(spec, value, open));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn text(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn read_parameter(spec: &Value, raw: &Value) -> Option<Parameter> {
    let parameter = inline(spec, raw, &mut Vec::new());
    let location = parameter.get("in")?.as_str()?;
    if location != "path" && location != "query" {
        return None;
    }
    let mut schema = parameter
        .get("schema")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let (Some(description), Value::Object(object)) = (parameter.get("description"), &mut schema)
    {
        object.insert("description".to_owned(), description.clone());
    }
    Some(Parameter {
        name: parameter.get("name")?.as_str()?.to_owned(),
        in_path: location == "path",
        required: parameter
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        schema,
    })
}

fn read_operations(spec: &Value) -> Vec<Operation> {
    let mut operations = Vec::new();
    let Some(paths) = spec.get("paths").and_then(Value::as_object) else {
        return operations;
    };
    for (path, item) in paths {
        let Some(item) = item.as_object() else {
            continue;
        };
        let shared = item.get("parameters").and_then(Value::as_array);
        for method in ["get", "put", "post", "patch", "delete"] {
            let Some(operation) = item.get(method) else {
                continue;
            };
            let id = text(operation.get("operationId"));
            let tag = operation
                .pointer("/tags/0")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if SKIPPED_OPERATIONS.contains(&id.as_str()) || SKIPPED_TAGS.contains(&tag.as_str()) {
                continue;
            }
            // An operation's own parameters replace path-level ones with the same name.
            let mut parameters: BTreeMap<String, Parameter> = BTreeMap::new();
            let own = operation.get("parameters").and_then(Value::as_array);
            for raw in shared
                .into_iter()
                .flatten()
                .chain(own.into_iter().flatten())
            {
                if let Some(parameter) = read_parameter(spec, raw) {
                    parameters.insert(parameter.name.clone(), parameter);
                }
            }
            let body = operation
                .get("requestBody")
                .map(|raw| inline(spec, raw, &mut Vec::new()))
                .map(
                    |body| match body.pointer("/content/application~1json/schema") {
                        Some(schema) => Body::Json {
                            schema: schema.clone(),
                            required: body
                                .get("required")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        },
                        None => Body::File,
                    },
                );
            operations.push(Operation {
                id,
                method: method.to_uppercase(),
                path: path.clone(),
                tag,
                summary: text(operation.get("summary")),
                description: text(operation.get("description")),
                parameters: parameters.into_values().collect(),
                body,
            });
        }
    }
    operations
}

impl Operation {
    /// One line for search results.
    pub fn summary_line(&self) -> String {
        let mut needed: Vec<&str> = self
            .parameters
            .iter()
            .filter(|p| p.required)
            .map(|p| p.name.as_str())
            .collect();
        if matches!(self.body, Some(Body::Json { required: true, .. })) {
            needed.push("body");
        }
        let needs = if needed.is_empty() {
            String::new()
        } else {
            format!(" Needs {}.", needed.join(", "))
        };
        format!(
            "{}: {} {} ({}). {}.{needs}",
            self.id, self.method, self.path, self.tag, self.summary
        )
    }

    /// The arguments callOperation takes for this operation: path and query
    /// parameters by name, plus `body`.
    pub fn input_schema(&self) -> Value {
        let mut properties = Map::new();
        let mut required = Vec::new();
        for parameter in &self.parameters {
            properties.insert(parameter.name.clone(), portable(&parameter.schema));
            if parameter.required {
                required.push(json!(parameter.name));
            }
        }
        if let Some(Body::Json {
            schema,
            required: body_required,
        }) = &self.body
        {
            properties.insert("body".to_owned(), portable(schema));
            if *body_required {
                required.push(json!("body"));
            }
        }
        let mut schema = json!({ "type": "object", "properties": properties });
        if !required.is_empty() {
            schema["required"] = Value::Array(required);
        }
        schema
    }
}

/// Rewrites OpenAPI 3.1's ways of saying "or null" (`type: [T, "null"]`,
/// `oneOf` with a null branch) as plain types, which every MCP client takes.
/// Leaving a value out means the same thing to the API.
fn portable(node: &Value) -> Value {
    match node {
        Value::Array(items) => Value::Array(items.iter().map(portable).collect()),
        Value::Object(object) => {
            let mut out = Map::new();
            for (key, value) in object {
                match (key.as_str(), value) {
                    ("format" | "readOnly" | "writeOnly", _) => {}
                    ("type", Value::Array(types)) => {
                        let kept: Vec<Value> = types
                            .iter()
                            .filter(|t| t.as_str() != Some("null"))
                            .cloned()
                            .collect();
                        out.insert(
                            key.clone(),
                            match kept.as_slice() {
                                [one] => one.clone(),
                                _ => Value::Array(kept),
                            },
                        );
                    }
                    ("oneOf" | "anyOf", Value::Array(variants)) => {
                        let kept: Vec<&Value> = variants
                            .iter()
                            .filter(|v| v.get("type").and_then(Value::as_str) != Some("null"))
                            .collect();
                        match kept.as_slice() {
                            [one] => {
                                if let Value::Object(inner) = portable(one) {
                                    out.extend(inner);
                                }
                            }
                            _ => {
                                out.insert(
                                    key.clone(),
                                    Value::Array(kept.into_iter().map(portable).collect()),
                                );
                            }
                        }
                    }
                    _ => {
                        out.insert(key.clone(), portable(value));
                    }
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Words in a question that say nothing about which operation answers it.
const FILLER_WORDS: &[&str] = &[
    "a", "all", "an", "and", "any", "are", "as", "at", "be", "by", "can", "do", "does", "for",
    "from", "get", "how", "i", "in", "is", "it", "me", "my", "of", "on", "or", "show", "that",
    "the", "this", "to", "was", "what", "which", "with", "you", "your",
];

/// What people call things, next to what the API calls them.
const OTHER_NAMES: &[(&str, &str)] = &[
    ("book", "publication"),
    ("comic", "publication"),
    ("volume", "publication"),
    ("people", "user"),
    ("person", "user"),
    ("error", "failure"),
    ("problem", "failure"),
    ("unread", "progres"),
    ("place", "progres"),
];

/// The words of a text, each without the ending that tells `book` from
/// `books`. Operation ids are split where their capitals are.
fn stems(text: &str) -> Vec<String> {
    let mut spaced = String::with_capacity(text.len() + 8);
    let mut previous_is_lower = false;
    for c in text.chars() {
        if c.is_ascii_uppercase() && previous_is_lower {
            spaced.push(' ');
        }
        previous_is_lower = c.is_ascii_lowercase();
        spaced.push(c.to_ascii_lowercase());
    }
    spaced
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| word.len() > 1)
        .map(|word| {
            let endings: &[&str] = if word.len() > 4 {
                &["ing", "ed", "es", "s"]
            } else {
                &["s"]
            };
            endings
                .iter()
                .find_map(|ending| word.strip_suffix(ending))
                .unwrap_or(word)
                .to_owned()
        })
        .collect()
}

/// Ranks operations by the query's words they mention, and keeps the best
/// 15. A word in the name counts most, and a word few operations mention
/// counts more than one most of them do. An empty query lists them all.
/// Keep it in step with `findOperations` in `mcp/src/tools.ts`.
pub fn search(query: &str, tag: Option<&str>) -> Vec<&'static Operation> {
    let mut words: Vec<String> = Vec::new();
    for word in stems(query) {
        if FILLER_WORDS.contains(&word.as_str()) {
            continue;
        }
        let other = OTHER_NAMES.iter().find(|(name, _)| *name == word);
        for word in [Some(word), other.map(|(_, name)| (*name).to_owned())]
            .into_iter()
            .flatten()
        {
            if !words.contains(&word) {
                words.push(word);
            }
        }
    }
    let candidates = OPERATIONS
        .iter()
        .filter(|o| tag.is_none_or(|t| o.tag.eq_ignore_ascii_case(t)));
    if words.is_empty() {
        return candidates.collect();
    }
    let texts: Vec<(&Operation, Vec<String>, Vec<String>)> = candidates
        .map(|o| {
            let name = stems(&format!("{} {}", o.id, o.summary));
            let rest = stems(&format!("{} {} {}", o.path, o.tag, o.description));
            (o, name, rest)
        })
        .collect();
    // A longer word with the same start is another form of it, but not when
    // much longer: `book` isn't `bookmark`.
    let mentions = |text: &[String], word: &str| {
        text.iter()
            .any(|other| other.starts_with(word) && other.len() - word.len() <= 3)
    };
    let mut scores = vec![0.0_f64; texts.len()];
    for word in &words {
        let found: Vec<(bool, bool)> = texts
            .iter()
            .map(|(_, name, rest)| (mentions(name, word), mentions(rest, word)))
            .collect();
        let count = found.iter().filter(|(name, rest)| *name || *rest).count();
        let weight = (1.0 + texts.len() as f64 / count.max(1) as f64).ln();
        for (score, (name, rest)) in scores.iter_mut().zip(found) {
            *score += weight * f64::from(u8::from(name) * 3 + u8::from(rest));
        }
    }
    let mut ranked: Vec<(f64, &Operation)> = scores
        .into_iter()
        .zip(texts.iter().map(|(operation, ..)| *operation))
        .filter(|(score, _)| *score > 0.0)
        .collect();
    ranked.sort_by(|(a, _), (b, _)| b.total_cmp(a));
    ranked.into_iter().take(15).map(|(_, o)| o).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every operation in the contract becomes something an assistant can
    /// call, with its parameters, and OPDS stays out.
    #[test]
    fn reads_the_contract() {
        let search = find("searchPublications").expect("searchPublications is offered");
        assert_eq!(
            (search.method.as_str(), search.path.as_str()),
            ("GET", "/api/v1/search")
        );
        assert!(search.parameters.iter().any(|p| p.name == "q"));
        let progress = find("saveProgress").unwrap();
        assert_eq!(
            progress.input_schema()["required"],
            json!(["publicationId", "body"])
        );
        assert!(OPERATIONS.iter().all(|o| o.tag != "OPDS"));
        assert!(OPERATIONS.len() > 70);
    }

    /// Questions in people's own words lead to the operation that answers
    /// them. The package's tests ask the same.
    #[test]
    fn finds_operations_by_what_people_ask() {
        for (query, expected) in [
            ("search books", "searchPublications"),
            ("upload a book", "uploadFile"),
            ("mark a book as read", "saveProgress"),
            ("what am I reading", "listContinueReading"),
            ("scan errors", "listScanFailures"),
            ("source chapters", "listRemoteChapters"),
            ("devices", "listSessions"),
        ] {
            let found = search(query, None);
            let best: Vec<&str> = found.iter().take(3).map(|o| o.id.as_str()).collect();
            assert!(best.contains(&expected), "{query}: {best:?}");
        }
    }
}

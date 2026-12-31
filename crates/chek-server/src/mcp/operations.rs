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

/// Ranks operations by how many of the query's words they mention, names
/// counting most, and keeps the best 15. An empty query lists them all.
pub fn search(query: &str, tag: Option<&str>) -> Vec<&'static Operation> {
    let words: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 1)
        .map(|w| {
            w.strip_suffix("es")
                .or_else(|| w.strip_suffix('s'))
                .unwrap_or(w)
                .to_owned()
        })
        .collect();
    let candidates = OPERATIONS
        .iter()
        .filter(|o| tag.is_none_or(|t| o.tag.eq_ignore_ascii_case(t)));
    if words.is_empty() {
        return candidates.collect();
    }
    let mut scored: Vec<(usize, &Operation)> = candidates
        .map(|operation| {
            let name = format!("{} {}", operation.id, operation.summary).to_lowercase();
            let rest = format!(
                "{} {} {}",
                operation.path, operation.tag, operation.description
            )
            .to_lowercase();
            let score = words
                .iter()
                .map(|w| {
                    usize::from(name.contains(w.as_str())) * 3
                        + usize::from(rest.contains(w.as_str()))
                })
                .sum();
            (score, operation)
        })
        .filter(|(score, _)| *score > 0)
        .collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().take(15).map(|(_, o)| o).collect()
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
}

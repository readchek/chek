//! Ready-made requests a client can offer the person, such as "What am I
//! reading?". The `@readchek/mcp` package offers the same ones from the
//! same file.

use std::sync::LazyLock;

use serde_json::{Value, json};

static PROMPTS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("prompts.json")).expect("prompts.json is valid JSON")
});

/// The value an argument takes when it's left out.
fn default_for(argument: &str) -> Option<&'static str> {
    (argument == "format").then_some("pdf")
}

/// The prompts as `prompts/list` returns them.
pub fn list() -> Value {
    PROMPTS
        .iter()
        .map(|prompt| {
            let mut listed = prompt.clone();
            if let Some(object) = listed.as_object_mut() {
                object.remove("text");
            }
            listed
        })
        .collect()
}

/// A prompt's message with its arguments filled in, as `prompts/get` returns it.
pub fn get(name: &str, arguments: Option<&Value>) -> Result<Value, String> {
    let Some(prompt) = PROMPTS.iter().find(|prompt| prompt["name"] == name) else {
        let names: Vec<&str> = PROMPTS.iter().filter_map(|p| p["name"].as_str()).collect();
        return Err(format!(
            "there's no prompt named {name}; the prompts are {}",
            names.join(", ")
        ));
    };
    let mut text = prompt["text"].as_str().unwrap_or_default().to_owned();
    for argument in prompt["arguments"].as_array().into_iter().flatten() {
        let key = argument["name"].as_str().unwrap_or_default();
        let given = arguments
            .and_then(|a| a.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let Some(value) = given.or(default_for(key)) else {
            return Err(format!(
                "the {name} prompt needs {key}: {}",
                argument["description"].as_str().unwrap_or_default()
            ));
        };
        if key == "format" && value != "pdf" && value != "cbz" {
            return Err("format must be pdf or cbz".to_owned());
        }
        text = text.replace(&format!("{{{{{key}}}}}"), value);
    }
    Ok(json!({
        "description": prompt["description"],
        "messages": [{ "role": "user", "content": { "type": "text", "text": text } }]
    }))
}

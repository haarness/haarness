//! Structured output as Claude's native JSON format takes it.
//!
//! `output_config.format` accepts a part of JSON Schema and answers the whole
//! request with a 400 over anything else: an object that does not close itself
//! with `additionalProperties: false`, a numeric bound, `maxItems`, `oneOf`,
//! and, after Claude 5.5, any keyword outside JSON Schema (`nullable`, `x-…`).
//! A schema written for a workflow, a plugin or another provider holds these as
//! a matter of course.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

/// Why Claude's answer ended when it could not meet the schema (after 5.5). It
/// comes with a complete response whose JSON is missing or unfinished.
pub(crate) const SCHEMA_NOT_MET: &str = "schema_enforcement_failed";

/// The most optional properties one schema may hold (Claude 5.5 and earlier).
const MOST_OPTIONAL: usize = 24;

/// The most properties that take one of several types (Claude 5.5 and earlier).
const MOST_UNIONS: usize = 16;

/// String formats Claude can hold an answer to.
const FORMATS: [&str; 10] = [
    "date-time",
    "time",
    "date",
    "duration",
    "email",
    "hostname",
    "uri",
    "ipv4",
    "ipv6",
    "uuid",
];

/// Limits Claude refuses in a schema. Claude reads them in the description
/// instead, and the runtime checks the answer against the caller's own schema.
const LIMITS: [&str; 12] = [
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minItems",
    "maxItems",
    "uniqueItems",
    "minProperties",
    "maxProperties",
    "pattern",
    "format",
];

/// Keywords that change what an answer may be in a way Claude's format cannot say.
const INEXPRESSIBLE: [&str; 15] = [
    "not",
    "if",
    "then",
    "else",
    "patternProperties",
    "propertyNames",
    "dependencies",
    "dependentRequired",
    "dependentSchemas",
    "contains",
    "prefixItems",
    "additionalItems",
    "unevaluatedProperties",
    "unevaluatedItems",
    "$dynamicRef",
];

/// `schema` as Claude's native structured output accepts it, or `None` when it
/// allows answers that format cannot write (a map with free keys, a recursive
/// type, a condition). The caller then asks for the answer as a tool call,
/// whose schema Claude reads without these limits.
///
/// An answer in the returned shape may still break a limit moved to a
/// description, so it is checked against `schema` itself, never this one.
pub(crate) fn claude_output_schema(schema: &Value) -> Option<Value> {
    let mut walk = Walk {
        definitions: ["$defs", "definitions"]
            .into_iter()
            .filter_map(|section| Some((section, schema.get(section)?.as_object()?)))
            .collect(),
        used: HashSet::new(),
        open: Vec::new(),
        done: Vec::new(),
        optional: 0,
        unions: 0,
    };
    let mut root = walk.node(schema)?;
    if walk.optional > MOST_OPTIONAL || walk.unions > MOST_UNIONS {
        return None;
    }
    for (section, name, definition) in walk.done {
        root.entry(section)
            .or_insert_with(|| json!({}))
            .as_object_mut()?
            .insert(name, Value::Object(definition));
    }
    Some(Value::Object(root))
}

/// The JSON an answer ends with. After Claude 5.5 an earlier part of the
/// answer can hold JSON it did not finish, and a gateway joins the parts.
pub(crate) fn last_json(text: &str) -> Option<Value> {
    let text = text.trim();
    serde_json::from_str(text).ok().or_else(|| {
        text.match_indices(['{', '['])
            .find_map(|(at, _)| serde_json::from_str(&text[at..]).ok())
    })
}

struct Walk<'a> {
    definitions: Vec<(&'static str, &'a Map<String, Value>)>,
    /// References already converted or being converted.
    used: HashSet<String>,
    /// References being converted: meeting one again is a recursive type.
    open: Vec<String>,
    done: Vec<(&'static str, String, Map<String, Value>)>,
    optional: usize,
    unions: usize,
}

impl Walk<'_> {
    fn node(&mut self, schema: &Value) -> Option<Map<String, Value>> {
        let schema = schema.as_object()?;
        if INEXPRESSIBLE.iter().any(|key| schema.contains_key(*key)) {
            return None;
        }
        let mut limits = Vec::new();
        let mut node = self.shape(schema, &mut limits)?;
        for key in ["title", "default"] {
            if let Some(value) = schema.get(key) {
                node.insert(key.into(), value.clone());
            }
        }
        let described = schema.get("description").and_then(Value::as_str);
        let description = match (described, limits.is_empty()) {
            (Some(text), true) => Some(text.to_owned()),
            (Some(text), false) => Some(format!("{text} ({})", limits.join(", "))),
            (None, false) => Some(limits.join(", ")),
            (None, true) => None,
        };
        if let Some(description) = description {
            node.insert("description".into(), json!(description));
        }
        // OpenAPI's way of allowing null.
        if schema.get("nullable") == Some(&Value::Bool(true)) {
            self.unions += 1;
            let mut either = Map::new();
            either.insert(
                "anyOf".into(),
                json!([Value::Object(node), {"type":"null"}]),
            );
            return Some(either);
        }
        Some(node)
    }

    /// The part of a node that says which values it takes.
    fn shape(
        &mut self,
        schema: &Map<String, Value>,
        limits: &mut Vec<String>,
    ) -> Option<Map<String, Value>> {
        let mut node = Map::new();
        if let Some(reference) = schema.get("$ref") {
            let reference = reference.as_str()?;
            self.definition(reference)?;
            node.insert("$ref".into(), json!(reference));
            return Some(node);
        }
        // A closed list of values already says its type, and Claude refuses a
        // list of types beside one.
        if let Some(value) = schema.get("const") {
            (!value.is_object() && !value.is_array()).then_some(())?;
            node.insert("const".into(), value.clone());
            return Some(node);
        }
        if let Some(values) = schema.get("enum") {
            let plain = |value: &Value| !value.is_object() && !value.is_array();
            values.as_array()?.iter().all(plain).then_some(())?;
            node.insert("enum".into(), values.clone());
            return Some(node);
        }
        let choices: Vec<&Value> = ["anyOf", "oneOf", "allOf"]
            .iter()
            .filter_map(|key| schema.get(*key))
            .collect();
        if let [choices] = choices[..] {
            // Beside a choice, a type or properties would narrow every branch.
            if schema.contains_key("type") || schema.contains_key("properties") {
                return None;
            }
            let choices = choices.as_array()?;
            if schema.contains_key("allOf") {
                let [only] = &choices[..] else { return None };
                return self.node(only);
            }
            self.unions += 1;
            let choices = choices
                .iter()
                .map(|choice| self.node(choice).map(Value::Object))
                .collect::<Option<Vec<_>>>()?;
            node.insert("anyOf".into(), json!(choices));
            return Some(node);
        }
        if !choices.is_empty() {
            return None;
        }
        let kinds: Vec<&str> = match schema.get("type") {
            Some(Value::String(kind)) => vec![kind],
            Some(Value::Array(kinds)) => {
                self.unions += 1;
                kinds.iter().map(Value::as_str).collect::<Option<_>>()?
            }
            None if schema.contains_key("properties") => vec!["object"],
            None if schema.contains_key("items") => vec!["array"],
            // Any value at all.
            _ => return None,
        };
        node.insert(
            "type".into(),
            schema.get("type").cloned().unwrap_or(json!(kinds[0])),
        );
        if kinds.contains(&"object") {
            self.object(schema, &mut node)?;
        }
        if kinds.contains(&"array")
            && let Some(items) = schema.get("items")
        {
            // An item of any kind stays one; Claude takes the empty schema here.
            let items = match items {
                Value::Bool(true) => Map::new(),
                Value::Object(items) if items.is_empty() => Map::new(),
                items => self.node(items)?,
            };
            node.insert("items".into(), Value::Object(items));
        }
        for key in LIMITS {
            let Some(value) = schema.get(key) else {
                continue;
            };
            if accepted(key, value) {
                node.insert(key.into(), value.clone());
            } else {
                limits.push(format!("{key}: {value}"));
            }
        }
        for key in ["minLength", "maxLength"] {
            if let Some(value) = schema.get(key) {
                node.insert(key.into(), value.clone());
            }
        }
        Some(node)
    }

    fn object(&mut self, schema: &Map<String, Value>, node: &mut Map<String, Value>) -> Option<()> {
        let empty = Map::new();
        let properties = match schema.get("properties") {
            Some(properties) => properties.as_object()?,
            None => &empty,
        };
        match schema.get("additionalProperties") {
            Some(Value::Bool(false)) => {}
            // Closed, an object that names its properties takes fewer answers,
            // all of them valid; one that names none could only be `{}`.
            None | Some(Value::Bool(true)) if !properties.is_empty() => {}
            _ => return None,
        }
        let required: Vec<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|names| names.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        // A required name the schema never describes could not be written.
        if required.iter().any(|name| !properties.contains_key(*name)) {
            return None;
        }
        self.optional += properties
            .keys()
            .filter(|name| !required.contains(&name.as_str()))
            .count();
        let mut converted = Map::new();
        for (name, property) in properties {
            converted.insert(name.clone(), Value::Object(self.node(property)?));
        }
        node.insert("properties".into(), Value::Object(converted));
        node.insert("required".into(), json!(required));
        node.insert("additionalProperties".into(), json!(false));
        Some(())
    }

    /// Convert the definition a reference names, once.
    fn definition(&mut self, reference: &str) -> Option<()> {
        if self.open.iter().any(|open| open == reference) {
            return None;
        }
        if self.used.contains(reference) {
            return Some(());
        }
        let (section, name) = reference.strip_prefix("#/")?.split_once('/')?;
        let (section, definitions) = *self
            .definitions
            .iter()
            .find(|(known, _)| *known == section)?;
        let name = name.replace("~1", "/").replace("~0", "~");
        let definition = definitions.get(&name)?;
        self.used.insert(reference.to_owned());
        self.open.push(reference.to_owned());
        let converted = self.node(definition)?;
        self.open.pop();
        self.done.push((section, name, converted));
        Some(())
    }
}

/// Whether Claude takes this limit as the schema writes it.
fn accepted(key: &str, value: &Value) -> bool {
    match key {
        "minItems" => value.as_u64().is_some_and(|least| least <= 1),
        "format" => value.as_str().is_some_and(|name| FORMATS.contains(&name)),
        // Lookarounds, backreferences and word boundaries are refused, and a
        // long repeat may be too large to compile.
        "pattern" => value.as_str().is_some_and(|pattern| {
            !pattern.contains("(?")
                && !pattern.contains('{')
                && pattern
                    .split('\\')
                    .skip(1)
                    .all(|rest| rest.starts_with(['d', 'w', 's', '.', '-', '/', '+', '*', '?']))
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn property(schema: Value) -> Option<Value> {
        let whole = json!({"type":"object","properties":{"a":schema},"required":["a"]});
        claude_output_schema(&whole).map(|whole| whole["properties"]["a"].clone())
    }

    #[test]
    fn an_object_is_closed_at_every_depth() {
        let schema = json!({
            "$schema":"http://json-schema.org/draft-07/schema#",
            "type":"object",
            "properties":{
                "files":{"type":"array","items":{
                    "type":"object",
                    "properties":{"path":{"type":"string"}},
                    "required":["path"],
                    "additionalProperties":true
                }}
            },
            "required":["files"]
        });
        assert_eq!(
            claude_output_schema(&schema).unwrap(),
            json!({
                "type":"object",
                "properties":{
                    "files":{"type":"array","items":{
                        "type":"object",
                        "properties":{"path":{"type":"string"}},
                        "required":["path"],
                        "additionalProperties":false
                    }}
                },
                "required":["files"],
                "additionalProperties":false
            })
        );
    }

    #[test]
    fn limits_claude_refuses_are_said_in_words() {
        assert_eq!(
            property(json!({"type":"integer","description":"Score","minimum":1,"maximum":9})),
            Some(json!({"type":"integer","description":"Score (minimum: 1, maximum: 9)"}))
        );
        assert_eq!(
            property(json!({"type":"array","items":{"type":"string"},"minItems":3})),
            Some(json!({"type":"array","items":{"type":"string"},"description":"minItems: 3"}))
        );
        assert_eq!(
            property(json!({"type":"string","pattern":"^(?=a)a+$"})),
            Some(json!({"type":"string","description":"pattern: \"^(?=a)a+$\""}))
        );
        // What Claude can hold an answer to stays.
        for kept in [
            json!({"type":"array","items":{"type":"string"},"minItems":1}),
            json!({"type":"string","pattern":"^[a-z]+$"}),
            json!({"type":"string","format":"date-time"}),
            json!({"type":"string","minLength":2,"maxLength":9}),
        ] {
            assert_eq!(property(kept.clone()), Some(kept));
        }
    }

    #[test]
    fn other_dialects_become_json_schema() {
        assert_eq!(
            property(json!({"type":"string","nullable":true,"x-order":1})),
            Some(json!({"anyOf":[{"type":"string"},{"type":"null"}]}))
        );
        assert_eq!(
            property(json!({"oneOf":[{"type":"string"},{"type":"integer"}],"description":"Id"})),
            Some(json!({"anyOf":[{"type":"string"},{"type":"integer"}],"description":"Id"}))
        );
        // Claude refuses a list of types beside the values.
        assert_eq!(
            property(json!({"type":["string","null"],"enum":["x",null]})),
            Some(json!({"enum":["x",null]}))
        );
    }

    #[test]
    fn definitions_go_along_and_a_recursive_one_does_not() {
        let schema = json!({
            "type":"object",
            "properties":{"one":{"$ref":"#/$defs/item"},"two":{"$ref":"#/$defs/item"}},
            "required":["one","two"],
            "$defs":{
                "item":{"type":"object","properties":{"n":{"type":"integer"}},"required":["n"]},
                "unused":{"not":{}}
            }
        });
        let converted = claude_output_schema(&schema).unwrap();
        assert_eq!(
            converted["$defs"],
            json!({"item":{"type":"object","properties":{"n":{"type":"integer"}},
                           "required":["n"],"additionalProperties":false}})
        );
        let tree = json!({
            "type":"object",
            "properties":{"root":{"$ref":"#/$defs/node"}},
            "required":["root"],
            "$defs":{"node":{"type":"object","properties":{
                "children":{"type":"array","items":{"$ref":"#/$defs/node"}}
            }}}
        });
        assert_eq!(claude_output_schema(&tree), None);
    }

    #[test]
    fn what_the_format_cannot_say_is_left_to_a_tool_call() {
        for schema in [
            json!({"type":"object","additionalProperties":{"type":"string"}}),
            json!({"type":"object"}),
            json!({"description":"anything"}),
            json!({"type":"string","not":{"const":"x"}}),
            json!({"type":"object","properties":{"b":{"type":"string"}},"required":["c"]}),
            json!({"type":"object","properties":{"b":{"type":"string"}},
                   "oneOf":[{"required":["b"]},{"required":["c"]}]}),
            json!({"$ref":"https://example.com/schema.json"}),
            json!({"enum":[{"a":1}]}),
        ] {
            assert_eq!(property(schema.clone()), None, "{schema}");
        }
        let many: Map<String, Value> = (0..30)
            .map(|at| (format!("p{at}"), json!({"type":"string"})))
            .collect();
        assert_eq!(
            claude_output_schema(&json!({"type":"object","properties":many})),
            None
        );
    }

    #[test]
    fn the_last_json_of_an_answer_is_read() {
        assert_eq!(last_json(r#"{"n":1}"#), Some(json!({"n":1})));
        assert_eq!(last_json(r#"{"n":{"n":2}"#), Some(json!({"n":2})));
        assert_eq!(last_json(r#"{"n":"#), None);
        assert_eq!(last_json("done"), None);
    }
}

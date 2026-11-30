//! A strict validator for the JSON Schema subset the tool schemas use: `type` (`object`,
//! `string`, `integer`, `number`, `boolean`, `array`), `properties`, `required`,
//! `additionalProperties: false`, `enum`, `minimum` / `maximum`, `minLength` / `maxLength`,
//! `items`, `minItems` / `maxItems`. No type coercion: `"25"` is not an integer.

use serde_json::Value;

/// Check `v` against `schema`. The error names the argument (`minutes: must be at most 600`).
pub fn validate(schema: &Value, v: &Value) -> Result<(), String> {
    check(schema, v, "")
}

fn at(path: &str) -> String {
    if path.is_empty() {
        "arguments".into()
    } else {
        path.to_owned()
    }
}

fn type_ok(t: &str, v: &Value) -> bool {
    match t {
        "object" => v.is_object(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "array" => v.is_array(),
        "number" => v.is_number(),
        "integer" => v.as_i64().is_some() || v.as_u64().is_some() || v.as_f64().is_some_and(|f| f.fract() == 0.0 && f.abs() < 9.0e15),
        "null" => v.is_null(),
        _ => false,
    }
}

fn check(schema: &Value, v: &Value, path: &str) -> Result<(), String> {
    if let Some(t) = schema.get("type").and_then(Value::as_str) {
        if !type_ok(t, v) {
            let article = if matches!(t, "object" | "integer" | "array") { "an" } else { "a" };
            return Err(format!("{}: must be {article} {t}", at(path)));
        }
    }
    if let Some(list) = schema.get("enum").and_then(Value::as_array) {
        if !list.contains(v) {
            let opts: Vec<String> = list.iter().map(|x| x.to_string()).collect();
            return Err(format!("{}: must be one of {}", at(path), opts.join(", ")));
        }
    }
    if let Some(n) = v.as_f64() {
        if let Some(min) = schema.get("minimum").and_then(Value::as_f64) {
            if n < min {
                return Err(format!("{}: must be at least {min}", at(path)));
            }
        }
        if let Some(max) = schema.get("maximum").and_then(Value::as_f64) {
            if n > max {
                return Err(format!("{}: must be at most {max}", at(path)));
            }
        }
    }
    if let Some(s) = v.as_str() {
        let len = s.chars().count() as u64;
        if let Some(min) = schema.get("minLength").and_then(Value::as_u64) {
            if len < min {
                return Err(if min == 1 { format!("{}: must not be empty", at(path)) } else { format!("{}: must be at least {min} characters", at(path)) });
            }
        }
        if let Some(max) = schema.get("maxLength").and_then(Value::as_u64) {
            if len > max {
                return Err(format!("{}: must be at most {max} characters", at(path)));
            }
        }
    }
    if let Some(items) = v.as_array() {
        if let Some(min) = schema.get("minItems").and_then(Value::as_u64) {
            if (items.len() as u64) < min {
                return Err(format!("{}: needs at least {min} items", at(path)));
            }
        }
        if let Some(max) = schema.get("maxItems").and_then(Value::as_u64) {
            if items.len() as u64 > max {
                return Err(format!("{}: at most {max} items", at(path)));
            }
        }
        if let Some(item_schema) = schema.get("items") {
            for (i, it) in items.iter().enumerate() {
                check(item_schema, it, &format!("{}[{i}]", at(path)))?;
            }
        }
    }
    if let Some(obj) = v.as_object() {
        let props = schema.get("properties").and_then(Value::as_object);
        if let Some(req) = schema.get("required").and_then(Value::as_array) {
            for r in req.iter().filter_map(Value::as_str) {
                if !obj.contains_key(r) {
                    return Err(format!("missing argument: {}", join(path, r)));
                }
            }
        }
        let closed = schema.get("additionalProperties") == Some(&Value::Bool(false));
        for (k, val) in obj {
            match props.and_then(|p| p.get(k)) {
                Some(s) => check(s, val, &join(path, k))?,
                None if closed => return Err(format!("unknown argument: {}", join(path, k))),
                None => {}
            }
        }
    }
    Ok(())
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "minutes": {"type": "integer", "minimum": 1, "maximum": 600},
                "label": {"type": "string", "maxLength": 5},
                "mode": {"type": "string", "enum": ["area", "screen"]},
                "on": {"type": "boolean"},
                "cats": {"type": "array", "items": {"type": "string", "minLength": 1}, "maxItems": 2}
            },
            "required": ["minutes"],
            "additionalProperties": false
        })
    }

    #[test]
    fn accepts_valid() {
        validate(&schema(), &json!({"minutes": 25})).unwrap();
        validate(&schema(), &json!({"minutes": 25.0, "label": "tea", "mode": "screen", "on": true, "cats": ["a"]})).unwrap();
    }

    #[test]
    fn rejects_invalid() {
        let s = schema();
        assert_eq!(validate(&s, &json!({})).unwrap_err(), "missing argument: minutes");
        assert_eq!(validate(&s, &json!({"minutes": "25"})).unwrap_err(), "minutes: must be an integer");
        assert_eq!(validate(&s, &json!({"minutes": 2.5})).unwrap_err(), "minutes: must be an integer");
        assert_eq!(validate(&s, &json!({"minutes": 0})).unwrap_err(), "minutes: must be at least 1");
        assert_eq!(validate(&s, &json!({"minutes": 601})).unwrap_err(), "minutes: must be at most 600");
        assert_eq!(validate(&s, &json!({"minutes": 1, "label": "toolong"})).unwrap_err(), "label: must be at most 5 characters");
        assert!(validate(&s, &json!({"minutes": 1, "mode": "window"})).unwrap_err().starts_with("mode: must be one of"));
        assert_eq!(validate(&s, &json!({"minutes": 1, "x": 1})).unwrap_err(), "unknown argument: x");
        assert_eq!(validate(&s, &json!({"minutes": 1, "on": "yes"})).unwrap_err(), "on: must be a boolean");
        assert_eq!(validate(&s, &json!({"minutes": 1, "cats": ["a", "b", "c"]})).unwrap_err(), "cats: at most 2 items");
        assert_eq!(validate(&s, &json!({"minutes": 1, "cats": [""]})).unwrap_err(), "cats[0]: must not be empty");
        assert_eq!(validate(&s, &json!([1])).unwrap_err(), "arguments: must be an object");
        assert_eq!(validate(&s, &Value::Null).unwrap_err(), "arguments: must be an object");
    }
}

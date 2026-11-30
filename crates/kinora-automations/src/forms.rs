//! Editor fields generated from a tool's `input_schema` (string / number / integer / boolean /
//! enum / list of enum values; anything else is edited as JSON).

use serde_json::Value;

/// What kind of input a field gets.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// One line of text.
    Text {
        /// Shortest.
        min: usize,
        /// Longest.
        max: Option<usize>,
    },
    /// Whole number.
    Int {
        /// Smallest.
        min: Option<i64>,
        /// Largest.
        max: Option<i64>,
    },
    /// Number.
    Num {
        /// Smallest.
        min: Option<f64>,
        /// Largest.
        max: Option<f64>,
    },
    /// On / off.
    Bool,
    /// One of these.
    Enum(Vec<String>),
    /// Any of these (an array of enum strings).
    Multi(Vec<String>),
    /// A JSON value (true, 5, "text").
    Json,
}

/// One argument field.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    /// Argument name.
    pub name: String,
    /// Input kind.
    pub kind: Kind,
    /// Must be given.
    pub required: bool,
    /// Schema description (English).
    pub description: String,
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

/// The fields of an object schema, required ones first.
pub fn fields(schema: &Value) -> Vec<Field> {
    let required = strings(&schema["required"]);
    let Some(props) = schema["properties"].as_object() else { return Vec::new() };
    let mut out: Vec<Field> = props
        .iter()
        .map(|(name, p)| {
            let kind = if p.get("enum").is_some() {
                Kind::Enum(strings(&p["enum"]))
            } else {
                match p["type"].as_str() {
                    Some("string") => Kind::Text { min: p["minLength"].as_u64().unwrap_or(0) as usize, max: p["maxLength"].as_u64().map(|m| m as usize) },
                    Some("integer") => Kind::Int { min: p["minimum"].as_i64(), max: p["maximum"].as_i64() },
                    Some("number") => Kind::Num { min: p["minimum"].as_f64(), max: p["maximum"].as_f64() },
                    Some("boolean") => Kind::Bool,
                    Some("array") if p["items"].get("enum").is_some() => Kind::Multi(strings(&p["items"]["enum"])),
                    _ => Kind::Json,
                }
            };
            Field { name: name.clone(), kind, required: required.contains(name), description: p["description"].as_str().unwrap_or("").to_owned() }
        })
        .collect();
    out.sort_by_key(|f| (!f.required, required.iter().position(|r| *r == f.name).unwrap_or(usize::MAX)));
    out
}

/// The text shown in a text-like field for a value (`""` when absent).
pub fn to_text(f: &Field, v: Option<&Value>) -> String {
    match (v, &f.kind) {
        (None | Some(Value::Null), _) => String::new(),
        (Some(Value::String(s)), Kind::Text { .. } | Kind::Enum(_)) => s.clone(),
        (Some(v), Kind::Json) => v.to_string(),
        (Some(Value::String(s)), _) => s.clone(),
        (Some(v), _) => v.to_string(),
    }
}

/// Parse a text field. `Ok(None)` = leave the argument out (empty optional field).
pub fn parse(f: &Field, text: &str) -> Result<Option<Value>, String> {
    let t = text.trim();
    if t.is_empty() {
        return if f.required && !matches!(f.kind, Kind::Text { min: 0, .. }) { Err(format!("{}: required", f.name)) } else if f.required { Ok(Some(Value::String(String::new()))) } else { Ok(None) };
    }
    match &f.kind {
        Kind::Text { max, .. } => {
            let s = text.trim().to_owned();
            if let Some(m) = max {
                if s.chars().count() > *m {
                    return Err(format!("{}: at most {m} characters", f.name));
                }
            }
            Ok(Some(Value::String(s)))
        }
        Kind::Int { min, max } => {
            let n: i64 = t.parse().map_err(|_| format!("{}: a whole number", f.name))?;
            if min.is_some_and(|m| n < m) || max.is_some_and(|m| n > m) {
                return Err(format!("{}: {} … {}", f.name, min.map(|m| m.to_string()).unwrap_or_default(), max.map(|m| m.to_string()).unwrap_or_default()));
            }
            Ok(Some(Value::from(n)))
        }
        Kind::Num { min, max } => {
            let n: f64 = t.replace(',', ".").parse().map_err(|_| format!("{}: a number", f.name))?;
            if !n.is_finite() || min.is_some_and(|m| n < m) || max.is_some_and(|m| n > m) {
                return Err(format!("{}: out of range", f.name));
            }
            Ok(serde_json::Number::from_f64(n).map(Value::Number))
        }
        Kind::Enum(list) => {
            if list.iter().any(|x| x == t) {
                Ok(Some(Value::String(t.to_owned())))
            } else {
                Err(format!("{}: one of {}", f.name, list.join(", ")))
            }
        }
        Kind::Bool => match t {
            "true" => Ok(Some(Value::Bool(true))),
            "false" => Ok(Some(Value::Bool(false))),
            _ => Err(format!("{}: true or false", f.name)),
        },
        Kind::Multi(_) | Kind::Json => Ok(Some(serde_json::from_str(t).unwrap_or_else(|_| Value::String(t.to_owned())))),
    }
}

/// Does this field take a text input (the others are chips / switches)?
pub fn is_text(f: &Field) -> bool {
    matches!(f.kind, Kind::Text { .. } | Kind::Int { .. } | Kind::Num { .. } | Kind::Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fields_from_agent_schemas() {
        let s = kinora_agent::tool("add_alarm").unwrap().input_schema;
        let f = fields(&s);
        assert_eq!(f[0].name, "time");
        assert!(f[0].required && matches!(f[0].kind, Kind::Text { min: 4, max: Some(5) }));
        let repeat = f.iter().find(|x| x.name == "repeat").unwrap();
        assert_eq!(repeat.kind, Kind::Enum(vec!["once".into(), "daily".into(), "weekdays".into(), "weekends".into()]));
        let focus = fields(&kinora_agent::tool("start_focus").unwrap().input_schema);
        assert!(focus.iter().any(|x| x.name == "block_sites" && x.kind == Kind::Bool));
        assert!(focus.iter().any(|x| x.name == "minutes" && x.kind == Kind::Int { min: Some(1), max: Some(180) }));
        let scan = fields(&kinora_agent::tool("scan_cleaner").unwrap().input_schema);
        assert!(matches!(&scan[0].kind, Kind::Multi(v) if v.contains(&"temp".to_string())));
        let set = fields(&kinora_agent::tool("set_setting").unwrap().input_schema);
        assert!(set.iter().any(|x| x.name == "value" && x.kind == Kind::Json));
        assert!(fields(&json!({"type": "object"})).is_empty());
    }

    #[test]
    fn parsing() {
        let int = Field { name: "minutes".into(), kind: Kind::Int { min: Some(1), max: Some(180) }, required: false, description: String::new() };
        assert_eq!(parse(&int, " 25 ").unwrap(), Some(json!(25)));
        assert_eq!(parse(&int, "").unwrap(), None);
        assert!(parse(&int, "0").is_err() && parse(&int, "x").is_err());
        let txt = Field { name: "title".into(), kind: Kind::Text { min: 1, max: Some(5) }, required: true, description: String::new() };
        assert!(parse(&txt, "").is_err());
        assert!(parse(&txt, "toolong").is_err());
        assert_eq!(parse(&txt, "hey").unwrap(), Some(json!("hey")));
        let js = Field { name: "value".into(), kind: Kind::Json, required: true, description: String::new() };
        assert_eq!(parse(&js, "false").unwrap(), Some(json!(false)));
        assert_eq!(parse(&js, "12").unwrap(), Some(json!(12)));
        assert_eq!(parse(&js, "ar.alafasy").unwrap(), Some(json!("ar.alafasy")));
        assert_eq!(to_text(&js, Some(&json!(false))), "false");
        assert_eq!(to_text(&txt, Some(&json!("a"))), "a");
        assert_eq!(to_text(&int, Some(&json!(5))), "5");
        assert_eq!(to_text(&int, None), "");
        let num = Field { name: "n".into(), kind: Kind::Num { min: Some(1.0), max: Some(10.0) }, required: false, description: String::new() };
        assert_eq!(parse(&num, "2,5").unwrap(), Some(json!(2.5)));
    }
}

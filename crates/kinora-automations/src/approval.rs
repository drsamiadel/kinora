//! "Allowed without asking": an explicit approval bound to the exact tool + arguments.
//!
//! The hash is SHA-256 over `"<tool>\n<canonical JSON of args>"` (object keys sorted, no
//! spaces), so any change of the tool or an argument — even reordering-free edits like a new
//! path — gives a different hash and the stored approval no longer applies. Arguments holding
//! a placeholder (`{{file}}`, …) can never be pre-approved: their real values are only known
//! at run time, so those actions always ask.

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::model::{Action, Approval};

/// Canonical JSON: object keys sorted, no whitespace.
pub fn canonical(v: &Value) -> String {
    let mut out = String::new();
    write(v, &mut out);
    out
}

fn write(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String((*k).clone()).to_string());
                out.push(':');
                write(&m[k.as_str()], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// `null` arguments mean "none".
fn norm(args: &Value) -> Value {
    if args.is_null() {
        Value::Object(Default::default())
    } else {
        args.clone()
    }
}

/// Lower-case hex SHA-256 of a call.
pub fn hash(tool: &str, args: &Value) -> String {
    let mut h = Sha256::new();
    h.update(tool.as_bytes());
    h.update(b"\n");
    h.update(canonical(&norm(args)).as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The first 12 hex digits (shown in the UI).
pub fn short(hash: &str) -> &str {
    &hash[..hash.len().min(12)]
}

/// Placeholders the runner fills in.
pub const PLACEHOLDERS: [&str; 3] = ["{{file}}", "{{app}}", "{{previous}}"];

/// Does any string in `v` hold a placeholder?
pub fn has_placeholder(v: &Value) -> bool {
    match v {
        Value::String(s) => PLACEHOLDERS.iter().any(|p| s.contains(p)),
        Value::Array(a) => a.iter().any(has_placeholder),
        Value::Object(m) => m.values().any(has_placeholder),
        _ => false,
    }
}

/// Can this action be pre-approved at all?
pub fn approvable(a: &Action) -> bool {
    !has_placeholder(&a.args)
}

/// The approval for the action as it is now (`None` when it cannot be pre-approved).
pub fn approve(a: &Action, now: i64) -> Option<Approval> {
    approvable(a).then(|| Approval { hash: hash(&a.tool, &a.args), at: now })
}

/// Is the stored approval still valid for exactly this tool + arguments?
pub fn is_valid(a: &Action) -> bool {
    match &a.approval {
        Some(ap) => approvable(a) && ap.hash == hash(&a.tool, &a.args),
        None => false,
    }
}

/// Drop approvals that no longer match their action (after an edit). Returns how many.
pub fn reset_stale(actions: &mut [Action]) -> usize {
    let mut n = 0;
    for a in actions {
        if a.approval.is_some() && !is_valid(a) {
            a.approval = None;
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_is_order_free() {
        let a: Value = serde_json::from_str(r#"{"b": 1, "a": {"y": [1, "x"], "x": null}}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"a":{"x":null,"y":[1,"x"]},"b":1}"#).unwrap();
        assert_eq!(canonical(&a), r#"{"a":{"x":null,"y":[1,"x"]},"b":1}"#);
        assert_eq!(canonical(&a), canonical(&b));
        assert_eq!(hash("t", &a), hash("t", &b));
        assert_eq!(canonical(&json!({"k": "a\"b"})), r#"{"k":"a\"b"}"#);
        assert_eq!(hash("x", &Value::Null), hash("x", &json!({})));
        assert_eq!(hash("t", &a).len(), 64);
        assert_eq!(short(&hash("t", &a)).len(), 12);
    }

    #[test]
    fn approval_follows_the_exact_call() {
        let mut a = Action::new("kill_process", json!({"name": "chrome.exe"}));
        assert!(!is_valid(&a));
        a.approval = approve(&a, 10);
        assert!(is_valid(&a));
        // a different argument → no longer approved
        let mut changed = a.clone();
        changed.args = json!({"name": "firefox.exe"});
        assert!(!is_valid(&changed));
        // a different tool with the same arguments → not approved
        let mut other = a.clone();
        other.tool = "delete_file".into();
        assert!(!is_valid(&other));
        // an extra argument → not approved
        let mut extra = a.clone();
        extra.args["pid"] = json!(4);
        assert!(!is_valid(&extra));
        let mut list = vec![a.clone(), changed, extra];
        assert_eq!(reset_stale(&mut list), 2);
        assert!(list[0].approval.is_some() && list[1].approval.is_none() && list[2].approval.is_none());
        // a forged hash is not valid
        let mut forged = a.clone();
        forged.approval = Some(Approval { hash: "0".repeat(64), at: 1 });
        assert!(!is_valid(&forged));
    }

    #[test]
    fn placeholders_cannot_be_preapproved() {
        let mut a = Action::new("extract_archive", json!({"path": "{{file}}"}));
        assert!(!approvable(&a));
        assert!(approve(&a, 1).is_none());
        a.approval = Some(Approval { hash: hash(&a.tool, &a.args), at: 1 });
        assert!(!is_valid(&a));
        assert!(has_placeholder(&json!({"x": ["a", "{{previous}}"]})));
        assert!(!has_placeholder(&json!({"x": "{{other}}"})));
    }
}

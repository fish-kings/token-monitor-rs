//! RFC 6902 add/remove/replace patches over JSON values — upstream
//! `src/shared/hubDelta.js` (`statsPatch`, `applyStatsPatch`).

use serde_json::{Value, json};

fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// `statsPatch`: arrays of unchanged length compare by index; structural
/// array edits replace the whole array. Session/project maps compare rows
/// atomically.
pub fn stats_patch(previous: &Value, next: &Value) -> Vec<Value> {
    let mut patch = Vec::new();
    visit(previous, next, String::new(), &mut patch);
    patch
}

fn visit(before: &Value, after: &Value, path: String, patch: &mut Vec<Value>) {
    match (before, after) {
        (Value::Array(b), Value::Array(a)) => {
            if b.len() != a.len() {
                patch.push(json!({"op": "replace", "path": path, "value": after}));
                return;
            }
            for (i, (bv, av)) in b.iter().zip(a).enumerate() {
                visit(bv, av, format!("{path}/{i}"), patch);
            }
        }
        (Value::Object(b), Value::Object(a)) => {
            for key in b.keys() {
                if !a.contains_key(key) {
                    patch.push(json!({"op": "remove", "path": format!("{path}/{}", escape(key))}));
                }
            }
            let rows = path.ends_with("/sessions") || path.ends_with("/projects");
            for (key, value) in a {
                let child = format!("{path}/{}", escape(key));
                match b.get(key) {
                    None => patch.push(json!({"op": "add", "path": child, "value": value})),
                    Some(old) if rows => {
                        if old != value {
                            patch.push(json!({"op": "replace", "path": child, "value": value}));
                        }
                    }
                    Some(old) => visit(old, value, child, patch),
                }
            }
        }
        _ => {
            if before != after {
                patch.push(json!({"op": "replace", "path": path, "value": after}));
            }
        }
    }
}

/// `applyStatsPatch`: fails atomically on any malformed operation.
pub fn apply_stats_patch(stats: &Value, patch: &Value) -> Result<Value, &'static str> {
    let ops = patch.as_array().ok_or("invalid_stats_patch")?;
    let mut result = stats.clone();
    for entry in ops {
        let entry = entry.as_object().ok_or("invalid_stats_patch")?;
        let op = entry.get("op").and_then(Value::as_str).unwrap_or("");
        let path = entry.get("path").and_then(Value::as_str).ok_or("invalid_stats_patch")?;
        if !matches!(op, "add" | "remove" | "replace") || (op != "remove" && !entry.contains_key("value")) {
            return Err("invalid_stats_patch");
        }
        let value = entry.get("value").cloned().unwrap_or(Value::Null);
        if path.is_empty() {
            if op == "remove" {
                return Err("invalid_stats_patch_root");
            }
            result = value;
            continue;
        }
        if !path.starts_with('/') || invalid_escape(path) {
            return Err("invalid_stats_pointer");
        }
        let keys: Vec<String> = path[1..].split('/').map(|k| k.replace("~1", "/").replace("~0", "~")).collect();
        let (last, parents) = keys.split_last().ok_or("invalid_stats_pointer")?;
        let mut parent = &mut result;
        for key in parents {
            parent = match parent {
                Value::Object(map) => map.get_mut(key).ok_or("missing_stats_patch_parent")?,
                Value::Array(items) => {
                    let index = array_index(key, items.len()).ok_or("missing_stats_patch_parent")?;
                    items.get_mut(index).ok_or("missing_stats_patch_parent")?
                }
                _ => return Err("invalid_stats_patch_parent"),
            };
            if !parent.is_object() && !parent.is_array() {
                return Err("invalid_stats_patch_parent");
            }
        }
        match parent {
            Value::Array(items) => {
                let index = if last == "-" { Some(items.len()) } else { array_index(last, usize::MAX) };
                let index = index.ok_or("invalid_stats_patch_index")?;
                if index > items.len() || (op != "add" && index == items.len()) {
                    return Err("invalid_stats_patch_index");
                }
                match op {
                    "add" => items.insert(index, value),
                    "remove" => {
                        items.remove(index);
                    }
                    _ => items[index] = value,
                }
            }
            Value::Object(map) => {
                if op != "add" && !map.contains_key(last) {
                    return Err("missing_stats_patch_target");
                }
                if op == "remove" {
                    map.shift_remove(last);
                } else {
                    map.insert(last.clone(), value);
                }
            }
            _ => return Err("invalid_stats_patch_parent"),
        }
    }
    Ok(result)
}

fn invalid_escape(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.iter().enumerate().any(|(i, b)| *b == b'~' && !matches!(bytes.get(i + 1), Some(b'0' | b'1')))
}

fn array_index(key: &str, _len: usize) -> Option<usize> {
    let valid = key == "0" || (!key.is_empty() && !key.starts_with('0') && key.bytes().all(|b| b.is_ascii_digit()));
    if valid { key.parse().ok() } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_round_trips_nulls_removals_and_rows() {
        let before = json!({"a": 1, "b": {"c": [1, 2]}, "periods": {"today": {"sessions": {"x": {"t": 1}}}}, "gone": true});
        let after = json!({"a": null, "b": {"c": [1, 3]}, "periods": {"today": {"sessions": {"x": {"t": 2}, "y/~": {}}}}});
        let patch = stats_patch(&before, &after);
        assert!(patch.iter().any(|op| op["path"] == "/periods/today/sessions/y~1~0"));
        assert!(patch.iter().any(|op| op["path"] == "/periods/today/sessions/x" && op["op"] == "replace"));
        assert_eq!(apply_stats_patch(&before, &Value::Array(patch)).unwrap(), after);
    }

    #[test]
    fn malformed_patches_fail() {
        let base = json!({"a": {}});
        assert!(apply_stats_patch(&base, &json!([{"op": "move", "path": "/a"}])).is_err());
        assert!(apply_stats_patch(&base, &json!([{"op": "replace", "path": "/b", "value": 1}])).is_err());
        assert!(apply_stats_patch(&base, &json!([{"op": "add", "path": "/a/~2", "value": 1}])).is_err());
        assert!(apply_stats_patch(&base, &json!([{"op": "remove", "path": ""}])).is_err());
    }
}

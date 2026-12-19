//! Secret wrappers: values that never print themselves.

use std::fmt;

use serde_json::Value;
use zeroize::Zeroizing;

/// A secret string (API key, cookie header, token). `Debug` prints
/// `Secret(<redacted>)`; there is no `Display`. The buffer is zeroed on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Secret(Zeroizing::new(value.into()))
    }

    /// The raw value, for the one place that sends it to its provider.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// A log-safe description: never any character of the value.
    pub fn masked(&self) -> String {
        if self.0.is_empty() { "<empty>".into() } else { format!("<redacted:{} chars>", self.0.chars().count()) }
    }

    /// The trimmed value, or `None` when nothing is left.
    pub fn trimmed(&self) -> Option<Secret> {
        let t = self.0.trim();
        (!t.is_empty()).then(|| Secret::new(t))
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Secret::new(value)
    }
}

impl From<&str> for Secret {
    fn from(value: &str) -> Self {
        Secret::new(value)
    }
}

/// A secret JSON document (an OAuth credential object, a profile map).
/// `Debug` never prints the value.
#[derive(Clone, PartialEq)]
pub struct SecretJson(Value);

impl SecretJson {
    pub fn new(value: Value) -> Self {
        SecretJson(value)
    }

    pub fn expose(&self) -> &Value {
        &self.0
    }

    pub fn into_inner(self) -> Value {
        self.0
    }

    /// A string field of an object, as a [`Secret`].
    pub fn str_field(&self, key: &str) -> Option<Secret> {
        self.0.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(Secret::new)
    }
}

impl fmt::Debug for SecretJson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretJson(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_prints_the_value() {
        let s = Secret::new("sk-very-secret");
        assert_eq!(format!("{s:?}"), "Secret(<redacted>)");
        assert!(!s.masked().contains("sk-"));
        assert_eq!(s.expose(), "sk-very-secret");
        let j = SecretJson::new(serde_json::json!({ "accessToken": "abc" }));
        assert_eq!(format!("{j:?}"), "SecretJson(<redacted>)");
        assert_eq!(format!("{:?}", Some(&s)), "Some(Secret(<redacted>))");
        assert_eq!(j.str_field("accessToken").unwrap().expose(), "abc");
    }
}

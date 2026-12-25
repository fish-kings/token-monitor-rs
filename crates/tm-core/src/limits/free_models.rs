//! Free models as a provider's reading (this app's own addition, not
//! upstream's): "OpenCode Free" reads OpenCode's public model list instead
//! of an account, so its row carries models and never a quota window.
//!
//! [`parse_free_models`] picks the free ones out of `GET
//! https://opencode.ai/zen/v1/models`; [`FreeModel`] is what a
//! [`LimitProvider`](super::LimitProvider) keeps of each.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::util::text;

/// The model type every surface leaves unsaid.
pub const CHAT: &str = "chat";
/// Bounds on what one reading keeps.
const MAX_MODELS: usize = 200;
const MAX_NAME: usize = 120;
const MAX_DESCRIPTION: usize = 400;

/// One model that costs nothing.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreeModel {
    /// The id requests use (`deepseek-v4.1-flash-free`).
    pub id: String,
    /// The display name, without a trailing "Free".
    pub name: String,
    /// `chat`, `decision`, …
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// `YYYY-MM-DD`, or empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub released: String,
    /// Context window, in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
    /// Output limit, in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
}

impl FreeModel {
    pub fn is_chat(&self) -> bool {
        self.kind == CHAT
    }
}

/// The answer was not a model list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotAModelList;

/// The free models of a `/zen/v1/models` answer: chat models first, then the
/// newest release first. An answer with no models, or with no price on any
/// of them, is not a list this can read.
pub fn parse_free_models(answer: &Value) -> Result<Vec<FreeModel>, NotAModelList> {
    let list = answer.get("data").or_else(|| answer.get("models")).unwrap_or(answer).as_array().ok_or(NotAModelList)?;
    let models: Vec<&Value> = list.iter().filter(|m| !text(m.get("id")).is_empty()).collect();
    if !models.iter().any(|m| price_of(m).is_some()) {
        return Err(NotAModelList);
    }
    let free = models.into_iter().filter(|m| price_of(m) == Some(Price::Zero)).filter_map(model_from_list);
    Ok(ordered(free))
}

/// The stored form (`freeModels` on a provider row); `None` when absent.
pub fn normalize_free_models(value: Option<&Value>) -> Option<Vec<FreeModel>> {
    let list = value?.as_array()?;
    Some(ordered(list.iter().filter_map(|m| serde_json::from_value::<FreeModel>(m.clone()).ok()).filter_map(bounded)))
}

fn model_from_list(m: &Value) -> Option<FreeModel> {
    let limit = |key: &str| m.pointer(&format!("/limit/{key}")).and_then(Value::as_u64).filter(|v| *v > 0);
    let kind = text(m.get("type")).to_lowercase();
    bounded(FreeModel {
        id: text(m.get("id")),
        name: without_free(&text(m.get("name"))).to_string(),
        // A list without types is a list of chat models.
        kind: if kind.is_empty() { CHAT.into() } else { kind },
        description: text(m.get("description")),
        released: text(m.get("release_date")),
        context: limit("context"),
        output: limit("output"),
    })
}

/// Trim to the bounds and fall back to the id for a missing name.
fn bounded(mut m: FreeModel) -> Option<FreeModel> {
    let cut = |s: &str, max: usize| s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect();
    m.id = cut(&m.id, MAX_NAME);
    m.name = cut(&m.name, MAX_NAME);
    m.kind = cut(&m.kind, 32);
    m.description = cut(&m.description, MAX_DESCRIPTION);
    m.released = cut(&m.released, 10);
    if m.name.is_empty() {
        m.name = m.id.clone();
    }
    (!m.id.is_empty()).then_some(m)
}

/// Chat first, then newest first (undated last); equal rows keep their order.
fn ordered(models: impl Iterator<Item = FreeModel>) -> Vec<FreeModel> {
    let mut seen = HashSet::new();
    let mut out: Vec<FreeModel> = models.filter(|m| seen.insert(m.id.clone())).collect();
    out.sort_by(|a, b| b.is_chat().cmp(&a.is_chat()).then_with(|| b.released.cmp(&a.released)));
    out.truncate(MAX_MODELS);
    out
}

/// The name without a trailing " Free": the tag beside it says so.
fn without_free(name: &str) -> &str {
    let name = name.trim();
    match name.rsplit_once(char::is_whitespace) {
        Some((head, tail)) if tail.eq_ignore_ascii_case("free") => head.trim_end(),
        _ => name,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Price {
    Zero,
    Paid,
}

/// Whether every price in `cost` is zero; `None` without a base price (a
/// price outside `cache`).
fn price_of(model: &Value) -> Option<Price> {
    let cost = model.get("cost").filter(|c| c.is_object())?;
    let mut base = 0;
    let mut paid = false;
    walk(cost, false, &mut base, &mut paid);
    (base > 0).then_some(if paid { Price::Paid } else { Price::Zero })
}

fn walk(value: &Value, cached: bool, base: &mut usize, paid: &mut bool) {
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                match key.as_str() {
                    // Factors and the conditions they apply under: no prices.
                    "multipliers" | "when" => {}
                    "cache" => walk(v, true, base, paid),
                    // A price that is not a number is not known to be zero.
                    "price" if amount(v).is_none() && !v.is_object() && !v.is_array() => *paid = true,
                    _ => walk(v, cached, base, paid),
                }
            }
        }
        Value::Array(list) => list.iter().for_each(|v| walk(v, cached, base, paid)),
        _ => {
            if let Some(amount) = amount(value) {
                *base += usize::from(!cached);
                *paid |= amount != 0.0;
            }
        }
    }
}

fn amount(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A token limit as people write it: `200K`, `1M`. Powers of two read in
/// their own unit (262,144 is `256K`, 1,048,576 is `1M`).
pub fn token_size(tokens: u64) -> String {
    let unit = if tokens.is_multiple_of(1024) && !tokens.is_multiple_of(1000) { 1024 } else { 1000 };
    let short = |value: f64| {
        let text = format!("{value:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    if tokens >= unit * unit {
        format!("{}M", short(tokens as f64 / (unit * unit) as f64))
    } else if tokens >= unit {
        format!("{}K", (tokens as f64 / unit as f64).round())
    } else {
        tokens.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The real answer of 2026-12-25, trimmed to one model per case.
    fn answer() -> Value {
        serde_json::from_str(include_str!("fixtures/zen-models.json")).unwrap()
    }

    #[test]
    fn free_goes_by_price_and_not_by_name() {
        let models = parse_free_models(&answer()).unwrap();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        // Chat first, newest first; `jev` is a decision model.
        assert_eq!(ids, ["muse-ember-1.1-free", "iceman-free", "big-pickle", "jev-1.13-free"]);
        assert_eq!(models[2].name, "Big Pickle");
        assert_eq!(models[1].name, "Iceman", "the trailing Free is dropped");
        assert_eq!((models[1].context, models[1].output), (Some(262_144), Some(131_072)));
        assert_eq!(models[1].description, "Stealth model, free for a limited time");
        assert_eq!((models[3].kind.as_str(), models[3].is_chat()), ("decision", false));
        assert_eq!((models[3].context, models[3].output), (Some(64_000), None));
    }

    #[test]
    fn prices_are_read_wherever_they_nest() {
        let price = |cost: Value| price_of(&json!({ "id": "m", "cost": cost }));
        let zero = json!({ "input": { "price": 0, "cache": { "read": 0 } }, "output": { "price": 0 } });
        assert_eq!(price(json!({ "text": zero })), Some(Price::Zero));
        // Factors and conditions are not prices.
        let batch = json!([{ "when": { "batch": { "equals": true } }, "factor": { "text": 0.5 } }]);
        assert_eq!(price(json!({ "text": zero, "multipliers": batch })), Some(Price::Zero));
        let overrides = |p: f64| json!([{ "when": { "context": { "gt": 200_000 } }, "price": p }]);
        assert_eq!(
            price(json!({ "text": { "input": { "price": 0, "overrides": overrides(0.0) } } })),
            Some(Price::Zero)
        );
        assert_eq!(
            price(json!({ "text": { "input": { "price": 0, "overrides": overrides(5.0) } } })),
            Some(Price::Paid)
        );
        // Any price counts: cached reads, another modality, a flat shape.
        assert_eq!(price(json!({ "text": { "input": { "price": 0, "cache": { "read": 0.1 } } } })), Some(Price::Paid));
        assert_eq!(price(json!({ "text": zero, "audio": { "input": { "price": 1.5 } } })), Some(Price::Paid));
        assert_eq!(price(json!({ "input": 0, "output": "0" })), Some(Price::Zero));
        // Nothing to go by, or a price that is not a number.
        assert_eq!(price(json!({})), None);
        assert_eq!(price(json!({ "text": { "input": { "cache": { "read": 0 } } } })), None);
        assert_eq!(
            price(json!({ "text": { "input": { "price": 0 }, "output": { "price": null } } })),
            Some(Price::Paid)
        );
        assert_eq!(price_of(&json!({ "id": "m" })), None);
    }

    #[test]
    fn a_list_without_free_models_differs_from_no_list() {
        let paid = json!({ "id": "p", "cost": { "text": { "input": { "price": 1 } } } });
        assert_eq!(parse_free_models(&json!({ "data": [paid] })), Ok(Vec::new()));
        for bad in [
            json!({ "data": [] }),
            json!({ "error": "nope" }),
            json!("text"),
            json!(null),
            json!({ "data": [{ "name": "no id", "cost": { "text": { "input": { "price": 0 } } } }] }),
            // The shape changed: no price anywhere.
            json!({ "data": [{ "id": "a" }, { "id": "b", "pricing": 0 }] }),
        ] {
            assert_eq!(parse_free_models(&bad), Err(NotAModelList), "{bad}");
        }
    }

    #[test]
    fn stored_models_survive_a_round_trip() {
        let models = parse_free_models(&answer()).unwrap();
        let stored = serde_json::to_value(&models).unwrap();
        assert_eq!(stored[3]["type"], "decision");
        assert_eq!(normalize_free_models(Some(&stored)), Some(models));
        assert_eq!(normalize_free_models(None), None);
        assert_eq!(normalize_free_models(Some(&json!([{ "id": "a", "name": "" }, 5]))).unwrap()[0].name, "a");
    }

    #[test]
    fn names_and_sizes() {
        assert_eq!(without_free("MiMo-V2.6-Flash Free"), "MiMo-V2.6-Flash");
        assert_eq!(without_free("Freeform"), "Freeform");
        assert_eq!(without_free("Free"), "Free");
        for (tokens, size) in [
            (200_000, "200K"),
            (64_000, "64K"),
            (128_000, "128K"),
            (262_144, "256K"),
            (131_072, "128K"),
            (1_000_000, "1M"),
            (1_048_576, "1M"),
            (1_050_000, "1.05M"),
            (512, "512"),
        ] {
            assert_eq!(token_size(tokens), size);
        }
    }
}

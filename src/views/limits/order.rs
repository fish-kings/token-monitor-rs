//! Account order and names on the limits surfaces (`renderer/app.js:4689
//! desktopLimitRecords` → `limits/accountSlotsPanel.js applyAccountOrder`):
//! the user's `limitAccountPresentation` order and labels, then saved slots,
//! then local readings before remote ones.
//!
//! Upstream reads the slot list from the main process
//! (`limits.accountSlots.list`: saved slots then discovered accounts); here
//! the same records come from the settings object (`<id>AccountSlots`,
//! `<id>AmbientAccounts`) through `tm_limits::account_slots`.

use std::collections::BTreeMap;

use tm_core::limits::LimitProvider;
use tm_core::limits::scope::account_selection_key;
use tm_limits::account_slots::{normalize_ambient_accounts, saved_slots};

use super::prefs::{AccountPresentation, LimitViewPrefs};
use super::present::{Account, mask_email_name};

/// One entry of a provider's slot list.
#[derive(Debug, Clone, Default)]
pub(crate) struct SlotRef {
    pub account_key: String,
    pub aliases: Vec<String>,
    pub label: String,
    /// Alibaba's plan variant (`alibabaVariant`).
    pub variant: String,
}

/// `limits.accountSlots.list(id)` for every provider with slots.
pub(crate) fn slot_lists(prefs: &LimitViewPrefs) -> BTreeMap<String, Vec<SlotRef>> {
    static REGISTRY: std::sync::OnceLock<tm_limits::Registry> = std::sync::OnceLock::new();
    let registry = REGISTRY.get_or_init(tm_limits::Registry::builtin);
    let mut out = BTreeMap::new();
    for provider in registry.iter() {
        let decl = provider.declaration();
        if !decl.account_slots || decl.account_slot_owner {
            continue;
        }
        let mut list: Vec<SlotRef> = saved_slots(decl, &prefs.raw)
            .into_iter()
            .map(|s| SlotRef {
                variant: s.values.get("alibabaVariant").cloned().unwrap_or_default(),
                account_key: s.account_key,
                aliases: s.account_key_aliases,
                label: s.local_label.unwrap_or(s.label),
            })
            .collect();
        let mut ambient: Vec<_> =
            normalize_ambient_accounts(decl, prefs.raw.get(&decl.ambient_accounts_key())).into_values().collect();
        ambient.sort_by(|a, b| {
            let rank = |o: Option<f64>| o.filter(|v| *v >= 0.0).unwrap_or(f64::INFINITY);
            rank(a.order).total_cmp(&rank(b.order))
        });
        list.extend(ambient.into_iter().map(|a| SlotRef {
            account_key: a.account_key,
            aliases: a.account_key_aliases,
            label: a.label,
            variant: String::new(),
        }));
        if !list.is_empty() {
            out.insert(decl.id.to_string(), list);
        }
    }
    out
}

/// `alibabaVariant(slot)`.
fn variant_of(slot: Option<&SlotRef>, row: &LimitProvider) -> String {
    match slot {
        Some(s) if !s.variant.is_empty() => s.variant.clone(),
        Some(_) => "cn".into(),
        None if !row.region.is_empty() => row.region.clone(),
        None => "cn".into(),
    }
}

/// `readingOwner` / `slotOwner`.
fn reading_owner<'a>(slots: &'a [SlotRef], row: &LimitProvider) -> Option<&'a SlotRef> {
    let candidates: Vec<&SlotRef> = if row.provider == "alibaba" {
        slots.iter().filter(|s| (if s.variant.is_empty() { "cn" } else { &s.variant }) == row.region).collect()
    } else {
        slots.iter().collect()
    };
    let key = row.account_key.as_str();
    candidates
        .iter()
        .find(|s| !key.is_empty() && s.account_key == key)
        .or_else(|| candidates.iter().find(|s| !key.is_empty() && s.aliases.iter().any(|a| a == key)))
        .or_else(|| {
            candidates.iter().find(|s| {
                row.account_key_aliases.contains(&s.account_key)
                    || s.aliases.iter().any(|a| row.account_key_aliases.contains(a))
            })
        })
        .copied()
}

/// `selectionKey(provider, slot, key)`.
fn selection_key(provider: &str, owner: Option<&SlotRef>, row: &LimitProvider, key: &str) -> String {
    let region = if provider == "alibaba" { variant_of(owner, row) } else { String::new() };
    account_selection_key(provider, key, &region)
}

/// `applyAccountOrder`: names the user chose, then each provider's rows in
/// the user's order.
pub(crate) fn apply_account_order(
    rows: Vec<LimitProvider>,
    slots: &BTreeMap<String, Vec<SlotRef>>,
    local_device: &str,
    presentation: &BTreeMap<String, AccountPresentation>,
    mask: bool,
) -> Vec<Account> {
    let empty: Vec<SlotRef> = Vec::new();
    let mut result: Vec<Account> = rows
        .into_iter()
        .map(|row| {
            let list = slots.get(&row.provider).unwrap_or(&empty);
            let owner = reading_owner(list, &row);
            let key_source =
                owner.map(|o| o.account_key.as_str()).filter(|k| !k.is_empty()).unwrap_or(&row.account_key);
            let key = selection_key(&row.provider, owner, &row, key_source);
            let group = presentation.get(&row.provider);
            let chosen = group.and_then(|g| g.labels.get(&key));
            let label = match chosen {
                Some(label) => label.clone(),
                None => owner.map(|o| o.label.clone()).unwrap_or_default(),
            };
            let mut account = Account::new(row);
            account.name_cleared = chosen.is_some_and(String::is_empty);
            if !label.is_empty() {
                account.display_name = mask_email_name(&label, mask);
            }
            account
        })
        .collect();
    let mut providers: Vec<String> = slots.keys().cloned().collect();
    providers.extend(presentation.keys().cloned());
    providers.sort();
    providers.dedup();
    for provider in providers {
        let list = slots.get(&provider).unwrap_or(&empty);
        let order: &[String] = presentation.get(&provider).map(|p| p.order.as_slice()).unwrap_or_default();
        let positions: Vec<usize> =
            result.iter().enumerate().filter(|(_, r)| r.provider == provider).map(|(i, _)| i).collect();
        let rank = |row: &LimitProvider| -> usize {
            let owner = reading_owner(list, row);
            let mut keys: Vec<String> = Vec::new();
            if let Some(o) = owner {
                keys.push(o.account_key.clone());
                keys.extend(o.aliases.iter().cloned());
            }
            keys.push(row.account_key.clone());
            keys.extend(row.account_key_aliases.iter().cloned());
            let keys: Vec<String> = keys
                .into_iter()
                .filter(|k| !k.is_empty())
                .map(|k| selection_key(&provider, Some(&SlotRef::default()), row, &k))
                .collect();
            let canonical_source =
                owner.map(|o| o.account_key.as_str()).filter(|k| !k.is_empty()).unwrap_or(&row.account_key);
            let canonical = selection_key(&provider, owner, row, canonical_source);
            if let Some(i) = order.iter().position(|k| *k == canonical) {
                return i;
            }
            if let Some(i) = order.iter().position(|k| keys.contains(k)) {
                return i;
            }
            if let Some(o) = owner {
                return order.len() + list.iter().position(|s| std::ptr::eq(s, o)).unwrap_or(0);
            }
            let remote = !row.source_device_id.is_empty() && row.source_device_id != local_device;
            order.len() + list.len() + usize::from(remote)
        };
        let mut ordered: Vec<Account> = positions.iter().map(|&i| result[i].clone()).collect();
        ordered.sort_by_key(|a| rank(a));
        for (slot, account) in positions.into_iter().zip(ordered) {
            result[slot] = account;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(key: &str) -> LimitProvider {
        tm_core::limits::model::normalize_limit_provider(
            &json!({ "provider": "codex", "status": "ok", "accountKey": key }),
        )
        .unwrap()
    }

    #[::core::prelude::v1::test]
    fn presentation_orders_and_names() {
        let mut presentation = BTreeMap::new();
        let mut labels = BTreeMap::new();
        labels.insert("b".to_string(), "me@example.com".to_string());
        presentation.insert("codex".to_string(), AccountPresentation { order: vec!["b".into(), "a".into()], labels });
        let out = apply_account_order(vec![row("a"), row("b")], &BTreeMap::new(), "", &presentation, true);
        assert_eq!(out[0].account_key, "b");
        assert_eq!(out[0].display_name, "m***e@example.com");
        assert_eq!(out[1].display_name, "");
        assert!(!out[1].name_cleared);
        presentation.get_mut("codex").unwrap().labels.insert("a".into(), String::new());
        let out = apply_account_order(vec![row("a"), row("b")], &BTreeMap::new(), "", &presentation, true);
        assert!(out[1].name_cleared && !out[0].name_cleared);
    }
}

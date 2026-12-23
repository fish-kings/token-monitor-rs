//! `renderer/serviceStatusProviderPreferences.js`: the status providers'
//! saved order (`serviceProviderDisplayOrder`) and hidden set
//! (`hiddenServiceProviders`), both comma lists of known ids.
//!
//! `has_custom_order` / `move_order` / `reorder_order` serve the Main
//! settings screen's nested provider list (`renderServiceProviderList`),
//! whose row UI is M11's settings work.

use super::PROVIDERS;

fn csv_items(value: &str) -> impl Iterator<Item = &str> {
    value.trim().split(',').map(str::trim).filter(|s| !s.is_empty())
}

fn option_ids() -> impl Iterator<Item = &'static str> {
    PROVIDERS.iter().map(|p| p.id)
}

/// `normalizeOrder(value, options)`: known saved ids, then the rest.
pub fn normalize_order(value: &str) -> Vec<&'static str> {
    let mut ordered: Vec<&'static str> = Vec::new();
    for id in csv_items(value) {
        if let Some(known) = option_ids().find(|k| *k == id)
            && !ordered.contains(&known)
        {
            ordered.push(known);
        }
    }
    for id in option_ids() {
        if !ordered.contains(&id) {
            ordered.push(id);
        }
    }
    ordered
}

/// `hasCustomOrder(value)`
#[allow(dead_code)] // M11 settings rows
pub fn has_custom_order(value: &str) -> bool {
    csv_items(value).next().is_some()
}

/// `normalizeHidden(value, options)`
pub fn normalize_hidden(value: &str) -> String {
    let mut hidden: Vec<&str> = Vec::new();
    for id in csv_items(value) {
        if option_ids().any(|k| k == id) && !hidden.contains(&id) {
            hidden.push(id);
        }
    }
    hidden.join(",")
}

/// `moveOrder(value, options, id, direction)`
#[allow(dead_code)] // M11 settings rows
pub fn move_order(value: &str, id: &str, up: bool) -> String {
    let mut order = normalize_order(value);
    let Some(index) = order.iter().position(|k| *k == id.trim()) else { return order.join(",") };
    let target = if up { index.checked_sub(1) } else { Some(index + 1) };
    if let Some(target) = target.filter(|t| *t < order.len()) {
        let item = order.remove(index);
        order.insert(target, item);
    }
    order.join(",")
}

/// `reorderOrder(value, options, id, targetIndex)`
#[allow(dead_code)] // M11 settings rows
pub fn reorder_order(value: &str, id: &str, target: usize) -> String {
    let order = normalize_order(value);
    let id = id.trim();
    let Some(known) = order.iter().copied().find(|k| *k == id) else { return order.join(",") };
    let mut next: Vec<&str> = order.into_iter().filter(|k| *k != id).collect();
    next.insert(target.min(next.len()), known);
    next.join(",")
}

/// `visibleOrder(options, orderValue, hiddenValue)`
pub fn visible_order(order: &str, hidden: &str) -> Vec<&'static str> {
    let hidden = normalize_hidden(hidden);
    let hidden: Vec<&str> = csv_items(&hidden).collect();
    normalize_order(order).into_iter().filter(|id| !hidden.contains(id)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn order_and_visibility() {
        let order = normalize_order("zed, bogus,claude,zed");
        assert_eq!(&order[..3], ["zed", "claude", "openai"]);
        assert_eq!(order.len(), PROVIDERS.len());
        assert!(!has_custom_order(" , "));
        assert_eq!(normalize_hidden("kimi,nope,kimi,zed"), "kimi,zed");
        let visible = visible_order("", "claude,openai");
        assert_eq!(visible[0], "opencode");
        assert!(move_order("", "claude", true).starts_with("claude,openai"));
        assert!(move_order("", "claude", false).starts_with("openai,claude"));
        assert!(reorder_order("", "minimax-intl", 0).starts_with("minimax-intl,claude"));
    }
}

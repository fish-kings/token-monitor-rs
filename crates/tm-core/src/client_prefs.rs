//! Tools list display preferences (upstream
//! `renderer/clientDisplayPreferences.js`): `hiddenClients`, `pinnedClients`
//! and `clientDisplayOrder`, all comma-separated client ids.
//!
//! `known` is the catalog's client ids in display order (`KNOWN_CLIENTS`).

fn normalize_id(value: &str) -> String {
    value.trim().to_lowercase()
}

fn csv_items(value: &str) -> impl Iterator<Item = String> + '_ {
    value.split(',').map(normalize_id)
}

/// `hasCustomDisplayOrder`
pub fn has_custom_order(value: &str) -> bool {
    csv_items(value).any(|id| !id.is_empty())
}

/// `normalizeClientDisplayOrder`: known ids from the saved order, then the
/// remaining known ids in catalog order.
pub fn normalize_order(value: &str, known: &[&str]) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    for id in csv_items(value) {
        if known.contains(&id.as_str()) && !order.contains(&id) {
            order.push(id);
        }
    }
    for id in known {
        if !order.iter().any(|o| o == id) {
            order.push(id.to_string());
        }
    }
    order
}

/// `normalizeSelectedClients`: known, de-duplicated ids in saved order.
pub fn normalize_selected(value: &str, known: &[&str]) -> Vec<String> {
    let mut selected: Vec<String> = Vec::new();
    for id in csv_items(value) {
        if known.contains(&id.as_str()) && !selected.contains(&id) {
            selected.push(id);
        }
    }
    selected
}

/// `orderPinnedIds`
fn order_pinned_ids(ids: Vec<String>, pinned_value: &str, known: &[&str]) -> Vec<String> {
    let pinned = normalize_selected(pinned_value, known);
    if pinned.is_empty() {
        return ids;
    }
    let mut out: Vec<String> = pinned.iter().filter(|id| ids.contains(id)).cloned().collect();
    out.extend(ids.into_iter().filter(|id| !pinned.contains(id)));
    out
}

/// `orderedClients`: every known client in display order (custom order, or
/// pinned first then catalog order).
pub fn ordered_clients(known: &[&str], order_value: &str, pinned_value: &str) -> Vec<String> {
    let order = normalize_order(order_value, known);
    if has_custom_order(order_value) { order } else { order_pinned_ids(order, pinned_value, known) }
}

/// `applyClientDisplayPreferences(rows, order, hidden, clients, pinned)`:
/// drop hidden rows, then sort by the custom order (unknown keys last), or
/// float pinned rows to the top in pin order. Both sorts are stable.
pub fn apply<T>(
    rows: Vec<T>,
    key: impl Fn(&T) -> &str,
    order_value: &str,
    hidden_value: &str,
    known: &[&str],
    pinned_value: &str,
) -> Vec<T> {
    let hidden = normalize_selected(hidden_value, known);
    let mut visible: Vec<T> = rows.into_iter().filter(|row| !hidden.contains(&normalize_id(key(row)))).collect();
    if has_custom_order(order_value) {
        let order = normalize_order(order_value, known);
        visible.sort_by_key(|row| order.iter().position(|id| *id == normalize_id(key(row))).unwrap_or(usize::MAX));
        return visible;
    }
    let pinned = normalize_selected(pinned_value, known);
    if !pinned.is_empty() {
        visible.sort_by_key(|row| pinned.iter().position(|id| *id == normalize_id(key(row))).unwrap_or(usize::MAX));
    }
    visible
}

/// `togglePinnedClient`
pub fn toggle_pinned(value: &str, known: &[&str], client: &str) -> String {
    let id = normalize_id(client);
    let mut pinned = normalize_selected(value, known);
    if known.contains(&id.as_str()) {
        match pinned.iter().position(|p| *p == id) {
            Some(index) => {
                pinned.remove(index);
            }
            None => pinned.push(id),
        }
    }
    pinned.join(",")
}

/// `toggle` for `hiddenClients` (`onClientVisibilityToggle`).
pub fn toggle_hidden(value: &str, known: &[&str], client: &str) -> String {
    let id = normalize_id(client);
    let mut hidden = normalize_selected(value, known);
    match hidden.iter().position(|h| *h == id) {
        Some(index) => {
            hidden.remove(index);
        }
        None => hidden.push(id),
    }
    hidden.join(",")
}

/// The settings patch a row drop means (`clientDisplayOrderCommit`):
/// `(clientDisplayOrder, pinnedClients)`. While no custom order exists, a
/// drop that only reshuffles the pinned block stays a pin change; anything
/// else becomes an explicit order and clears the pins.
pub fn order_commit(
    order: &[String],
    known: &[&str],
    order_value: &str,
    pinned_value: &str,
    client: &str,
) -> (String, String) {
    let next = normalize_order(&order.join(","), known);
    let pinned = normalize_selected(pinned_value, known);
    let head = &next[..pinned.len().min(next.len())];
    let within_pinned_block = pinned.contains(&normalize_id(client))
        && head.len() == pinned.len()
        && head.iter().all(|id| pinned.contains(id));
    if !has_custom_order(order_value) && within_pinned_block {
        return (order_value.to_string(), head.join(","));
    }
    (next.join(","), String::new())
}

/// `mergeSubsetOrder`: write a reordered subset back into its own slots.
pub fn merge_subset_order(full: &[String], subset: &[String]) -> Vec<String> {
    let mut pending = subset.iter();
    full.iter()
        .map(|id| if subset.contains(id) { pending.next().cloned().unwrap_or_else(|| id.clone()) } else { id.clone() })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KNOWN: &[&str] = &["claude", "codex", "cursor", "gemini"];

    #[test]
    fn normalizes() {
        assert_eq!(normalize_order(" Codex,bogus,codex", KNOWN), ["codex", "claude", "cursor", "gemini"]);
        assert_eq!(normalize_selected("gemini, x ,claude,gemini", KNOWN), ["gemini", "claude"]);
        assert!(!has_custom_order(" , "));
    }

    #[test]
    fn ordered_list_pins_first_without_custom_order() {
        assert_eq!(ordered_clients(KNOWN, "", "gemini,cursor"), ["gemini", "cursor", "claude", "codex"]);
        assert_eq!(ordered_clients(KNOWN, "cursor", "gemini"), ["cursor", "claude", "codex", "gemini"]);
    }

    #[test]
    fn applies_hidden_order_and_pins() {
        let rows = vec!["claude", "codex", "cursor", "gemini"];
        assert_eq!(apply(rows.clone(), |r| r, "", "codex", KNOWN, ""), ["claude", "cursor", "gemini"]);
        assert_eq!(apply(rows.clone(), |r| r, "", "", KNOWN, "gemini,cursor"), ["gemini", "cursor", "claude", "codex"]);
        assert_eq!(
            apply(rows.clone(), |r| r, "gemini,claude", "", KNOWN, "cursor"),
            ["gemini", "claude", "codex", "cursor"]
        );
        // Unknown keys sort after the known order.
        assert_eq!(apply(vec!["x", "codex"], |r| r, "codex", "", KNOWN, ""), ["codex", "x"]);
    }

    #[test]
    fn toggles() {
        assert_eq!(toggle_pinned("claude", KNOWN, "codex"), "claude,codex");
        assert_eq!(toggle_pinned("claude,codex", KNOWN, "claude"), "codex");
        assert_eq!(toggle_pinned("", KNOWN, "bogus"), "");
        assert_eq!(toggle_hidden("claude", KNOWN, "claude"), "");
        assert_eq!(toggle_hidden("", KNOWN, "codex"), "codex");
    }

    #[test]
    fn drop_commits() {
        let order = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Reshuffling the pinned block stays a pin change.
        assert_eq!(
            order_commit(&order(&["codex", "claude", "cursor", "gemini"]), KNOWN, "", "claude,codex", "codex"),
            (String::new(), "codex,claude".into())
        );
        // Anything else takes the order over and clears the pins.
        assert_eq!(
            order_commit(&order(&["cursor", "claude", "codex", "gemini"]), KNOWN, "", "claude", "cursor"),
            ("cursor,claude,codex,gemini".into(), String::new())
        );
        let full = order(&["a", "b", "c", "d"]);
        assert_eq!(merge_subset_order(&full, &order(&["c", "a"])), ["c", "b", "a", "d"]);
    }
}

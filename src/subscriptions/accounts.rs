//! The accounts a subscription record can name (`renderer/accountIdentity.js`:
//! `sameAccount`, `dedupeAccounts`, `configuredAccounts`,
//! `withConfiguredAccounts`), as the JSON rows the binding ladder reads.

use serde_json::{Map, Value, json};

fn s(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string()
}

/// `accountEmailOf`
pub fn email_of(v: &Value) -> String {
    let email = s(v, "email");
    if email.is_empty() { s(v, "accountEmail") } else { email }
}

fn provider_of(v: &Value) -> String {
    s(v, "provider").to_lowercase()
}

/// `accountKeyFamily`
fn key_family(v: &Value) -> Vec<String> {
    let aliases = v.get("accountKeyAliases").and_then(Value::as_array).into_iter().flatten();
    let mut keys = vec![s(v, "accountKey"), s(v, "webAccountKey")];
    keys.extend(aliases.filter_map(Value::as_str).map(|k| k.trim().to_string()));
    keys.retain(|k| !k.is_empty());
    keys
}

fn intersect(a: &[String], b: &[String]) -> bool {
    a.iter().any(|k| b.contains(k))
}

/// Muse Code rows stay apart by device; web readings are one per product.
fn muse_device(v: &Value) -> (String, String) {
    let source = s(v, "source");
    (if source == "web" { String::new() } else { s(v, "sourceDeviceId") }, source)
}

/// `sameAccount`: keys decide when both have one, then the address.
pub fn same_account(a: &Value, b: &Value) -> bool {
    if provider_of(a) != provider_of(b) {
        return false;
    }
    let (keys_a, keys_b) = (key_family(a), key_family(b));
    if !keys_a.is_empty() && !keys_b.is_empty() {
        return intersect(&keys_a, &keys_b);
    }
    let (email_a, email_b) = (email_of(a).to_lowercase(), email_of(b).to_lowercase());
    if !email_a.is_empty() && !email_b.is_empty() {
        return email_a == email_b;
    }
    if !(keys_a.is_empty() && keys_b.is_empty() && email_a.is_empty() && email_b.is_empty()) {
        return false;
    }
    provider_of(a) != "muse" || muse_device(a) == muse_device(b)
}

/// `dedupeAccounts`: the distinct accounts of the whole list, the first copy
/// of each kept with every key its copies carry. A keyless copy never stands
/// beside a keyed account on its address.
pub fn dedupe_accounts(records: Vec<Value>) -> Vec<Value> {
    struct Group {
        provider: String,
        at: usize,
        keys: Vec<String>,
        emails: Vec<String>,
    }
    let mut groups: Vec<Group> = Vec::new();
    for (at, record) in records.iter().enumerate() {
        let keys = key_family(record);
        if keys.is_empty() {
            continue;
        }
        let provider = provider_of(record);
        let mut target = Group { provider, at, keys, emails: Vec::new() };
        target.emails.extend(Some(email_of(record).to_lowercase()).filter(|e| !e.is_empty()));
        // A record can join groups that were apart so far; the first leads.
        let (joined, rest): (Vec<_>, Vec<_>) =
            groups.into_iter().partition(|g| g.provider == target.provider && intersect(&g.keys, &target.keys));
        groups = rest;
        for group in joined {
            target.at = target.at.min(group.at);
            target.keys = group.keys.into_iter().chain(target.keys).collect();
            target.emails.extend(group.emails);
        }
        groups.push(target);
    }
    let mut out: Vec<Value> = Vec::new();
    for (at, mut record) in records.into_iter().enumerate() {
        let own = key_family(&record);
        if own.is_empty() {
            let (provider, email) = (provider_of(&record), email_of(&record).to_lowercase());
            let keyed = groups.iter().any(|g| g.provider == provider && g.emails.contains(&email));
            let seen = out.iter().any(|o| key_family(o).is_empty() && same_account(o, &record));
            if !keyed && !seen {
                out.push(record);
            }
            continue;
        }
        let Some(group) = groups.iter().find(|g| g.at == at) else { continue };
        let mut aliases = record.get("accountKeyAliases").and_then(Value::as_array).cloned().unwrap_or_default();
        for key in &group.keys {
            if !own.contains(key) && !aliases.iter().any(|a| a == key) {
                aliases.push(json!(key));
            }
        }
        if !aliases.is_empty() {
            record["accountKeyAliases"] = Value::Array(aliases);
        }
        out.push(record);
    }
    out
}

/// `configuredAccounts`: accounts the user added, whether or not a reading
/// has arrived. A paused one sends none, yet names a plan someone may pay for.
pub fn configured_accounts(settings: &Map<String, Value>) -> Vec<Value> {
    static REGISTRY: std::sync::OnceLock<tm_limits::Registry> = std::sync::OnceLock::new();
    let registry = REGISTRY.get_or_init(tm_limits::Registry::builtin);
    let mut out: Vec<Value> = Vec::new();
    // `MANAGED_ACCOUNT_SETTINGS`
    for provider in ["claude", "codex", "antigravity", "mimo", "workbuddy"] {
        let managed = settings.get(&format!("{provider}ManagedAccounts")).and_then(Value::as_array);
        for account in managed.into_iter().flatten() {
            let name = if provider == "codex" { "workspaceLabel" } else { "accountName" };
            out.push(json!({"provider": provider, "accountKey": s(account, "accountKey"),
                "accountEmail": email_of(account), "accountName": s(account, name),
                "paused": account.get("enabled") == Some(&Value::Bool(false))}));
        }
    }
    for provider in registry.iter() {
        let decl = provider.declaration();
        if !decl.account_slots {
            continue;
        }
        // The providers above keep their managed accounts in these slots.
        let managed = ["claude", "antigravity", "workbuddy"].contains(&decl.id);
        for slot in tm_limits::account_slots::saved_slots(decl, settings) {
            if slot.enabled && !managed {
                continue;
            }
            let region = slot.values.get("alibabaVariant").map_or("cn", String::as_str);
            let mut row = json!({"provider": decl.id, "accountKey": slot.account_key,
                "accountKeyAliases": slot.account_key_aliases, "accountName": slot.account_name,
                "accountEmail": slot.owner.as_ref().map(email_of).unwrap_or_default(), "paused": !slot.enabled});
            if decl.id == "alibaba" {
                row["region"] = json!(region);
            }
            out.push(row);
        }
    }
    let email = settings.get(crate::settings::limits::ANTIGRAVITY_LOCAL_ACCOUNT).map(email_of).unwrap_or_default();
    let remembered = json!({"provider": "antigravity", "accountEmail": email});
    if !email.is_empty() && !out.iter().any(|row| same_account(row, &remembered)) {
        out.push(remembered);
    }
    out.retain(|row| !s(row, "accountKey").is_empty() || !s(row, "accountEmail").is_empty());
    for row in &mut out {
        row["status"] = json!("notConfigured");
        row["windows"] = json!([]);
    }
    out
}

/// `withConfiguredAccounts`: an observed copy wins and only borrows a
/// missing name or address.
pub fn with_configured_accounts(mut known: Vec<Value>, configured: Vec<Value>) -> Vec<Value> {
    for account in configured {
        match known.iter_mut().find(|row| same_account(row, &account)) {
            Some(row) => borrow_identity(row, &s(&account, "accountName"), &email_of(&account)),
            None => known.push(account),
        }
    }
    known
}

/// Whether `account` is the one a saved `binding` (as a row) names by its
/// key, else its address, else its name; a binding naming nothing means the
/// account that names nothing either.
pub fn names_binding(account: &Value, binding: &Value) -> bool {
    let (key, email, name) = (s(binding, "accountKey"), email_of(binding), s(binding, "accountName"));
    if provider_of(account) != provider_of(binding) {
        return false;
    }
    if !key.is_empty() {
        return key_family(account).contains(&key);
    }
    if !email.is_empty() {
        return email_of(account).eq_ignore_ascii_case(&email);
    }
    let own = s(account, "accountName");
    if name.is_empty() {
        s(account, "accountKey").is_empty() && email_of(account).is_empty() && own.is_empty()
    } else {
        own == name
    }
}

/// The name and address `row` does not have itself.
pub fn borrow_identity(row: &mut Value, name: &str, email: &str) {
    if s(row, "accountName").is_empty() && !name.is_empty() {
        row["accountName"] = json!(name);
    }
    if email_of(row).is_empty() && !email.is_empty() {
        row["accountEmail"] = json!(email);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, email: &str) -> Value {
        json!({"provider": "codex", "accountKey": key, "accountEmail": email})
    }

    #[test]
    fn the_last_local_antigravity_sign_in_stays_bindable() {
        let settings = json!({"antigravityLocalAccount": {"accountEmail": "me@example.com"}});
        let rows = configured_accounts(settings.as_object().unwrap());
        assert_eq!(rows.len(), 1);
        assert_eq!((provider_of(&rows[0]), email_of(&rows[0])), ("antigravity".into(), "me@example.com".into()));
        assert_eq!(rows[0]["status"], "notConfigured");
        // A managed account with that address already names it.
        let settings = json!({"antigravityLocalAccount": {"accountEmail": "me@example.com"},
            "antigravityManagedAccounts": [{"accountKey": "k", "accountEmail": "Me@example.com"}]});
        assert_eq!(configured_accounts(settings.as_object().unwrap()).len(), 1);
    }

    #[test]
    fn keys_decide_and_a_keyless_copy_never_displaces_a_keyed_one() {
        let keyless = row("", "member@example.com");
        let (a, b) = (row("a", "member@example.com"), row("b", "member@example.com"));
        // Whatever the order, both workspaces stay and the keyless copy goes.
        for list in [vec![keyless.clone(), a.clone(), b.clone()], vec![a.clone(), keyless.clone(), b.clone()]] {
            let keys: Vec<String> = dedupe_accounts(list).iter().map(|r| s(r, "accountKey")).collect();
            assert_eq!(keys, ["a", "b"]);
        }
        assert_eq!(dedupe_accounts(vec![keyless.clone(), keyless.clone()]).len(), 1);
        assert_eq!(dedupe_accounts(vec![row("", ""), row("", "")]).len(), 1);
    }

    #[test]
    fn copies_of_one_account_pool_their_keys() {
        let mut second = row("new", "");
        second["accountKeyAliases"] = json!(["old"]);
        let out = dedupe_accounts(vec![row("old", ""), second]);
        assert_eq!(out.len(), 1);
        assert_eq!(key_family(&out[0]), ["old", "new"]);
    }

    #[test]
    fn a_paused_account_stays_selectable() {
        let settings = json!({"codexManagedAccounts": [
            {"accountKey": "a", "email": "a@example.com", "workspaceLabel": "Team"},
            {"accountKey": "b", "workspaceLabel": "Home", "enabled": false}]});
        let configured = configured_accounts(settings.as_object().unwrap());
        let known = with_configured_accounts(vec![row("a", "")], configured);
        assert_eq!(known.len(), 2);
        assert_eq!((s(&known[0], "accountName"), email_of(&known[0])), ("Team".into(), "a@example.com".into()));
        assert_eq!(known[1]["paused"], json!(true));
    }
}

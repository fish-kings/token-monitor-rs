use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde_json::json;
use tm_core::limits::{RefreshScope, normalize_limit_provider};

use super::super::*;
use super::*;
use crate::http::FixtureTransport;
use crate::slot_fetcher::fetch_account_slots;

const GITHUB: &str = "https://api.github.com/copilot_internal/user";
const GITHUB_USER: &str = "https://api.github.com/user";

/// One item per account name; counts the questions macOS would ask.
#[derive(Default)]
struct FakeKeychain {
    items: Mutex<Vec<(String, String, String)>>,
    denied: AtomicBool,
    /// The question stays open while set.
    open: AtomicBool,
    lookups: AtomicUsize,
    asked: AtomicUsize,
}

impl FakeKeychain {
    fn with(items: &[(&str, &str)]) -> Arc<Self> {
        let fake = FakeKeychain::default();
        for (account, value) in items {
            fake.set(account, "1", value);
        }
        Arc::new(fake)
    }

    fn set(&self, account: &str, modified: &str, value: &str) {
        let mut items = self.items.lock().unwrap();
        items.retain(|(a, ..)| a != account);
        items.push((account.into(), modified.into(), value.into()));
    }

    fn find(&self, service: &str, account: &str) -> Option<(String, String, String)> {
        assert_eq!(service, "copilot-cli");
        self.items.lock().unwrap().iter().find(|(a, ..)| a == account).cloned()
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl CliKeychain for FakeKeychain {
    fn modified(&self, service: &str, account: &str) -> anyhow::Result<Option<String>> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        Ok(self.find(service, account).map(|(_, modified, _)| modified))
    }

    fn password(&self, service: &str, account: &str) -> anyhow::Result<Option<Secret>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        while self.open.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        if self.denied.load(Ordering::SeqCst) {
            anyhow::bail!("User canceled the operation.");
        }
        Ok(self.find(service, account).map(|(_, _, value)| Secret::new(value)))
    }
}

struct Home(PathBuf);

impl Home {
    fn new(name: &str, config: &str) -> Self {
        let home = std::env::temp_dir().join(format!("tm-copilot-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".copilot")).unwrap();
        let home = Home(home);
        home.write("config.json", config);
        home
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.0.join(".copilot").join(name), text).unwrap();
    }

    fn env(&self, extra: &[(&str, &str)]) -> Env {
        let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let mut env: Env = extra.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        env.insert(home.into(), self.0.to_string_lossy().into_owned());
        env
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const OCTOCAT: &str = r#"// User settings belong in settings.json.
// This file is managed automatically.
{
  "loggedInUsers": [{ "host": "https://github.com", "login": "octocat", "kind": "githubDotCom" }],
  /* the current one */
  "lastLoggedInUser": { "host": "https://github.com", "login": "octocat" } // "kept"
}"#;
const OCTOCAT_ITEM: &str = "https://github.com:octocat:github";

fn github(login: &str) -> Arc<FixtureTransport> {
    let transport = FixtureTransport::new();
    transport.respond_json(GITHUB, 200, &usage());
    transport.respond_json(GITHUB_USER, 200, &json!({ "login": login, "id": 1 }));
    transport
}

fn usage() -> Value {
    json!({ "copilot_plan": "pro", "quota_snapshots": {
        "premium_interactions": { "entitlement": 300, "remaining": 150, "percent_remaining": 50 } } })
}

fn provider(keychain: &Arc<FakeKeychain>) -> CopilotLimits {
    CopilotLimits { cli: CliLoginReader::with_keychain(keychain.clone()) }
}

/// (url, authorization) of every request.
fn sent(transport: &FixtureTransport) -> Vec<(String, String)> {
    let requests = transport.requests.lock().unwrap();
    let auth = |r: &Request| r.headers.iter().find(|(k, _)| k == "Authorization").map(|(_, v)| v.clone());
    requests.iter().map(|r| (r.url.clone(), auth(r).unwrap_or_default())).collect()
}

#[test]
fn a_cli_login_is_a_connected_account() {
    let home = Home::new("found", OCTOCAT);
    let keychain = FakeKeychain::with(&[(OCTOCAT_ITEM, "gho_cli")]);
    let transport = github("octocat");
    let ctx = ProbeContext::for_test(home.env(&[]), transport.clone());
    let provider = provider(&keychain);
    for _ in 0..3 {
        let rows = fetch_account_slots(&provider, &ProbeOptions::default(), &ctx).unwrap();
        assert_eq!(rows.len(), 1);
        let row = normalize_limit_provider(&rows[0]).unwrap();
        assert_eq!((row.status.as_str(), row.source.as_str(), row.account_name.as_str()), ("ok", "cli", "octocat"));
        assert_eq!(row.account_key, copilot_account_key("octocat", ""));
        assert!(!rows[0].to_string().contains("gho_cli"));
    }
    // One question for the whole run; the token goes to GitHub only.
    assert_eq!(keychain.asked(), 1);
    assert!(
        sent(&transport).iter().all(|(url, auth)| { (url == GITHUB || url == GITHUB_USER) && auth == "token gho_cli" })
    );
}

#[test]
fn a_credential_object_carries_the_token() {
    let home = Home::new("object", OCTOCAT);
    let value = r#"{"token":"gho_object","expiresAt":"2027-01-01T00:00:00Z","accountType":"github"}"#;
    let keychain = FakeKeychain::with(&[(OCTOCAT_ITEM, value)]);
    let ctx = ProbeContext::for_test(home.env(&[]), github("octocat"));
    let reader = CliLoginReader::with_keychain(keychain.clone());
    let CliLogin::Found(_, token) = reader.read(&ctx).unwrap() else { panic!("no login") };
    assert_eq!(token.expose(), "gho_object");
    // A Microsoft account's credential is not a GitHub token.
    keychain.set(OCTOCAT_ITEM, "2", r#"{"token":"eyJ","accountType":"entra"}"#);
    assert_eq!(reader.read(&ctx).unwrap(), CliLogin::None);
}

#[test]
fn no_login_is_not_configured_and_asks_nothing() {
    let keychain = FakeKeychain::with(&[(OCTOCAT_ITEM, "gho_cli")]);
    let configs = [
        "{}",
        r#"{"loggedInUsers":[]}"#,
        // Two users and no current one: not ours to choose.
        r#"{"loggedInUsers":[{"host":"https://github.com","login":"octocat"},{"host":"https://github.com","login":"b"}]}"#,
        r#"{"lastLoggedInUser":{"host":"https://","login":"octocat"}}"#,
        r#"{"lastLoggedInUser":{"login":"octocat"}}"#,
        r#"{"lastLoggedInUser":{"host":"https://github.com","login":"octocat"},
            "loggedInUsers":[{"host":"https://github.com","login":"octocat","kind":"entra"}]}"#,
        // Signed in, but the keychain has no such item.
        r#"{"lastLoggedInUser":{"host":"https://github.com","login":"somebody"}}"#,
    ];
    for (index, config) in configs.iter().enumerate() {
        let home = Home::new(&format!("none-{index}"), config);
        let transport = FixtureTransport::new();
        let ctx = ProbeContext::for_test(home.env(&[]), transport.clone());
        let rows = provider(&keychain).fetch(&ProbeOptions::default(), &ctx).unwrap();
        assert_eq!((rows.len(), &rows[0]["status"]), (1, &json!("notConfigured")), "{config}");
        assert!(sent(&transport).is_empty());
    }
    // No home (a draft check, a saved account's environment): no lookup.
    let before = keychain.lookups.load(Ordering::SeqCst);
    let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
    assert_eq!(CliLoginReader::with_keychain(keychain.clone()).read(&ctx).unwrap(), CliLogin::None);
    assert_eq!(keychain.lookups.load(Ordering::SeqCst), before);
    assert_eq!(keychain.asked(), 0);
}

#[test]
fn a_half_written_config_is_not_a_sign_out() {
    let home = Home::new("broken", r#"{"lastLoggedInUser":"#);
    let ctx = ProbeContext::for_test(home.env(&[]), FixtureTransport::new());
    let error = provider(&FakeKeychain::with(&[])).fetch(&ProbeOptions::default(), &ctx).unwrap_err();
    assert_eq!(error.status, "unavailable");
}

#[test]
fn a_refusal_is_a_state_and_not_a_loop() {
    let home = Home::new("denied", OCTOCAT);
    let keychain = FakeKeychain::with(&[(OCTOCAT_ITEM, "gho_cli")]);
    keychain.denied.store(true, Ordering::SeqCst);
    let transport = github("octocat");
    let mut ctx = ProbeContext::for_test(home.env(&[]), transport.clone());
    let provider = provider(&keychain);
    let mut fetch = |reason: &str| {
        ctx.reason = reason.into();
        normalize_limit_provider(&provider.fetch(&ProbeOptions::default(), &ctx).unwrap()[0]).unwrap()
    };
    for reason in ["startup", "interval", "retry", "interval"] {
        let row = fetch(reason);
        assert_eq!((row.status.as_str(), row.action_required.as_str()), ("unauthorized", "keychainAccess"));
        assert_eq!((row.source.as_str(), row.account_name.as_str()), ("cli", "octocat"));
        assert_eq!(row.account_key, copilot_account_key("octocat", ""));
    }
    assert_eq!(keychain.asked(), 1);
    assert!(sent(&transport).is_empty());
    // A refresh by the user asks once more, and only once.
    fetch("manual");
    assert_eq!(keychain.asked(), 2);
    fetch("interval");
    assert_eq!(keychain.asked(), 2);
    // So does a new login of the CLI.
    keychain.denied.store(false, Ordering::SeqCst);
    keychain.set(OCTOCAT_ITEM, "2", "gho_new");
    let row = fetch("interval");
    assert_eq!((row.status.as_str(), row.action_required.as_str(), keychain.asked()), ("ok", "", 3));
    assert!(sent(&transport).iter().all(|(_, auth)| auth == "token gho_new"));
}

#[test]
fn an_unanswered_question_is_joined_not_repeated() {
    let home = Home::new("open", OCTOCAT);
    let keychain = FakeKeychain::with(&[(OCTOCAT_ITEM, "gho_cli")]);
    keychain.open.store(true, Ordering::SeqCst);
    let mut ctx = ProbeContext::for_test(home.env(&[]), github("octocat"));
    let reader = CliLoginReader::with_keychain(keychain.clone()).with_wait(Duration::from_millis(30));
    assert!(matches!(reader.read(&ctx).unwrap(), CliLogin::NeedsAccess(_)));
    ctx.reason = "manual".into();
    assert!(matches!(reader.read(&ctx).unwrap(), CliLogin::NeedsAccess(_)));
    // A cancelled probe leaves the question open too.
    let cancelled = ProbeContext::for_test(home.env(&[]), github("octocat"));
    cancelled.cancel.cancel("superseded");
    assert!(reader.read(&cancelled).unwrap_err().is_abort());
    keychain.open.store(false, Ordering::SeqCst);
    let reader = reader.with_wait(Duration::from_secs(10));
    assert!(matches!(reader.read(&ctx).unwrap(), CliLogin::Found(..)));
    assert_eq!(keychain.asked(), 1);
}

const TWO_USERS: &str = r#"{
  "loggedInUsers": [
    { "host": "https://github.com", "login": "octocat", "kind": "githubDotCom" },
    { "host": "https://octocorp.ghe.com", "login": "octo_corp", "kind": "proxima" }
  ],
  "lastLoggedInUser": { "host": "https://octocorp.ghe.com", "login": "octo_corp" }
}"#;

#[test]
fn the_current_user_and_its_host_are_used() {
    let home = Home::new("enterprise", TWO_USERS);
    let keychain =
        FakeKeychain::with(&[(OCTOCAT_ITEM, "gho_dotcom"), ("https://octocorp.ghe.com:octo_corp:github", "gho_corp")]);
    let transport = github("octocat");
    transport.respond_json("https://api.octocorp.ghe.com/copilot_internal/user", 200, &usage());
    transport.respond_json("https://api.octocorp.ghe.com/user", 200, &json!({ "login": "octo_corp", "id": 2 }));
    // Another host in the environment or settings never redirects the token.
    let ctx = ProbeContext::for_test(home.env(&[("GITHUB_ENTERPRISE_HOST", "other.ghe.com")]), transport.clone());
    let mut options = ProbeOptions::default();
    options.settings.insert("copilotEnterpriseHost".into(), json!("third.ghe.com"));
    let provider = provider(&keychain);
    let rows = provider.fetch(&options, &ctx).unwrap();
    assert_eq!(rows[0]["accountKey"], copilot_account_key("octo_corp", "octocorp.ghe.com"));
    assert!(
        sent(&transport)
            .iter()
            .all(|(url, auth)| { url.starts_with("https://api.octocorp.ghe.com/") && auth == "token gho_corp" })
    );
    // Switching the CLI's user retires the previous row.
    options.previous_limits = vec![normalize_limit_provider(&rows[0]).unwrap()];
    home.write("config.json", OCTOCAT);
    let rows = provider.fetch(&options, &ctx).unwrap();
    assert_eq!((rows.len(), &rows[0]["accountName"]), (2, &json!("octocat")));
    assert_eq!(rows[1]["accountKey"], copilot_account_key("octo_corp", "octocorp.ghe.com"));
    assert_eq!(rows[1]["removed"], true);
    let dotcom: Vec<_> = sent(&transport).into_iter().filter(|(_, auth)| auth == "token gho_dotcom").collect();
    assert!(!dotcom.is_empty() && dotcom.iter().all(|(url, _)| url == GITHUB || url == GITHUB_USER));
}

#[test]
fn saved_accounts_and_environment_tokens_come_first() {
    let home = Home::new("order", OCTOCAT);
    let keychain = FakeKeychain::with(&[(OCTOCAT_ITEM, "gho_cli")]);
    let provider = provider(&keychain);
    let cli_row = {
        let ctx = ProbeContext::for_test(home.env(&[]), github("octocat"));
        normalize_limit_provider(&provider.fetch(&ProbeOptions::default(), &ctx).unwrap()[0]).unwrap()
    };
    let asked = keychain.asked();
    let live = |rows: &[Value]| rows.iter().filter(|r| r["removed"] != true).cloned().collect::<Vec<_>>();

    // A saved account of the same GitHub user: one row, under the same key.
    let mut saved = ProbeOptions { previous_limits: vec![cli_row.clone()], ..Default::default() };
    saved.settings.insert(
        "copilotAccountSlots".into(),
        json!([{ "id": "s1", "label": "", "enabled": true, "values": { "copilotApiToken": "gho_saved" } }]),
    );
    let transport = github("octocat");
    let ctx = ProbeContext::for_test(home.env(&[]), transport.clone());
    let rows = fetch_account_slots(&provider, &saved, &ctx).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((&rows[0]["accountKey"], &rows[0]["source"]), (&json!(cli_row.account_key), &json!("api")));
    assert!(sent(&transport).iter().all(|(_, auth)| auth == "token gho_saved"));

    // Another user's token in the environment: the CLI row is retired.
    let mut options = ProbeOptions { previous_limits: vec![cli_row.clone()], ..Default::default() };
    let transport = github("hubot");
    let ctx = ProbeContext::for_test(home.env(&[("COPILOT_API_TOKEN", "gho_env")]), transport.clone());
    let rows = fetch_account_slots(&provider, &options, &ctx).unwrap();
    assert_eq!((live(&rows).len(), &rows[0]["accountName"]), (1, &json!("hubot")));
    assert!(rows.iter().any(|r| r["removed"] == true && r["accountKey"] == json!(cli_row.account_key)));
    assert!(sent(&transport).iter().all(|(_, auth)| auth == "token gho_env"));

    // A legacy profile, too, and a draft check never sees the CLI.
    options.settings.insert("copilotProfiles".into(), json!({ "a": { "token": "gho_profile" } }));
    let ctx = ProbeContext::for_test(home.env(&[]), github("hubot"));
    assert_eq!(live(&provider.fetch(&options, &ctx).unwrap()).len(), 1);
    let mut draft = ProbeContext::for_test(home.env(&[]), github("hubot"));
    draft.credential_probe = true;
    assert_eq!(provider.fetch(&ProbeOptions::default(), &draft).unwrap()[0]["status"], "notConfigured");
    assert_eq!(keychain.asked(), asked);
}

#[test]
fn a_rejected_token_reads_like_any_bad_token() {
    let home = Home::new("expired", OCTOCAT);
    let provider = provider(&FakeKeychain::with(&[(OCTOCAT_ITEM, "gho_old")]));
    for (code, status) in [(401, "unauthorized"), (403, "unauthorized"), (404, "unavailable")] {
        let transport = FixtureTransport::new();
        transport.respond_json(GITHUB, code, &json!({}));
        let ctx = ProbeContext::for_test(home.env(&[]), transport);
        let rows = provider.fetch(&ProbeOptions::default(), &ctx).unwrap();
        assert_eq!((&rows[0]["status"], &rows[0]["source"]), (&json!(status), &json!("cli")));
        assert_eq!(rows[0]["accountName"], "octocat");
        assert_eq!(rows[0].get("actionRequired"), None);
    }
}

#[test]
fn signing_out_and_scoped_refreshes() {
    let home = Home::new("scope", OCTOCAT);
    let provider = provider(&FakeKeychain::with(&[(OCTOCAT_ITEM, "gho_cli")]));
    let ctx = ProbeContext::for_test(home.env(&[]), github("octocat"));
    let key = copilot_account_key("octocat", "");
    let mut options = ProbeOptions::default();
    let scope = |key: &str| Some(RefreshScope { account_key: key.into(), ..RefreshScope::provider("copilot") });
    options.refresh_scope = scope(&key);
    assert_eq!(provider.fetch(&options, &ctx).unwrap()[0]["accountKey"], key);
    options.refresh_scope = scope("sha256:other");
    assert!(provider.fetch(&options, &ctx).unwrap().is_empty());
    options.refresh_scope = None;
    options.previous_limits = vec![
        normalize_limit_provider(&json!({ "provider": "copilot", "accountKey": key, "source": "cli", "status": "ok" }))
            .unwrap(),
    ];
    home.write("config.json", "{}");
    let rows = provider.fetch(&options, &ctx).unwrap();
    assert_eq!((&rows[0]["status"], &rows[1]["removed"]), (&json!("notConfigured"), &json!(true)));
    assert_eq!(rows[1]["accountKey"], key);
}

#[test]
fn a_plaintext_login_needs_no_keychain() {
    let config = r#"{ "lastLoggedInUser": { "host": "https://github.com", "login": "octocat" }, "TOKENS" }"#;
    for tokens in [
        r#""authTokens": { "https://github.com:octocat:github": { "token": "gho_file" } }"#,
        r#""authTokens": { "https://github.com:octocat:github": "gho_file" }"#,
        r#""copilotTokens": { "https://github.com:octocat": "gho_file" }"#,
    ] {
        let home = Home::new("plaintext", &config.replace(r#""TOKENS""#, tokens));
        let ctx = ProbeContext::for_test(home.env(&[]), FixtureTransport::new());
        let token = |keychain: &Arc<FakeKeychain>| match CliLoginReader::with_keychain(keychain.clone()).read(&ctx) {
            Ok(CliLogin::Found(_, token)) => token.expose().to_string(),
            other => panic!("{other:?}"),
        };
        assert_eq!(token(&FakeKeychain::with(&[])), "gho_file");
        // The keychain wins unless the CLI is told to keep plain text.
        let keychain = FakeKeychain::with(&[(OCTOCAT_ITEM, "gho_keychain")]);
        assert_eq!(token(&keychain), "gho_keychain");
        home.write("settings.json", r#"{ "storeTokenPlaintext": true } // set by hand"#);
        assert_eq!(token(&keychain), "gho_file");
        assert_eq!(keychain.asked(), 1);
    }
}

#[test]
fn copilot_home_moves_the_folder() {
    let home = Home::new("moved", "{}");
    let moved = home.0.join("elsewhere");
    std::fs::create_dir_all(&moved).unwrap();
    std::fs::write(moved.join("config.json"), OCTOCAT).unwrap();
    let env = home.env(&[("COPILOT_HOME", Path::new(&moved).to_str().unwrap())]);
    let reader = CliLoginReader::with_keychain(FakeKeychain::with(&[(OCTOCAT_ITEM, "gho_cli")]));
    let ctx = ProbeContext::for_test(env, FixtureTransport::new());
    assert!(matches!(reader.read(&ctx).unwrap(), CliLogin::Found(..)));
}

#[test]
fn comments_go_and_strings_stay() {
    let text = "// a\n{\"u\": \"https://x\", /* b */ \"q\": \"\\\"// no\"} // c";
    let json: Value = serde_json::from_str(&strip_json_comments(text)).unwrap();
    assert_eq!(json, json!({ "u": "https://x", "q": "\"// no" }));
}

#[test]
fn debug_output_has_no_token() {
    let account = Account { token: "gho_secret".into(), ..Default::default() };
    let profile = Profile { id: "p".into(), account, enabled: true };
    let user = CliUser { login: "octocat".into(), host: "github.com".into(), raw_host: "https://github.com".into() };
    let login = CliLogin::Found(user, Secret::new("gho_secret"));
    let read = Read::Value(Secret::new("gho_secret"));
    assert!(!format!("{profile:?} {login:?} {read:?}").contains("gho_secret"));
}

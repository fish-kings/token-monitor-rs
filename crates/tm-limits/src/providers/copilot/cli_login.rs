//! The GitHub Copilot CLI's own login, read-only.
//!
//! A deliberate difference from upstream, which never looks at it (user
//! decision, 2026-12-25; `docs/PORTING_PLAN.md`). It covers the Copilot CLI
//! only: no IDE's `github-copilot/apps.json`, no `gh` login.
//!
//! What the CLI stores (checked against 1.0.129):
//! - `$COPILOT_HOME|~/.copilot/config.json`, JSON with `//` comment lines:
//!   `lastLoggedInUser: { host, login }` is the current user and
//!   `loggedInUsers: [{ host, login, kind }]` the roster. `host` is a URL
//!   (`https://github.com`).
//! - The token in the system keychain: service `copilot-cli`, one item per
//!   user, account `<host>:<login>:github`. The value has not been looked at,
//!   so both shapes the CLI's code knows are accepted: the bare token, or a
//!   credential object `{ token, expiresAt, accountType }`.
//! - Without a keychain (or with `storeTokenPlaintext`), the same keys in
//!   `config.json` under `authTokens`, or `copilotTokens`.
//!
//! macOS may ask the user before the token is read. The read therefore runs
//! once per item revision on its own thread and is kept in memory only: a
//! probe that is cancelled or times out leaves the question open for the next
//! probe to join, and a refusal is remembered until the user refreshes or the
//! CLI writes the item again. The modification date that decides this is an
//! attribute, which is read without asking.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{COPILOT_DEFAULT_HOST, normalized_enterprise_host};
use crate::Env;
use crate::credentials::{Secret, sources};
use crate::error::ProbeError;
use crate::provider::ProbeContext;
use crate::providers::group_b_util::clean_secret_str;
use crate::providers::helpers::env_text;

const KEYCHAIN_SERVICE: &str = "copilot-cli";
/// The reasons a person asked for this refresh: they may be asked again.
const USER_REFRESH_REASONS: [&str; 2] = ["manual", "account-panel"];
/// How long the macOS question may stay open before the read is given up.
const QUESTION_TIMEOUT: Duration = Duration::from_secs(300);
/// How long one probe waits for the answer, and what it keeps for the network.
const PROBE_WAIT: Duration = Duration::from_secs(90);
const NETWORK_RESERVE: Duration = Duration::from_secs(30);

/// The two keychain reads, so tests never reach a real keychain.
pub trait CliKeychain: Send + Sync {
    /// An opaque revision stamp; `None` when there is no such item. Must not
    /// ask the user anything.
    fn modified(&self, service: &str, account: &str) -> anyhow::Result<Option<String>>;
    /// The item's value. May ask the user; `Err` when refused or unanswered.
    fn password(&self, service: &str, account: &str) -> anyhow::Result<Option<Secret>>;
}

struct SystemKeychain;

impl CliKeychain for SystemKeychain {
    fn modified(&self, service: &str, account: &str) -> anyhow::Result<Option<String>> {
        sources::mac_keychain_item_modified(service, account)
    }

    fn password(&self, service: &str, account: &str) -> anyhow::Result<Option<Secret>> {
        sources::mac_keychain_account_password(service, account, QUESTION_TIMEOUT)
    }
}

/// The CLI's current user. `host` is the normalized GitHub host the token
/// belongs to, and the only one it may be sent to.
#[derive(Debug, Clone, PartialEq)]
pub struct CliUser {
    pub login: String,
    pub host: String,
    /// The host exactly as the CLI wrote it (part of its token keys).
    raw_host: String,
}

impl CliUser {
    /// The CLI's names for this user's token, current one first.
    fn token_keys(&self) -> [String; 2] {
        let base = format!("{}:{}", self.raw_host, self.login);
        [format!("{base}:github"), base]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CliLogin {
    /// The CLI has no usable GitHub login here.
    None,
    Found(CliUser, Secret),
    /// There is a login, but macOS has not allowed it to be read.
    NeedsAccess(CliUser),
}

#[derive(Debug, Clone, PartialEq)]
struct Item {
    account: String,
    modified: String,
}

#[derive(Debug)]
enum Read {
    Pending,
    Value(Secret),
    Refused,
}

#[derive(Default)]
struct Shared {
    entry: Mutex<Option<(Item, Read)>>,
    settled: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Option<(Item, Read)>> {
        self.entry.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Reads the login and remembers the answer for this app run.
pub struct CliLoginReader {
    keychain: Arc<dyn CliKeychain>,
    shared: Arc<Shared>,
    wait: Duration,
}

impl CliLoginReader {
    pub fn system() -> Self {
        Self::with_keychain(Arc::new(SystemKeychain))
    }

    pub fn with_keychain(keychain: Arc<dyn CliKeychain>) -> Self {
        CliLoginReader { keychain, shared: Arc::default(), wait: PROBE_WAIT }
    }

    #[cfg(test)]
    pub fn with_wait(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }

    pub fn read(&self, ctx: &ProbeContext) -> Result<CliLogin, ProbeError> {
        let login = self.look_up(ctx)?;
        if login == CliLogin::None {
            self.forget();
        }
        Ok(login)
    }

    /// Drop a token whose login is gone.
    fn forget(&self) {
        let mut entry = self.shared.lock();
        if matches!(entry.as_ref(), Some((_, Read::Value(_)))) {
            *entry = None;
        }
    }

    fn look_up(&self, ctx: &ProbeContext) -> Result<CliLogin, ProbeError> {
        let Some(config) = read_document(&ctx.env, "config.json")? else { return Ok(CliLogin::None) };
        let Some(user) = current_user(&config) else { return Ok(CliLogin::None) };
        let plaintext = plaintext_token(&config, &user);
        if let Some(token) = &plaintext
            && stores_plaintext(&ctx.env, &config)
        {
            return Ok(CliLogin::Found(user, token.clone()));
        }
        for account in user.token_keys() {
            let modified = self
                .keychain
                .modified(KEYCHAIN_SERVICE, &account)
                .map_err(|_| ProbeError::unavailable("Copilot CLI login could not be looked up"))?;
            let Some(modified) = modified else { continue };
            return match self.password(Item { account, modified }, ctx)? {
                Some(Some(value)) => Ok(match credential_token(value.expose()) {
                    Some(token) => CliLogin::Found(user, token),
                    None => CliLogin::None,
                }),
                Some(None) => Ok(CliLogin::NeedsAccess(user)),
                None => Ok(CliLogin::None),
            };
        }
        Ok(plaintext.map_or(CliLogin::None, |token| CliLogin::Found(user, token)))
    }

    /// The item's value: `None` when it is gone, `Some(None)` when it may not
    /// be read (refused, or not answered yet).
    fn password(&self, item: Item, ctx: &ProbeContext) -> Result<Option<Option<Secret>>, ProbeError> {
        let mut may_ask_again = USER_REFRESH_REASONS.contains(&ctx.reason.as_str());
        let mut started = false;
        let budget = ctx
            .deadline
            .map(|at| at.saturating_duration_since(Instant::now()).saturating_sub(NETWORK_RESERVE))
            .map_or(self.wait, |left| left.min(self.wait));
        let give_up = Instant::now() + budget;
        let mut entry = self.shared.lock();
        loop {
            match entry.as_ref() {
                // Never a second question while one is open, whatever it is for.
                Some((_, Read::Pending)) => {
                    may_ask_again = false;
                    let now = Instant::now();
                    if now >= give_up {
                        return Ok(Some(None));
                    }
                    let slice = (give_up - now).min(Duration::from_millis(100));
                    entry = self.shared.settled.wait_timeout(entry, slice).unwrap_or_else(PoisonError::into_inner).0;
                    ctx.cancel.check()?;
                    continue;
                }
                Some((known, Read::Value(value))) if *known == item => return Ok(Some(Some(value.clone()))),
                Some((known, Read::Refused)) if *known == item && !may_ask_again => return Ok(Some(None)),
                // Our own read settled without an entry: the item is gone.
                None if started => return Ok(None),
                _ => {}
            }
            ctx.cancel.check()?;
            started = true;
            *entry = Some((item.clone(), Read::Pending));
            let (keychain, shared, item) = (self.keychain.clone(), self.shared.clone(), item.clone());
            let spawned = std::thread::Builder::new().name("copilot-cli-login".into()).spawn(move || {
                let value = keychain.password(KEYCHAIN_SERVICE, &item.account);
                *shared.lock() = match value {
                    Ok(Some(value)) => Some((item, Read::Value(value))),
                    Ok(None) => None,
                    Err(_) => Some((item, Read::Refused)),
                };
                shared.settled.notify_all();
            });
            if spawned.is_err() {
                *entry = None;
                return Err(ProbeError::unavailable("could not start a keychain read"));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The CLI's files
// ---------------------------------------------------------------------------

/// `$COPILOT_HOME`, else `~/.copilot`. Only the probe's own environment
/// counts: one without a home (a saved account's, a draft check's) has no CLI.
fn copilot_home(env: &Env) -> Option<PathBuf> {
    let home = || env_text(env, if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    env_text(env, "COPILOT_HOME").map(PathBuf::from).or_else(|| Some(PathBuf::from(home()?).join(".copilot")))
}

/// One of the CLI's JSON files. An unreadable one is an error, not a
/// sign-out: the CLI may be writing it.
fn read_document(env: &Env, name: &str) -> Result<Option<Value>, ProbeError> {
    let Some(path) = copilot_home(env).map(|dir| dir.join(name)) else { return Ok(None) };
    // Dotfile managers link this file; the reader itself follows no link.
    let Ok(path) = std::fs::canonicalize(path) else { return Ok(None) };
    let unreadable = || ProbeError::unavailable("Copilot CLI configuration could not be read");
    let Some(text) =
        sources::read_text_credential_file(&path, "Copilot CLI configuration", None).map_err(|_| unreadable())?
    else {
        return Ok(None);
    };
    let json = strip_json_comments(text.expose());
    if json.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&json).map(Some).map_err(|_| unreadable())
}

/// JSON without `//` and `/* */` comments (strings are left alone).
fn strip_json_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('/', Some('/')) => {
                while chars.peek().is_some_and(|c| *c != '\n') {
                    chars.next();
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut previous = ' ';
                for c in chars.by_ref() {
                    if previous == '*' && c == '/' {
                        break;
                    }
                    previous = c;
                }
                out.push(' ');
            }
            _ => {
                in_string = c == '"';
                out.push(c);
            }
        }
    }
    out
}

fn user_of(value: &Value) -> Option<CliUser> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let (login, raw_host) = (text("login")?, text("host")?);
    // Microsoft accounts are not GitHub logins.
    if text("kind").is_some_and(|kind| kind.eq_ignore_ascii_case("entra")) {
        return None;
    }
    let host = normalized_enterprise_host(raw_host);
    // The default host must be named, never assumed for an unreadable one.
    let named = host != COPILOT_DEFAULT_HOST || raw_host.to_lowercase().contains(COPILOT_DEFAULT_HOST);
    let valid = host.starts_with(|c: char| c.is_ascii_alphanumeric())
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'));
    (named && valid).then(|| CliUser { login: login.into(), host, raw_host: raw_host.into() })
}

/// `lastLoggedInUser`, with its roster entry's kind; without one, the only
/// user of the roster. Several users and no current one is no answer.
fn current_user(config: &Value) -> Option<CliUser> {
    let roster = config.get("loggedInUsers").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    match config.get("lastLoggedInUser").filter(|v| v.is_object()) {
        Some(last) => {
            let listed =
                roster.iter().find(|u| u.get("host") == last.get("host") && u.get("login") == last.get("login"));
            user_of(listed.unwrap_or(last))
        }
        None => match roster {
            [only] => user_of(only),
            _ => None,
        },
    }
}

fn stores_plaintext(env: &Env, config: &Value) -> bool {
    let on = |document: &Value| document.get("storeTokenPlaintext") == Some(&Value::Bool(true));
    on(config) || read_document(env, "settings.json").ok().flatten().is_some_and(|settings| on(&settings))
}

fn plaintext_token(config: &Value, user: &CliUser) -> Option<Secret> {
    ["authTokens", "copilotTokens"].iter().find_map(|map| {
        let tokens = config.get(*map)?;
        user.token_keys().iter().find_map(|key| match tokens.get(key)? {
            Value::String(text) => credential_token(text),
            object => object_token(object),
        })
    })
}

/// The GitHub token in a stored value: the value itself, or a credential
/// object's `token`.
fn credential_token(text: &str) -> Option<Secret> {
    if text.trim_start().starts_with('{') {
        return object_token(&serde_json::from_str(text).ok()?);
    }
    Some(clean_secret_str(text)).filter(|t| !t.is_empty()).map(Secret::new)
}

fn object_token(object: &Value) -> Option<Secret> {
    if object.get("accountType").and_then(Value::as_str).is_some_and(|kind| kind.eq_ignore_ascii_case("entra")) {
        return None;
    }
    object.get("token").and_then(Value::as_str).map(clean_secret_str).filter(|t| !t.is_empty()).map(Secret::new)
}

#[cfg(test)]
#[path = "cli_login_tests.rs"]
mod tests;

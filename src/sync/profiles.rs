//! Saved Hub connections (upstream `src/electron/hubProfiles.js`:
//! `initializeHubProfiles`, `prepareHubProfilePatch`).
//!
//! Upstream keeps each profile's shared secret in `settings.json`; the
//! rewrite keeps it in its credential store (`hub.profiles.<id>.secret`, see
//! [`super::secrets`]), so a profile change returns the secret moves to run
//! off the UI thread ([`SecretOp`]) instead of copying secrets in settings.

use crate::settings::sync::{HubMode, HubProfile, SyncSettings};

/// `hubProfileAction`
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileAction {
    /// Save the connection form over the active profile.
    Save {
        name: String,
    },
    /// Save the connection form as a new profile.
    Add {
        name: String,
    },
    Select(String),
    Delete(String),
}

/// A credential-store step of a profile change, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretOp {
    /// Store (or clear) the connected Hub's secret.
    SetClient(Option<String>),
    /// Store (or clear) a profile's secret.
    SetProfile(String, Option<String>),
    /// Copy the connected Hub's secret into a profile.
    ClientToProfile(String),
    /// Connect with a profile's secret.
    ProfileToClient(String),
    RemoveProfile(String),
}

/// `randomUUID()`: a lowercase v4 UUID.
pub fn random_uuid() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        // Ids are not secrets; the clock keeps them unique enough.
        let n = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default().to_le_bytes();
        b[..8].copy_from_slice(&n);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// `endpoint(url)`: the URL's host with port.
fn endpoint(url: &str) -> String {
    SyncSettings::endpoint_host(url)
}

/// `initializeHubProfiles`: adopt the live connection as a profile when no
/// active profile names it.
pub fn initialize(settings: &mut SyncSettings, device_id: &Option<String>) -> Vec<SecretOp> {
    if !settings.active_hub_profile_id.is_empty() || settings.hub_url.trim().is_empty() {
        return Vec::new();
    }
    let device = device_id.clone().unwrap_or_default();
    if let Some(existing) =
        settings.hub_profiles.iter().find(|p| p.hub_url == settings.hub_url && p.device_id == device)
    {
        settings.active_hub_profile_id = existing.id.clone();
        return Vec::new();
    }
    let id = random_uuid();
    settings.hub_profiles.push(HubProfile {
        id: id.clone(),
        name: endpoint(&settings.hub_url),
        hub_url: settings.hub_url.clone(),
        device_id: device,
    });
    settings.active_hub_profile_id = id.clone();
    vec![SecretOp::ClientToProfile(id)]
}

fn connect(settings: &mut SyncSettings, device_id: &mut Option<String>, profile: &HubProfile) {
    settings.active_hub_profile_id = profile.id.clone();
    settings.hub_mode = HubMode::Client;
    settings.hub_url = profile.hub_url.clone();
    *device_id = Some(profile.device_id.clone()).filter(|d| !d.trim().is_empty());
}

/// `prepareHubProfilePatch` for one action. `typed_secret` is the secret
/// field's new value (`None` when left untouched). The connection form's
/// URL and Device ID are already in `settings` / `device_id`.
pub fn apply(
    settings: &mut SyncSettings,
    device_id: &mut Option<String>,
    action: ProfileAction,
    typed_secret: Option<String>,
) -> Result<Vec<SecretOp>, &'static str> {
    let before = SyncSettings::hub_base(&settings.hub_url);
    let ops = match action {
        ProfileAction::Select(id) => {
            let profile = settings.hub_profiles.iter().find(|p| p.id == id).cloned().ok_or("hub_profile_not_found")?;
            connect(settings, device_id, &profile);
            vec![SecretOp::ProfileToClient(id)]
        }
        ProfileAction::Delete(id) => {
            let index = settings.hub_profiles.iter().position(|p| p.id == id).ok_or("hub_profile_not_found")?;
            settings.hub_profiles.remove(index);
            let mut ops = vec![SecretOp::RemoveProfile(id.clone())];
            if id == settings.active_hub_profile_id {
                match settings.hub_profiles.first().cloned() {
                    Some(next) => {
                        connect(settings, device_id, &next);
                        ops.push(SecretOp::ProfileToClient(next.id));
                    }
                    None => {
                        settings.active_hub_profile_id.clear();
                        settings.hub_mode = HubMode::Client;
                        settings.hub_url.clear();
                        ops.push(SecretOp::SetClient(None));
                    }
                }
            }
            ops
        }
        ProfileAction::Save { name } => save_profile(settings, device_id, false, name, typed_secret)?,
        ProfileAction::Add { name } => save_profile(settings, device_id, true, name, typed_secret)?,
    };
    if SyncSettings::hub_base(&settings.hub_url) != before {
        settings.last_posted_device_id.clear();
    }
    Ok(ops)
}

/// `save` / `add`: the connection form as a profile.
fn save_profile(
    settings: &mut SyncSettings,
    device_id: &mut Option<String>,
    adding: bool,
    name: String,
    typed_secret: Option<String>,
) -> Result<Vec<SecretOp>, &'static str> {
    let hub_url = settings.hub_url.trim().to_string();
    if !SyncSettings::valid_hub_url(&hub_url) {
        return Err("invalid_hub_url");
    }
    let host = endpoint(&hub_url);
    let existing =
        if adding { None } else { settings.hub_profiles.iter().position(|p| p.id == settings.active_hub_profile_id) };
    let id = existing.map(|i| settings.hub_profiles[i].id.clone()).unwrap_or_else(random_uuid);
    let name: String = name.trim().chars().take(120).collect();
    let profile = HubProfile {
        id: id.clone(),
        name: if name.trim().is_empty() { host } else { name.trim().to_string() },
        hub_url: hub_url.clone(),
        device_id: device_id.clone().unwrap_or_default(),
    };
    match existing {
        Some(i) => settings.hub_profiles[i] = profile,
        None => settings.hub_profiles.push(profile),
    }
    settings.active_hub_profile_id = id.clone();
    settings.hub_url = hub_url;
    Ok(match typed_secret.filter(|s| !s.trim().is_empty()) {
        Some(secret) => vec![SecretOp::SetClient(Some(secret.clone())), SecretOp::SetProfile(id, Some(secret))],
        None if adding => vec![SecretOp::SetClient(None), SecretOp::SetProfile(id, None)],
        None => vec![SecretOp::ClientToProfile(id)],
    })
}

/// Returning to client mode reconnects as the active Hub's own identity.
pub fn on_enter_client(settings: &mut SyncSettings, device_id: &mut Option<String>) -> Vec<SecretOp> {
    let Some(active) = settings.hub_profiles.iter().find(|p| p.id == settings.active_hub_profile_id).cloned() else {
        return Vec::new();
    };
    connect(settings, device_id, &active);
    vec![SecretOp::ProfileToClient(active.id)]
}

/// Run secret moves (blocking: call from a background thread).
pub fn run(ops: &[SecretOp]) -> anyhow::Result<()> {
    use super::secrets::{self, HubSecret};
    for op in ops {
        match op {
            SecretOp::SetClient(value) => secrets::write(HubSecret::Client, value.as_deref())?,
            SecretOp::SetProfile(id, value) => secrets::write_profile(id, value.as_deref())?,
            SecretOp::ClientToProfile(id) => {
                let secret = secrets::read(HubSecret::Client);
                secrets::write_profile(id, secret.as_ref().map(|s| s.expose()))?;
            }
            SecretOp::ProfileToClient(id) => {
                let secret = secrets::read_profile(id);
                secrets::write(HubSecret::Client, secret.as_ref().map(|s| s.expose()))?;
            }
            SecretOp::RemoveProfile(id) => secrets::write_profile(id, None)?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> SyncSettings {
        SyncSettings { hub_mode: HubMode::Client, hub_url: "http://hub-a:17321".into(), ..SyncSettings::default() }
    }

    #[::core::prelude::v1::test]
    fn initialize_adopts_the_live_connection() {
        let mut s = settings();
        let ops = initialize(&mut s, &Some("mbp".into()));
        assert_eq!(s.hub_profiles.len(), 1);
        assert_eq!(s.hub_profiles[0].name, "hub-a:17321");
        assert_eq!(s.active_hub_profile_id, s.hub_profiles[0].id);
        assert_eq!(ops, vec![SecretOp::ClientToProfile(s.active_hub_profile_id.clone())]);
        assert!(initialize(&mut s, &Some("mbp".into())).is_empty());
        assert_eq!(random_uuid().len(), 36);
    }

    #[::core::prelude::v1::test]
    fn add_select_and_delete() {
        let mut s = settings();
        let mut device = Some("mbp".into());
        initialize(&mut s, &device);
        let first = s.active_hub_profile_id.clone();
        s.hub_url = "https://hub-b.example".into();
        let ops =
            apply(&mut s, &mut device, ProfileAction::Add { name: " Work ".into() }, Some("sekret".into())).unwrap();
        let second = s.active_hub_profile_id.clone();
        assert_ne!(first, second);
        assert_eq!(s.hub_profiles[1].name, "Work");
        assert_eq!(ops[0], SecretOp::SetClient(Some("sekret".into())));
        let ops = apply(&mut s, &mut device, ProfileAction::Select(first.clone()), None).unwrap();
        assert_eq!(s.hub_url, "http://hub-a:17321");
        assert_eq!(ops, vec![SecretOp::ProfileToClient(first.clone())]);
        assert!(s.last_posted_device_id.is_empty());
        let ops = apply(&mut s, &mut device, ProfileAction::Delete(first.clone()), None).unwrap();
        assert_eq!(s.active_hub_profile_id, second);
        assert_eq!(s.hub_url, "https://hub-b.example");
        assert_eq!(ops, vec![SecretOp::RemoveProfile(first), SecretOp::ProfileToClient(second.clone())]);
        let ops = apply(&mut s, &mut device, ProfileAction::Save { name: String::new() }, None).unwrap();
        assert_eq!(s.hub_profiles[0].name, "hub-b.example");
        assert_eq!(ops, vec![SecretOp::ClientToProfile(second)]);
        s.hub_url = "ftp://x".into();
        assert_eq!(
            apply(&mut s, &mut device, ProfileAction::Save { name: String::new() }, None),
            Err("invalid_hub_url")
        );
    }
}

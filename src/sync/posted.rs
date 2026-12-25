//! `lastPostedDeviceId`: cleaning up after a renamed Device ID.
//!
//! The first post under a new ID deletes the record this app left behind
//! under the old one, or the device would count twice. That deletes data
//! unasked, so the ID kept here is only ever one this app posted itself, and
//! it is good for one destination only.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::settings::sync::{HubMode, SyncSettings};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where posts go under `settings`: the connected Hub or the hosted one.
/// Local mode has none, and iCloud retires its old identities itself.
pub(super) fn destination(settings: &SyncSettings) -> Option<String> {
    match settings.hub_mode {
        HubMode::Client if settings.hub_url.trim().is_empty() => None,
        HubMode::Client => Some(tm_sync::client::hub_base(&settings.hub_url)),
        HubMode::Host => Some("host".into()),
        HubMode::Local | HubMode::Icloud => None,
    }
}

/// `prepareHubProfilePatch`'s last step: another mode or Hub drops the ID, as
/// it may name somebody else's device there.
pub(crate) fn forget_if_moved(before: &SyncSettings, next: &mut SyncSettings) {
    let base = |s: &SyncSettings| tm_sync::client::hub_base(&s.hub_url);
    if before.hub_mode != next.hub_mode || base(before) != base(next) {
        next.last_posted_device_id.clear();
    }
}

/// What this app last posted to one destination. Shared by the runtimes that
/// follow each other there, so a post still under way during a rename is
/// waited for and then cleaned up.
pub(super) struct Posted {
    pub(super) destination: String,
    /// One post at a time.
    gate: Mutex<()>,
    last: Mutex<String>,
}

impl Posted {
    pub(super) fn new(destination: String, last: &str) -> Arc<Self> {
        Arc::new(Posted { destination, gate: Mutex::new(()), last: Mutex::new(last.trim().to_string()) })
    }

    pub(super) fn last(&self) -> String {
        lock(&self.last).clone()
    }

    /// Runs `post` for `id`, handing it the ID to delete first, if any. It
    /// answers whether the record was accepted; only then is `id` the last
    /// one posted. `None`: the runtime that asked is over, nothing was sent.
    pub(super) fn post(&self, id: &str, live: &AtomicBool, post: impl FnOnce(Option<&str>) -> bool) -> Option<bool> {
        let _gate = lock(&self.gate);
        if id.is_empty() || !live.load(Ordering::SeqCst) {
            return None;
        }
        let last = self.last();
        let accepted = post(Some(last.as_str()).filter(|last| !last.is_empty() && *last != id));
        if accepted {
            *lock(&self.last) = id.to_string();
        }
        Some(accepted)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use serde_json::{Value, json};
    use tm_limits::error::ProbeError;
    use tm_limits::http::{Request, Response, Transport};
    use tm_sync::client::uploader::SyncUploader;
    use tm_sync::client::{HubEndpoint, SharedTransport, default_transport};

    use super::super::{ingest_into_host, iso, post_to_hub};
    use super::*;
    use crate::views::devices::now_ms;

    /// A loopback Hub in a temporary directory.
    struct Fixture {
        hub: Arc<tm_hub::HubHandle>,
        dir: PathBuf,
        live: AtomicBool,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("tm-rs-posted-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let config = tm_hub::HubConfig {
                host: "127.0.0.1".into(),
                port: 0,
                secret: "fixture".into(),
                data_path: dir.join("hub.sqlite"),
                ..tm_hub::HubConfig::default()
            };
            let hub = Arc::new(tm_hub::Hub::start(config).unwrap());
            // Somebody else's device: never touched.
            hub.ingest(&record("other")).unwrap();
            Fixture { hub, dir, live: AtomicBool::new(true) }
        }

        fn ids(&self) -> Vec<String> {
            let stats = self.hub.get_stats();
            let mut ids: Vec<String> =
                stats["devices"].as_array().unwrap().iter().map(|d| d["deviceId"].as_str().unwrap().into()).collect();
            ids.sort();
            ids
        }

        /// One post as the client runtime does it (its own uploader each
        /// time, like the runtime a rename starts).
        fn upload(&self, posted: &Posted, transport: &dyn Transport, id: &str) -> Option<bool> {
            let url = format!("http://127.0.0.1:{}", self.hub.local_addr().port());
            let endpoint = HubEndpoint::new(&url, Some("fixture"));
            let mut uploader = SyncUploader::new();
            post_to_hub(posted, &self.live, &mut uploader, transport, &endpoint, &record(id), &|| (false, None))
                .map(|r| r.is_ok())
        }

        fn ingest(&self, posted: &Posted, id: &str) -> Option<bool> {
            ingest_into_host(posted, &self.live, &self.hub, &record(id)).map(|r| r.is_ok())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.hub.stop();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn record(id: &str) -> Value {
        json!({ "deviceId": id, "updatedAt": iso(now_ms()), "today": { "totalTokens": 1 },
            "month": { "totalTokens": 1 }, "allTime": { "totalTokens": 1 } })
    }

    /// The real client, with the methods sent and one of them refused.
    struct Spy {
        inner: SharedTransport,
        sent: Mutex<Vec<String>>,
        refuse: Option<&'static str>,
    }

    impl Spy {
        fn new(refuse: Option<&'static str>) -> Self {
            Spy { inner: default_transport(), sent: Mutex::default(), refuse }
        }

        fn deletions(&self) -> Vec<String> {
            let sent = std::mem::take(&mut *lock(&self.sent));
            sent.iter()
                .filter_map(|s| s.strip_prefix("DELETE "))
                .map(|u| u.rsplit('/').next().unwrap().into())
                .collect()
        }
    }

    impl Transport for Spy {
        fn execute(&self, request: &Request, timeout: Duration) -> Result<Response, ProbeError> {
            lock(&self.sent).push(format!("{} {}", request.method, request.url));
            if self.refuse == Some(request.method.as_str()) {
                return Err(ProbeError::unavailable("refused"));
            }
            self.inner.execute(request, timeout)
        }
    }

    #[::core::prelude::v1::test]
    fn a_client_rename_deletes_only_its_own_former_record() {
        let f = Fixture::new("client");
        let spy = Spy::new(None);
        let posted = Posted::new("hub".into(), "");
        // The first post ever, and the same ID again: nothing to clean up.
        assert_eq!(f.upload(&posted, &spy, "a"), Some(true));
        assert_eq!(f.upload(&posted, &spy, "a"), Some(true));
        assert!(spy.deletions().is_empty());
        assert_eq!(f.upload(&posted, &spy, "b"), Some(true));
        assert_eq!((spy.deletions(), posted.last()), (vec!["a".to_string()], "b".into()));
        assert_eq!(f.ids(), ["b", "other"]);
        // Back again, once `b` was posted.
        assert_eq!(f.upload(&posted, &spy, "a"), Some(true));
        assert_eq!((spy.deletions(), f.ids()), (vec!["b".to_string()], vec!["a".to_string(), "other".into()]));
        // Twice, or there and back, without a post in between: only what was
        // posted counts. The quit in between leaves just the saved ID.
        let after_restart = Posted::new("hub".into(), &posted.last());
        assert_eq!(f.upload(&after_restart, &spy, "a"), Some(true));
        assert!(spy.deletions().is_empty());
        assert_eq!(f.upload(&after_restart, &spy, "d"), Some(true));
        assert_eq!((spy.deletions(), f.ids()), (vec!["a".to_string()], vec!["d".to_string(), "other".into()]));
        // Quit after the post, before the ID was saved: a harmless repeat.
        let unsaved = Posted::new("hub".into(), "a");
        assert_eq!(f.upload(&unsaved, &spy, "d"), Some(true));
        assert_eq!((spy.deletions(), f.ids()), (vec!["a".to_string()], vec!["d".to_string(), "other".into()]));
    }

    #[::core::prelude::v1::test]
    fn client_failures() {
        let f = Fixture::new("client-failures");
        let posted = Posted::new("hub".into(), "");
        assert_eq!(f.upload(&posted, &Spy::new(None), "a"), Some(true));
        // The upload fails: `a` stays the one to clean up, and is retried.
        assert_eq!(f.upload(&posted, &Spy::new(Some("POST")), "b"), Some(false));
        assert_eq!((posted.last().as_str(), f.ids()), ("a", vec!["other".to_string()]));
        assert_eq!(f.upload(&posted, &Spy::new(None), "b"), Some(true));
        // The cleanup fails: logged, and the upload goes on.
        assert_eq!(f.upload(&posted, &Spy::new(Some("DELETE")), "c"), Some(true));
        assert_eq!((posted.last().as_str(), f.ids()), ("c", vec!["b".to_string(), "c".into(), "other".into()]));
        // The connection is over: neither.
        f.live.store(false, Ordering::SeqCst);
        let spy = Spy::new(None);
        assert_eq!(f.upload(&posted, &spy, "d"), None);
        assert!(lock(&spy.sent).is_empty() && posted.last() == "c");
    }

    #[::core::prelude::v1::test]
    fn a_host_rename_deletes_in_process_and_a_failure_stops_the_ingest() {
        let f = Fixture::new("host");
        let posted = Posted::new("host".into(), "");
        for id in ["a", "a", "b"] {
            assert_eq!(f.ingest(&posted, id), Some(true));
        }
        assert_eq!((posted.last().as_str(), f.ids()), ("b", vec!["b".to_string(), "other".into()]));
        f.hub.stop().unwrap();
        assert_eq!(f.ingest(&posted, "c"), Some(false));
        assert_eq!(posted.last(), "b");
    }

    /// The old runtime's upload lands after the rename.
    #[::core::prelude::v1::test]
    fn a_post_under_way_during_a_rename_is_cleaned_up() {
        let posted = Posted::new("hub".into(), "");
        let live = Arc::new(AtomicBool::new(true));
        let (started_tx, started) = channel();
        let (finish, finish_rx) = channel::<()>();
        let old = std::thread::spawn({
            let (posted, live) = (posted.clone(), live.clone());
            move || {
                posted.post("a", &live, |_| {
                    started_tx.send(()).unwrap();
                    finish_rx.recv().unwrap();
                    true
                })
            }
        });
        started.recv().unwrap();
        live.store(false, Ordering::SeqCst);
        let new = std::thread::spawn({
            let posted = posted.clone();
            move || {
                let mut former = None;
                posted.post("b", &AtomicBool::new(true), |f| {
                    former = f.map(String::from);
                    true
                });
                former
            }
        });
        finish.send(()).unwrap();
        assert_eq!(old.join().unwrap(), Some(true));
        assert_eq!(new.join().unwrap().as_deref(), Some("a"));
        // What the old runtime still had queued is dropped.
        assert_eq!(posted.post("a", &live, |_| panic!("posted")), None);
        assert_eq!(posted.last(), "b");
    }

    /// Upstream `hubProfiles.test.js`: switching drops the cleanup, editing in
    /// place keeps it.
    #[::core::prelude::v1::test]
    fn another_destination_forgets_the_id() {
        use crate::sync::profiles::{ProfileAction, apply, initialize};
        let client = |url: &str| SyncSettings {
            hub_mode: HubMode::Client,
            hub_url: url.into(),
            last_posted_device_id: "laptop".into(),
            ..SyncSettings::default()
        };
        let home = client("http://home.tail.example:17321");
        let after = |mut next: SyncSettings| {
            next.last_posted_device_id = "laptop".into();
            forget_if_moved(&home, &mut next);
            assert_eq!(next.last_posted_device_id.is_empty(), destination(&home) != destination(&next));
            next.last_posted_device_id
        };
        assert_eq!(after(home.clone()), "laptop", "a rename in place");
        assert_eq!(after(client("HTTP://HOME.TAIL.EXAMPLE:17321/")), "laptop", "the same address");
        for url in ["http://home.tail.example:17322", "https://home.tail.example:17321", "http://worker.example", ""] {
            assert_eq!(after(client(url)), "", "{url}");
        }
        assert_eq!(after(client("http://home.tail.example:17321/sub")), "");
        for mode in [HubMode::Host, HubMode::Local, HubMode::Icloud] {
            assert_eq!(after(SyncSettings { hub_mode: mode, ..home.clone() }), "");
        }
        let https = client("https://worker.example");
        let mut next = client("https://WORKER.example:443/");
        forget_if_moved(&https, &mut next);
        assert_eq!(next.last_posted_device_id, "laptop");

        // Saved Hubs: selecting or removing the connected one moves on.
        let mut device = Some("laptop".to_string());
        let mut s = home.clone();
        initialize(&mut s, &device);
        let first = s.active_hub_profile_id.clone();
        s.hub_url = "https://worker.example".into();
        apply(&mut s, &mut device, ProfileAction::Add { name: String::new() }, None).unwrap();
        let second = s.active_hub_profile_id.clone();
        for action in [ProfileAction::Select(first.clone()), ProfileAction::Delete(second.clone())] {
            let mut s = s.clone();
            s.last_posted_device_id = "laptop".into();
            apply(&mut s, &mut device, action, None).unwrap();
            assert_eq!(s.last_posted_device_id, "");
        }
        s.last_posted_device_id = "laptop".into();
        apply(&mut s, &mut device, ProfileAction::Delete(first), None).unwrap();
        assert_eq!(s.last_posted_device_id, "laptop", "removing another Hub");
    }
}

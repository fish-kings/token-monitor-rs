//! Project identity for session paths (upstream `src/shared/projectRoot.js`
//! and `projectIdentity()` / `spellProjectPath()` in `sessionMetadata.js`).
//!
//! A linked git worktree resolves to its repository through the worktree
//! git dir's `commondir`, so Projects (grouped by label) does not split one
//! repository per worktree; submodules (no `commondir`) stay separate.
//! Resolved mappings persist in `<data dir>/rs-project-roots.json` (same
//! format as upstream's `project-roots.json`, which belongs to the installed
//! app and is never written) because a deleted worktree no longer proves its
//! repository.
//!
//! Only a decoded path becomes an identity: sessions without a
//! `project_path` keep whatever the scan gave them.

use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use serde::de::{Deserializer, MapAccess, Visitor};
use sha2::{Digest, Sha256};
use tm_core::usage::Period;

pub const FILE_NAME: &str = "rs-project-roots.json";
/// `MAX_REMEMBERED`.
pub const MAX_REMEMBERED: usize = 2000;

/// `hashKey(...parts)`: `sha256:<hex>` over each part followed by NUL.
pub fn hash_key(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part.as_bytes());
        hash.update([0u8]);
    }
    let digest = hash.finalize();
    format!("sha256:{}", digest.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

fn is_windows_spelling(normalized: &str) -> bool {
    let b = normalized.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/') || normalized.starts_with("//")
}

fn is_root(normalized: &str) -> bool {
    let b = normalized.as_bytes();
    normalized == "/" || (b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/')
}

/// `normalizeProjectPath`: forward slashes, no trailing slash (except a
/// root), lower-cased for Windows spellings.
pub fn normalize_project_path(value: &str) -> String {
    let mut normalized = value.trim().replace('\\', "/");
    if normalized.is_empty() {
        return normalized;
    }
    let windows = is_windows_spelling(&normalized);
    if !is_root(&normalized) {
        normalized = normalized.trim_end_matches('/').to_string();
    }
    if windows { normalized.to_lowercase() } else { normalized }
}

/// `spellProjectPath`: `(spelled, normalized, is_root)`.
pub fn spell_project_path(value: &str) -> (String, String, bool) {
    let spelled = value.trim().replace('\\', "/");
    let normalized = normalize_project_path(&spelled);
    let root = is_root(&normalized);
    let spelled = if root { spelled } else { spelled.trim_end_matches('/').to_string() };
    (spelled, normalized, root)
}

/// A project's stable id and display label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectIdentity {
    /// `hashKey('project', normalizedRoot)`.
    pub id: String,
    pub label: String,
}

/// Lexical `path.resolve(base, rel)`.
fn resolve(base: &Path, rel: &str) -> PathBuf {
    let rel = Path::new(rel);
    let joined = if rel.is_absolute() { rel.to_path_buf() } else { base.join(rel) };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `linkedWorktreeRoot`: `Some(root)` when the directory's git status is
/// known (a worktree's repository, or the directory itself), `None` when
/// unknown (missing dir, submodule, pruned worktree).
pub fn linked_worktree_root(dir: &Path) -> Option<PathBuf> {
    let git = dir.join(".git");
    let meta = std::fs::symlink_metadata(&git).ok()?;
    if !meta.is_file() {
        return Some(dir.to_path_buf());
    }
    let text = std::fs::read_to_string(&git).ok()?;
    let Some(pointer) = text.lines().find_map(|l| l.strip_prefix("gitdir:")).map(str::trim) else {
        return Some(dir.to_path_buf());
    };
    let git_dir = resolve(dir, pointer);
    let common = std::fs::read_to_string(git_dir.join("commondir")).ok()?;
    let common = resolve(&git_dir, common.trim());
    Some(if common.file_name().is_some_and(|n| n == ".git") {
        common.parent().map(Path::to_path_buf).unwrap_or(common)
    } else {
        common
    })
}

/// Ordered `{ key: root }` map (insertion order decides eviction).
struct OrderedRoots(Vec<(String, String)>);

impl<'de> serde::Deserialize<'de> for OrderedRoots {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OrderedRoots;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OrderedRoots, A::Error> {
                let mut out = Vec::new();
                while let Some((k, v)) = map.next_entry::<String, serde_json::Value>()? {
                    if let serde_json::Value::String(root) = v {
                        out.retain(|(key, _): &(String, String)| *key != k);
                        out.push((k, root));
                    }
                }
                Ok(OrderedRoots(out))
            }
        }
        d.deserialize_map(V)
    }
}

fn read_roots(file: &Path) -> Vec<(String, String)> {
    std::fs::read(file)
        .ok()
        .and_then(|b| serde_json::from_slice::<OrderedRoots>(&b).ok())
        .map(|r| r.0)
        .unwrap_or_default()
}

fn write_roots(file: &Path, roots: &[(String, String)]) -> std::io::Result<()> {
    let body: Vec<String> = roots
        .iter()
        .map(|(k, v)| format!("{}:{}", serde_json::Value::from(k.as_str()), serde_json::Value::from(v.as_str())))
        .collect();
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, format!("{{{}}}\n", body.join(",")))?;
    std::fs::rename(&tmp, file)
}

struct ResolverState {
    remembered: Option<Vec<(String, String)>>,
    unsaved: bool,
}

/// `createProjectRootResolver`. Thread-safe; share one per process.
pub struct ProjectRootResolver {
    cache_file: PathBuf,
    state: Mutex<ResolverState>,
}

impl ProjectRootResolver {
    /// `cache_file` is normally `<shared data dir>/rs-project-roots.json`.
    pub fn new(cache_file: PathBuf) -> Self {
        Self { cache_file, state: Mutex::new(ResolverState { remembered: None, unsaved: false }) }
    }

    /// Under the shared data dir.
    pub fn in_data_dir(data_dir: &Path) -> Self {
        Self::new(data_dir.join(FILE_NAME))
    }

    fn remember(&self, state: &mut ResolverState, key: &str, root: &str) {
        let map = state.remembered.get_or_insert_with(|| read_roots(&self.cache_file));
        if map.iter().any(|(k, v)| k == key && v == root) && !state.unsaved {
            return;
        }
        // Another process may have recorded worktrees since this one loaded.
        for (k, v) in read_roots(&self.cache_file) {
            if !map.iter().any(|(key, _)| *key == k) {
                map.push((k, v));
            }
        }
        map.retain(|(k, _)| k != key);
        map.push((key.to_string(), root.to_string()));
        while map.len() > MAX_REMEMBERED {
            map.remove(0);
        }
        state.unsaved = write_roots(&self.cache_file, map).is_err();
    }

    /// `resolveProjectRoot(dir, key)`: the repository for a worktree, the
    /// remembered root when the worktree is gone, else `dir`.
    pub fn resolve(&self, dir: &str, key: &str) -> String {
        if dir.is_empty() {
            return dir.to_string();
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match linked_worktree_root(Path::new(dir)) {
            None => {
                let map = state.remembered.get_or_insert_with(|| read_roots(&self.cache_file));
                map.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()).unwrap_or_else(|| dir.to_string())
            }
            Some(root) => {
                let root = root.to_string_lossy().into_owned();
                if root != dir {
                    self.remember(&mut state, key, &root);
                }
                root
            }
        }
    }

    /// `projectIdentity(path)`: `None` for an empty path.
    pub fn project_identity(&self, path: &str) -> Option<ProjectIdentity> {
        let (spelled, normalized, _) = spell_project_path(path);
        if normalized.is_empty() {
            return None;
        }
        let (spelled, normalized, root) = spell_project_path(&self.resolve(&spelled, &normalized));
        let label = if root {
            if normalized == "/" { "/".to_string() } else { format!("{}:\\", normalized[..1].to_uppercase()) }
        } else {
            spelled.rsplit('/').next().unwrap_or("").to_string()
        };
        Some(ProjectIdentity { id: hash_key(&["project", &normalized]), label })
    }

    /// Apply identities to every session with a decoded `project_path`:
    /// `project_key` becomes the identity hash and `project_label` the
    /// repository label (the scan's label when the identity has none).
    /// Resolution is cached per path within the call.
    pub fn apply_to_period(&self, period: &mut Period) {
        let mut cache: Vec<(String, Option<ProjectIdentity>)> = Vec::new();
        for session in period.sessions.values_mut() {
            let path = session.project_path.trim();
            if path.is_empty() {
                continue;
            }
            let identity = match cache.iter().find(|(p, _)| p == path) {
                Some((_, id)) => id.clone(),
                None => {
                    let id = self.project_identity(path);
                    cache.push((path.to_string(), id.clone()));
                    id
                }
            };
            if let Some(identity) = identity {
                session.project_key = identity.id;
                if !identity.label.is_empty() {
                    session.project_label = identity.label;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::usage::Session;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-roots-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn spelling_and_hash() {
        assert_eq!(normalize_project_path("C:\\Users\\Me\\App\\"), "c:/users/me/app");
        assert_eq!(normalize_project_path("/srv/app//"), "/srv/app");
        assert_eq!(spell_project_path("C:\\"), ("C:/".to_string(), "c:/".to_string(), true));
        // Matches upstream hashKey('project', '/srv/app').
        assert_eq!(
            hash_key(&["project", "/srv/app"]),
            "sha256:d6224140dfc1a0306002e930e67baaf979a57a6c06580a16881350ce03ec0ca8"
        );
    }

    #[test]
    fn worktree_resolves_and_is_remembered() {
        let base = tmp("wt");
        let repo = base.join("app");
        std::fs::create_dir_all(repo.join(".git/worktrees/fix")).unwrap();
        std::fs::write(repo.join(".git/worktrees/fix/commondir"), "../..\n").unwrap();
        let wt = base.join("worktrees/fix");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", repo.join(".git/worktrees/fix").display())).unwrap();
        // A submodule: .git file without commondir.
        let sub = base.join("sub");
        std::fs::create_dir_all(base.join("app/.git/modules/sub")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join(".git"), "gitdir: ../app/.git/modules/sub\n").unwrap();

        let cache = base.join("data").join(FILE_NAME);
        let r = ProjectRootResolver::new(cache.clone());
        let wt_s = wt.to_string_lossy().into_owned();
        let repo_s = repo.to_string_lossy().into_owned();
        assert_eq!(r.resolve(&wt_s, &wt_s), repo_s);
        assert_eq!(r.resolve(&repo_s, &repo_s), repo_s);
        let sub_s = sub.to_string_lossy().into_owned();
        assert_eq!(r.resolve(&sub_s, &sub_s), sub_s);
        let id_wt = r.project_identity(&wt_s).unwrap();
        let id_repo = r.project_identity(&format!("{repo_s}/")).unwrap();
        assert_eq!(id_wt, id_repo);
        assert_eq!(id_wt.label, "app");

        // The worktree is deleted: a fresh resolver remembers it.
        std::fs::remove_dir_all(&wt).unwrap();
        let r2 = ProjectRootResolver::new(cache);
        assert_eq!(r2.resolve(&wt_s, &wt_s), repo_s);

        let mut period = Period::default();
        period.sessions.insert(
            "codex:1".into(),
            Session { project_path: wt_s.clone(), project_label: "fix".into(), ..Default::default() },
        );
        period.sessions.insert("codex:2".into(), Session { project_label: "opaque".into(), ..Default::default() });
        r2.apply_to_period(&mut period);
        assert_eq!(period.sessions["codex:1"].project_label, "app");
        assert_eq!(period.sessions["codex:1"].project_key, id_repo.id);
        assert_eq!(period.sessions["codex:2"].project_label, "opaque");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn root_labels() {
        let r = ProjectRootResolver::new(std::env::temp_dir().join("tm-unused-roots.json"));
        assert_eq!(r.project_identity("/").unwrap().label, "/");
        assert_eq!(r.project_identity("   "), None);
    }
}

//! The held store: what `file_hold` puts aside instead of deleting it.
//!
//! Each hold is a folder `held/<id>/` in the data directory with a `manifest.json` (where every
//! item came from, when, and who held it) and the items themselves under `files/`. A move on
//! the same volume is a rename; across volumes it is copy, verify, remove. Nothing here deletes
//! anything except [`HeldStore::empty`], which only the owner's own decision calls.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};

use crate::undo;

pub const DIR: &str = "held";
pub const MANIFEST: &str = "manifest.json";
const FILES: &str = "files";
/// Held items are kept this long before the owner is offered to empty them.
pub const KEEP_DAYS: i64 = 30;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// One hold: the items put aside together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub id: String,
    /// RFC 3339.
    pub at: String,
    /// The job or desk wake that held them, or `owner`.
    #[serde(default)]
    pub by: String,
    /// Why, in the model's words (data, shown as written).
    #[serde(default)]
    pub why: String,
    pub items: Vec<HeldItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldItem {
    /// Where it was, absolute.
    pub original: String,
    /// Its name under `files/`.
    pub stored: String,
    #[serde(default)]
    pub dir: bool,
    #[serde(default)]
    pub size: u64,
    /// When it went back (RFC 3339).
    #[serde(default)]
    pub restored_at: Option<String>,
}

impl Manifest {
    /// Items still in the store.
    pub fn kept(&self) -> impl Iterator<Item = &HeldItem> {
        self.items.iter().filter(|item| item.restored_at.is_none())
    }
}

/// How one item fared when it was to go back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restored {
    pub path: String,
    /// `None` when it went back; otherwise why not (`occupied`, `missing`, `failed`).
    pub skipped: Option<String>,
}

pub struct HeldStore {
    dir: PathBuf,
}

impl HeldStore {
    /// The store under `data_root/held`.
    pub fn new(data_root: &Path) -> Self {
        Self { dir: data_root.join(DIR) }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Moves `paths` into a new hold. Every path must exist. Returns the manifest of what was
    /// held; an item that could not be moved stays where it was and is named in the error list.
    pub fn hold(
        &self,
        paths: &[PathBuf],
        by: &str,
        why: &str,
    ) -> Result<(Manifest, Vec<(PathBuf, String)>), String> {
        let (id, folder) = self.new_folder().map_err(|e| format!("cannot create the hold: {e}"))?;
        let mut manifest = Manifest {
            id,
            at: chrono::Local::now().to_rfc3339(),
            by: by.to_owned(),
            why: why.to_owned(),
            items: Vec::new(),
        };
        let mut failed = Vec::new();
        for (n, path) in paths.iter().enumerate() {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "item".to_owned());
            let stored = format!("{:03}-{name}", n + 1);
            let meta = match fs::symlink_metadata(path) {
                Ok(meta) => meta,
                Err(error) => {
                    failed.push((path.clone(), format!("cannot read it: {error}")));
                    continue;
                }
            };
            let size = undo::size_of(path);
            manifest.items.push(HeldItem {
                original: path.display().to_string(),
                stored: stored.clone(),
                dir: meta.is_dir(),
                size,
                restored_at: None,
            });
            // Listed before it moves: a crash in between leaves an entry whose file is still
            // where it was, which a restore skips.
            if let Err(error) = self.save(&manifest) {
                manifest.items.pop();
                failed.push((path.clone(), format!("cannot write the manifest: {error}")));
                continue;
            }
            if let Err(error) = undo::move_path(path, &folder.join(FILES).join(&stored)) {
                manifest.items.pop();
                let _ = self.save(&manifest);
                failed.push((path.clone(), error.to_string()));
            }
        }
        if manifest.items.is_empty() {
            let _ = fs::remove_dir_all(&folder);
        }
        Ok((manifest, failed))
    }

    fn new_folder(&self) -> io::Result<(String, PathBuf)> {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        loop {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed) % 1000;
            let id = format!("{stamp}-{n:03}");
            let folder = self.dir.join(&id);
            if !folder.exists() {
                fs::create_dir_all(folder.join(FILES))?;
                return Ok((id, folder));
            }
        }
    }

    fn save(&self, manifest: &Manifest) -> io::Result<()> {
        let path = self.dir.join(&manifest.id).join(MANIFEST);
        let bytes = serde_json::to_vec_pretty(manifest).map_err(io::Error::other)?;
        let temporary = path.with_extension("json.tmp");
        fs::write(&temporary, bytes)?;
        fs::rename(&temporary, &path)
    }

    /// Every hold, newest first. A hold whose manifest does not parse is skipped.
    pub fn list(&self) -> Vec<Manifest> {
        let Ok(entries) = fs::read_dir(&self.dir) else { return Vec::new() };
        let mut all: Vec<Manifest> = entries
            .flatten()
            .filter_map(|entry| {
                let text = fs::read_to_string(entry.path().join(MANIFEST)).ok()?;
                serde_json::from_str::<Manifest>(&text).ok()
            })
            .filter(|manifest| !manifest.items.is_empty())
            .collect();
        all.sort_by(|a, b| b.at.cmp(&a.at).then(b.id.cmp(&a.id)));
        all
    }

    /// One hold, if `id` names one. Only plain ids are looked up.
    pub fn get(&self, id: &str) -> Option<Manifest> {
        if !plain_id(id) {
            return None;
        }
        let text = fs::read_to_string(self.dir.join(id).join(MANIFEST)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Puts the items of hold `id` back where they were (those in `only`, or all). An item
    /// whose place is taken again stays held.
    pub fn restore(&self, id: &str, only: Option<&[String]>) -> Result<Vec<Restored>, String> {
        let mut manifest = self.get(id).ok_or_else(|| format!("no hold {id}"))?;
        let folder = self.dir.join(id).join(FILES);
        let mut out = Vec::new();
        for item in manifest.items.iter_mut() {
            if item.restored_at.is_some() {
                continue;
            }
            if only.is_some_and(|only| !only.iter().any(|p| p == &item.original)) {
                continue;
            }
            let original = PathBuf::from(&item.original);
            let stored = folder.join(&item.stored);
            let skipped = if !stored.exists() {
                // Never moved (a crash between listing and moving): it is still in place.
                if original.exists() {
                    item.restored_at = Some(chrono::Local::now().to_rfc3339());
                    None
                } else {
                    Some("missing".to_owned())
                }
            } else if original.exists() {
                Some("occupied".to_owned())
            } else {
                match undo::move_path(&stored, &original) {
                    Ok(()) => {
                        item.restored_at = Some(chrono::Local::now().to_rfc3339());
                        None
                    }
                    Err(error) => {
                        tracing::warn!(%error, path = %original.display(), "cannot restore");
                        Some("failed".to_owned())
                    }
                }
            };
            out.push(Restored { path: item.original.clone(), skipped });
        }
        self.save(&manifest).map_err(|e| format!("cannot update the manifest: {e}"))?;
        Ok(out)
    }

    /// Deletes hold `id` for good and returns the bytes freed. The owner's decision only.
    pub fn empty(&self, id: &str) -> Result<u64, String> {
        let manifest = self.get(id).ok_or_else(|| format!("no hold {id}"))?;
        let bytes: u64 = manifest.kept().map(|item| item.size).sum();
        fs::remove_dir_all(self.dir.join(id)).map_err(|e| format!("cannot empty the hold: {e}"))?;
        Ok(bytes)
    }

    /// Whether `path` is inside the store (the tools never hold or move what is held).
    pub fn contains(&self, path: &Path) -> bool {
        let dir = undo::absolute(&self.dir);
        undo::absolute(path).starts_with(dir)
    }

    /// Where a held item is kept.
    pub fn stored_path(&self, id: &str, stored: &str) -> PathBuf {
        self.dir.join(id).join(FILES).join(stored)
    }
}

/// Days since a hold was made, by the local clock.
pub fn age_days(manifest: &Manifest, now: chrono::DateTime<chrono::FixedOffset>) -> i64 {
    chrono::DateTime::parse_from_rfc3339(&manifest.at).map(|at| (now - at).num_days()).unwrap_or(0)
}

fn plain_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hold_moves_items_aside_and_restores_them_unless_the_place_is_taken() {
        let temp = tempfile::tempdir().expect("temp dir");
        let home = temp.path().join("home");
        fs::create_dir_all(home.join("폴더")).expect("dirs");
        fs::write(home.join("견적서.pdf"), b"pdf").expect("file");
        fs::write(home.join("폴더").join("a.txt"), b"a").expect("file");
        let store = HeldStore::new(&temp.path().join("data"));
        let (manifest, failed) = store
            .hold(
                &[home.join("견적서.pdf"), home.join("폴더"), home.join("없음.txt")],
                "job-1",
                "duplicates",
            )
            .expect("hold");
        assert_eq!(manifest.items.len(), 2);
        assert_eq!(failed.len(), 1, "a missing path is reported, not held");
        assert!(!home.join("견적서.pdf").exists() && !home.join("폴더").exists());
        assert!(manifest.items[1].dir);
        assert_eq!(store.list().len(), 1);
        assert!(store.contains(&store.stored_path(&manifest.id, &manifest.items[0].stored)));

        fs::write(home.join("견적서.pdf"), b"new").expect("taken again");
        let restored = store.restore(&manifest.id, None).expect("restore");
        assert_eq!(restored[0].skipped.as_deref(), Some("occupied"));
        assert_eq!(restored[1].skipped, None);
        assert_eq!(fs::read(home.join("폴더").join("a.txt")).expect("back"), b"a");
        assert_eq!(fs::read(home.join("견적서.pdf")).expect("kept"), b"new");
        let again = store.get(&manifest.id).expect("manifest");
        assert_eq!(again.kept().count(), 1);

        assert_eq!(store.empty(&manifest.id).expect("empty"), 3);
        assert!(store.list().is_empty());
        assert!(store.get("../x").is_none());
    }
}

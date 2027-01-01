use super::{Files, SnapshotOptions};
use crate::{digest, errors::*, manifest::hash_valid};
use dataviz_service_core::ServiceResult;
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};
use tempfile::{NamedTempFile, TempDir};
use uuid::Uuid;

pub(super) fn create_directory(dir: &Path) -> ServiceResult<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir).map_err(io)
}
fn ensure_directory(dir: &Path, private: bool) -> ServiceResult<()> {
    create_directory(dir)?;
    let meta = fs::symlink_metadata(dir).map_err(io)?;
    if !meta.is_dir() || meta.is_symlink() {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & (if private { 0o077 } else { 0o022 }) != 0 {
            return Err(invalid());
        }
    }
    #[cfg(not(unix))]
    let _ = private;
    Ok(())
}
fn file(path: &Path) -> ServiceResult<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && !m.is_symlink() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if m.nlink() != 1 {
                    return Err(invalid());
                }
            }
            Ok(Some(m))
        }
        Ok(_) => Err(invalid()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(e)),
    }
}
fn lock(path: PathBuf) -> ServiceResult<File> {
    file(&path)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(io)
}
struct Entry {
    path: PathBuf,
    digest: String,
    bytes: u64,
    used: SystemTime,
}
pub(super) struct Index {
    _guard: File,
    root: PathBuf,
    owner: String,
    epoch: String,
}
impl Index {
    pub fn open(o: &SnapshotOptions, tenant: &str) -> ServiceResult<Self> {
        ensure_directory(&o.staging_directory, false)?;
        let root = o.staging_directory.join("verified-rust-v1");
        ensure_directory(&root, true)?;
        let guard = lock(root.join("index.lock"))?;
        let start = Instant::now();
        loop {
            match guard.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if start.elapsed() < Duration::from_secs(10) => {
                    std::thread::sleep(Duration::from_millis(2))
                }
                Err(TryLockError::WouldBlock) => return Err(deadline()),
                Err(e) => return Err(io(e)),
            }
        }
        let owner = digest(tenant.as_bytes());
        let path = root.join(format!("{owner}.generation"));
        let epoch = if let Some(m) = file(&path)? {
            if m.len() != 32 {
                return Err(invalid());
            }
            let token = fs::read_to_string(path).map_err(io)?;
            if !token.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(invalid());
            }
            token
        } else {
            "0".repeat(32)
        };
        Ok(Self {
            _guard: guard,
            root,
            owner,
            epoch,
        })
    }
    pub fn generation(&self) -> String {
        self.epoch.clone()
    }
    fn path(&self, hash: &str, bytes: u64) -> PathBuf {
        self.root
            .join(format!("{}-{}-{hash}-{bytes}", self.owner, self.epoch))
    }
    fn handle(&self, hash: &str) -> ServiceResult<File> {
        if !hash_valid(hash) {
            return Err(invalid());
        }
        lock(self.root.join(format!("{}.lock", &hash[..3])))
    }
    fn entries(&self) -> ServiceResult<Vec<Entry>> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(&self.root).map_err(io)? {
            let e = entry.map_err(io)?;
            if !e.file_type().map_err(io)?.is_dir() {
                continue;
            }
            let Some(name) = e.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let parts = name.split('-').collect::<Vec<_>>();
            let [owner, epoch, hash, size] = parts.as_slice() else {
                continue;
            };
            if !hash_valid(owner)
                || !hash_valid(hash)
                || epoch.len() != 32
                || !epoch.bytes().all(|b| b.is_ascii_hexdigit())
            {
                continue;
            }
            let Ok(bytes) = size.parse::<u64>() else {
                continue;
            };
            let used = match file(&e.path().join("verified"))? {
                Some(marker) => marker.modified().map_err(io)?,
                None => SystemTime::UNIX_EPOCH,
            };
            entries.push(Entry {
                path: e.path(),
                digest: (*hash).to_owned(),
                bytes,
                used,
            })
        }
        Ok(entries)
    }
    fn remove_idle(&self, e: &Entry) -> ServiceResult<bool> {
        let handle = self.handle(&e.digest)?;
        match handle.try_lock() {
            Ok(()) => (),
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(e) => return Err(io(e)),
        }
        let mut paths = Vec::new();
        for item in fs::read_dir(&e.path).map_err(io)? {
            let item = item.map_err(io)?;
            let name = item.file_name();
            let name = name.to_str().ok_or_else(invalid)?;
            if name != "verified"
                && !name
                    .strip_prefix("part-")
                    .and_then(|s| s.strip_suffix(".parquet"))
                    .is_some_and(|s| s.parse::<usize>().is_ok())
            {
                return Err(invalid());
            }
            file(&item.path())?.ok_or_else(invalid)?;
            paths.push(item.path())
        }
        paths.sort_by_key(|path| !path.ends_with("verified"));
        for path in paths {
            fs::remove_file(path).map_err(io)?
        }
        fs::remove_dir(&e.path).map_err(io)?;
        Ok(true)
    }
    pub fn revoke(&self) -> ServiceResult<()> {
        let mut pending = NamedTempFile::new_in(&self.root).map_err(io)?;
        pending
            .write_all(Uuid::new_v4().simple().to_string().as_bytes())
            .map_err(io)?;
        pending
            .persist(self.root.join(format!("{}.generation", self.owner)))
            .map_err(io)?;
        for entry in self.entries()? {
            if entry
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.starts_with(&self.owner))
            {
                self.remove_idle(&entry)?;
            }
        }
        Ok(())
    }
    pub fn get(&self, hash: &str, bytes: u64, count: usize) -> ServiceResult<Option<Files>> {
        let path = self.path(hash, bytes);
        if !path.try_exists().map_err(io)? {
            return Ok(None);
        }
        ensure_directory(&path, true)?;
        let marker = path.join("verified");
        let Some(m) = file(&marker)? else {
            self.remove_idle(&Entry {
                path,
                digest: hash.to_owned(),
                bytes,
                used: SystemTime::UNIX_EPOCH,
            })?;
            return Ok(None);
        };
        let handle = self.handle(hash)?;
        handle.try_lock_shared().map_err(io)?;
        if m.len() != 64 || fs::read_to_string(&marker).map_err(io)? != hash {
            return Err(invalid());
        }
        File::options()
            .write(true)
            .open(&marker)
            .map_err(io)?
            .set_modified(SystemTime::now())
            .map_err(io)?;
        let paths = (0..count)
            .map(|i| path.join(format!("part-{i}.parquet")))
            .collect::<Vec<_>>();
        for p in &paths {
            file(p)?.ok_or_else(invalid)?;
        }
        Ok(Some(Files {
            _dir: None,
            _lease: Some(handle),
            paths,
        }))
    }
    pub fn put(
        &self,
        o: &SnapshotOptions,
        hash: &str,
        bytes: u64,
        dir: TempDir,
        paths: Vec<PathBuf>,
    ) -> ServiceResult<Files> {
        if let Some(found) = self.get(hash, bytes, paths.len())? {
            return Ok(found);
        }
        let mut entries = self.entries()?;
        let mut used = entries
            .iter()
            .try_fold(0u64, |n, e| n.checked_add(e.bytes).ok_or_else(invalid))?;
        let mut count = entries.len();
        entries.sort_by_key(|e| e.used);
        for e in entries {
            if used <= o.max_disk_cache_bytes - bytes && count < o.max_disk_cache_entries {
                break;
            }
            if self.remove_idle(&e)? {
                used -= e.bytes;
                count -= 1
            }
        }
        let occupied = self.path(hash, bytes).try_exists().map_err(io)?;
        if occupied || used > o.max_disk_cache_bytes - bytes || count >= o.max_disk_cache_entries {
            return Ok(Files {
                _dir: Some(dir),
                _lease: None,
                paths,
            });
        }
        fs::write(dir.path().join("verified"), hash.as_bytes()).map_err(io)?;
        fs::rename(dir.path(), self.path(hash, bytes)).map_err(io)?;
        let _ = dir.keep();
        self.get(hash, bytes, paths.len())?.ok_or_else(invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_left_half_deleted_by_a_crash_is_replaced() {
        let parent = tempfile::tempdir().unwrap();
        let staging = parent.path().join("snapshots");
        drop(crate::snapshots::private_directory(&staging).unwrap());
        let options = SnapshotOptions {
            staging_directory: staging.clone(),
            ..Default::default()
        };
        let index = Index::open(&options, "tenant").unwrap();
        let store = |name: &str| {
            let hash = digest(name.as_bytes());
            let dir = crate::snapshots::private_directory(&staging).unwrap();
            let part = dir.path().join("part-0.parquet");
            fs::write(&part, name).unwrap();
            index.put(&options, &hash, 1, dir, vec![part]).unwrap();
            index.path(&hash, 1)
        };
        for emptied in [false, true] {
            let damaged = store("damaged");
            fs::remove_file(damaged.join("verified")).unwrap();
            if emptied {
                fs::remove_file(damaged.join("part-0.parquet")).unwrap();
            }
            assert!(store("other").join("verified").exists());
            assert!(index.get(&digest(b"damaged"), 1, 1).unwrap().is_none());
            assert!(!damaged.exists());
            assert!(store("damaged").join("verified").exists());
            fs::remove_file(damaged.join("verified")).unwrap();
            index.revoke().unwrap();
            assert!(!damaged.exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_new_staging_directory_is_accepted_whatever_the_umask() {
        use std::os::unix::fs::PermissionsExt;
        let parent = tempfile::tempdir().unwrap();
        let staging = parent.path().join("work/snapshots");
        drop(crate::snapshots::private_directory(&staging).unwrap());
        assert_eq!(
            fs::metadata(&staging).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let options = SnapshotOptions {
            staging_directory: staging,
            ..Default::default()
        };
        assert!(Index::open(&options, "tenant").is_ok());
    }
}

use std::io::Read;
use std::path::{Component, Path, PathBuf};

use dataviz_service_core::{ServiceError, ServiceResult};
use sha2::{Digest, Sha256};

use crate::errors::from_io;

pub fn same_path(left: &Path, right: &Path) -> bool {
    left.components().count() == right.components().count() && is_within(left, right)
}

pub fn is_within(path: &Path, root: &Path) -> bool {
    let mut parts = path.components();
    for component in root.components() {
        match parts.next() {
            Some(found) if same_component(found, component) => {}
            _ => return false,
        }
    }
    true
}

fn same_component(left: Component<'_>, right: Component<'_>) -> bool {
    if cfg!(windows) {
        let left = left.as_os_str().to_string_lossy();
        let right = right.as_os_str().to_string_lossy();
        left.eq_ignore_ascii_case(&right)
    } else {
        left.as_os_str() == right.as_os_str()
    }
}

pub fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path
}

pub async fn resolve(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path)
        .map(strip_verbatim)
        .unwrap_or_else(|_| path.to_path_buf());
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let mut prefix = normalized.clone();
    let mut tail = Vec::new();
    loop {
        match tokio::fs::canonicalize(&prefix).await {
            Ok(canonical) => {
                let mut resolved = strip_verbatim(canonical);
                for part in tail.iter().rev() {
                    resolved.push(part);
                }
                return resolved;
            }
            Err(_) => match (prefix.file_name(), prefix.parent()) {
                (Some(name), Some(parent)) => {
                    tail.push(name.to_os_string());
                    prefix = parent.to_path_buf();
                }
                _ => return normalized,
            },
        }
    }
}

pub fn relative_key(path: &Path, directory: &Path) -> Option<String> {
    let relative = path.strip_prefix(directory).ok()?;
    Some(relative.to_string_lossy().replace('\\', "/"))
}

pub async fn is_file(path: &Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

pub async fn is_symlink(path: &Path) -> bool {
    tokio::fs::symlink_metadata(path)
        .await
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
}

pub async fn file_hash(path: &Path) -> ServiceResult<String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> std::io::Result<String> {
        let mut file = std::fs::File::open(path)?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0_u8; 64 * 1024];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        Ok(hex::encode(hasher.finalize()))
    })
    .await
    .map_err(|_| ServiceError::internal("motion hashing task failed"))?
    .map_err(from_io)
}

pub async fn write_text(path: &Path, text: &str) -> ServiceResult<()> {
    #[cfg(windows)]
    let text = text.replace('\n', "\r\n");
    tokio::fs::write(path, text.as_bytes())
        .await
        .map_err(from_io)
}

pub async fn list_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    walk(directory, &mut files).await;
    files
}

async fn walk(directory: &Path, files: &mut Vec<PathBuf>) {
    let mut pending = vec![directory.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let mut entries = match tokio::fs::read_dir(directory).await {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        loop {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                _ => break,
            };
            let path = entry.path();
            let is_directory = entry
                .file_type()
                .await
                .map(|kind| kind.is_dir())
                .unwrap_or(false);
            if is_directory {
                pending.push(path);
            } else if is_file(&path).await {
                files.push(path);
            }
        }
    }
}

pub async fn remove_tree(path: &Path) -> std::io::Result<()> {
    match tokio::fs::symlink_metadata(path).await {
        Err(_) => Ok(()),
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(std::io::Error::other("cannot remove a symbolic link"))
        }
        Ok(_) => tokio::fs::remove_dir_all(path).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_confinement_is_component_based() {
        let root = Path::new("/srv/motion");
        assert!(is_within(Path::new("/srv/motion/abc"), root));
        assert!(same_path(root, Path::new("/srv/motion")));
        assert!(!is_within(Path::new("/srv/motion-other/abc"), root));
        assert!(!same_path(Path::new("/srv/motion/abc"), root));
    }
}

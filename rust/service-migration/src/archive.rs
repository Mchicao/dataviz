use std::fs;
use std::path::{Path, PathBuf};

use dataviz_service_core::{ServiceError, ServiceResult};

use crate::errors::migration_input_error;
use crate::paths::safe_archive_path;

pub const ZIP_STORED: u16 = 0;
pub const ZIP_DEFLATED: u16 = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub name: String,
    pub original_name: String,
    pub is_dir: bool,
    pub size: u64,
    pub encrypted: bool,
    pub compression_method: u16,
}

#[derive(Debug, Clone, Default)]
pub struct ArchiveDirectory {
    pub entries: Vec<ArchiveEntry>,
    pub declared_entries: u64,
    pub directory_bytes: u64,
}

impl ArchiveDirectory {
    pub fn files(&self) -> impl Iterator<Item = (usize, &ArchiveEntry)> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !entry.is_dir)
    }

    pub fn declared_size(&self) -> u64 {
        self.files()
            .fold(0, |total, (_, entry)| total.saturating_add(entry.size))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveError {
    Invalid,
    TooLarge,
    Unsupported,
    Io,
}

pub trait ArchiveReader: Send + Sync {
    fn directory(
        &self,
        archive: &Path,
        max_entries: u64,
        max_directory_bytes: u64,
    ) -> Result<ArchiveDirectory, ArchiveError>;

    fn read(&self, archive: &Path, index: usize, max_bytes: u64) -> Result<Vec<u8>, ArchiveError>;

    fn extract(
        &self,
        archive: &Path,
        index: usize,
        destination: &Path,
        max_bytes: u64,
    ) -> Result<u64, ArchiveError>;
}

const TOO_MANY_FILES: &str = "The Power BI archive contains too many files.";
const TOO_LARGE: &str = "The Power BI archive expands beyond the configured limit.";
const UNSAFE_PATH: &str = "The Power BI archive contains an unsafe path.";
const INVALID_TEMPLATE: &str = "The Power BI template archive is not a valid ZIP file.";
const INVALID_PROJECT: &str = "The Power BI project archive is not a valid ZIP file.";

#[derive(Debug, Clone, Copy)]
pub struct ArchiveLimits {
    pub max_files: u64,
    pub max_expanded_bytes: u64,
}

fn archive_failure(error: ArchiveError, invalid: &'static str) -> ServiceError {
    match error {
        ArchiveError::Invalid => migration_input_error("ARCHIVE", invalid),
        ArchiveError::TooLarge => migration_input_error("TOO_LARGE", TOO_LARGE),
        ArchiveError::Unsupported | ArchiveError::Io => {
            ServiceError::internal("archive member could not be read")
        }
    }
}

fn bounded_directory(
    reader: &dyn ArchiveReader,
    archive: &Path,
    limits: ArchiveLimits,
    invalid: &'static str,
) -> ServiceResult<ArchiveDirectory> {
    let directory = reader
        .directory(archive, u64::MAX, u64::MAX)
        .map_err(|error| archive_failure(error, invalid))?;
    if directory.files().count() as u64 > limits.max_files {
        return Err(migration_input_error("TOO_MANY_FILES", TOO_MANY_FILES));
    }
    if directory.declared_size() > limits.max_expanded_bytes {
        return Err(migration_input_error("TOO_LARGE", TOO_LARGE));
    }
    Ok(directory)
}

const SEVERAL_PROJECTS: &str =
    "The ZIP contains several Power BI projects. Upload one project at a time.";
const NO_PROJECT: &str = "The ZIP does not contain a Power BI project (.pbip).";

pub fn validate_pbit_archive(
    reader: &dyn ArchiveReader,
    archive: &Path,
    limits: ArchiveLimits,
) -> ServiceResult<()> {
    let directory = bounded_directory(reader, archive, limits, INVALID_TEMPLATE)?;
    let mut remaining = limits.max_expanded_bytes;
    for (index, entry) in directory.files() {
        let relative = safe_archive_path(&entry.name)
            .ok_or_else(|| migration_input_error("UNSAFE_PATH", UNSAFE_PATH))?;
        let relative = relative.to_string_lossy().replace('\\', "/").to_lowercase();
        if matches!(relative.as_str(), "datamodelschema" | "report/layout") {
            let content = reader
                .read(archive, index, remaining)
                .map_err(|error| archive_failure(error, INVALID_TEMPLATE))?;
            remaining = remaining
                .checked_sub(content.len() as u64)
                .ok_or_else(|| migration_input_error("TOO_LARGE", TOO_LARGE))?;
        }
    }
    Ok(())
}

pub fn extract_powerbi_archive(
    reader: &dyn ArchiveReader,
    archive: &Path,
    destination: &Path,
    limits: ArchiveLimits,
) -> ServiceResult<()> {
    fs::create_dir_all(destination).map_err(ServiceError::internal)?;
    let directory = bounded_directory(reader, archive, limits, INVALID_PROJECT)?;
    for (index, entry) in directory.entries.iter().enumerate() {
        let relative = safe_archive_path(&entry.name)
            .ok_or_else(|| migration_input_error("UNSAFE_PATH", UNSAFE_PATH))?;
        let target = destination.join(relative);
        if entry.is_dir {
            fs::create_dir_all(&target).map_err(ServiceError::internal)?;
            continue;
        }
        if target == destination {
            return Err(migration_input_error("UNSAFE_PATH", UNSAFE_PATH));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(ServiceError::internal)?;
        }
        reader
            .extract(archive, index, &target, entry.size)
            .map_err(|error| archive_failure(error, INVALID_PROJECT))?;
    }
    Ok(())
}

pub fn locate_powerbi_project(root: &Path) -> ServiceResult<PathBuf> {
    let mut entries = Vec::new();
    collect_entries(root, &mut entries, &|path| {
        path.extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pbip"))
    })
    .map_err(ServiceError::internal)?;
    if entries.len() > 1 {
        return Err(migration_input_error("PROJECT", SEVERAL_PROJECTS));
    }
    if let Some(parent) = entries.first().and_then(|entry| entry.parent()) {
        return Ok(parent.to_owned());
    }
    let mut candidates = vec![root.to_owned()];
    for entry in fs::read_dir(root).map_err(ServiceError::internal)? {
        candidates.push(entry.map_err(ServiceError::internal)?.path());
    }
    let extracted = |path: &&PathBuf| path.join("Model").is_dir() && path.join("Report").is_dir();
    if let Some(project) = candidates.iter().find(extracted) {
        return Ok(project.clone());
    }
    let mut reports = Vec::new();
    collect_entries(root, &mut reports, &|path| {
        path.file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("definition.pbir"))
    })
    .map_err(ServiceError::internal)?;
    match reports.as_slice() {
        [report] => report
            .parent()
            .and_then(Path::parent)
            .filter(|project| project.starts_with(root))
            .map(Path::to_owned)
            .ok_or_else(|| migration_input_error("PROJECT", NO_PROJECT)),
        [] => Err(migration_input_error("PROJECT", NO_PROJECT)),
        _ => Err(migration_input_error("PROJECT", SEVERAL_PROJECTS)),
    }
}

fn collect_entries(
    directory: &Path,
    entries: &mut Vec<PathBuf>,
    wanted: &dyn Fn(&Path) -> bool,
) -> std::io::Result<()> {
    let mut pending = vec![directory.to_owned()];
    while let Some(current) = pending.pop() {
        for entry in fs::read_dir(current)? {
            let entry = entry?;
            let path = entry.path();
            if wanted(&path) {
                entries.push(path.clone());
            }
            if entry.file_type()?.is_dir() {
                pending.push(path);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_uppercase_project_file_locates_its_project() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("Project");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("Sales.PBIP"), "{}").unwrap();
        assert_eq!(locate_powerbi_project(root.path()).unwrap(), project);
    }
}

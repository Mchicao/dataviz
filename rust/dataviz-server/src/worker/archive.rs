use super::*;
use migration::archive::{
    ArchiveDirectory, ArchiveEntry, ArchiveError, ArchiveReader, ZIP_DEFLATED, ZIP_STORED,
};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
use zip::{CompressionMethod, ZipArchive};

type Result<T> = std::result::Result<T, ArchiveError>;

#[derive(Default)]
pub(super) struct Archives(Mutex<Option<(PathBuf, ZipArchive<File>)>>);

fn open(path: &Path, max_entries: u64, max_directory: u64) -> Result<(ZipArchive<File>, u64)> {
    let mut file = File::open(path).map_err(|_| ArchiveError::Io)?;
    let size = file.metadata().map_err(|_| ArchiveError::Io)?.len();
    let mut tail = vec![0; size.min(65535 + 22) as usize];
    file.seek(SeekFrom::End(-(tail.len() as i64)))
        .map_err(|_| ArchiveError::Io)?;
    file.read_exact(&mut tail).map_err(|_| ArchiveError::Io)?;
    let end = tail
        .windows(22)
        .enumerate()
        .rev()
        .find_map(|(i, part)| {
            (part.starts_with(b"PK\x05\x06")
                && i + 22 + usize::from(u16::from_le_bytes([part[20], part[21]])) == tail.len())
            .then_some(part)
        })
        .ok_or(ArchiveError::Invalid)?;
    let count = u16::from_le_bytes([end[10], end[11]]) as u64;
    let directory = u32::from_le_bytes([end[12], end[13], end[14], end[15]]) as u64;
    let start = u32::from_le_bytes([end[16], end[17], end[18], end[19]]) as u64;
    if count > max_entries.min(20_000) || directory > max_directory.min(16 << 20) {
        return Err(ArchiveError::TooLarge);
    }
    if start + directory + 22 + u64::from(u16::from_le_bytes([end[20], end[21]])) != size
        || end[4..8] != [0; 4]
        || end[8..10] != end[10..12]
    {
        return Err(ArchiveError::Invalid);
    }
    let archive = ZipArchive::new(file).map_err(|_| ArchiveError::Invalid)?;
    if archive.len() as u64 != count || archive.central_directory_start() != start {
        return Err(ArchiveError::Invalid);
    }
    Ok((archive, directory))
}

fn member(archive: &ZipArchive<File>, i: usize) -> Result<(ArchiveEntry, u64, u32)> {
    let entry = archive
        .by_index_data(i)
        .map_err(|_| ArchiveError::Invalid)?;
    let name = entry
        .name()
        .map_err(|_| ArchiveError::Invalid)?
        .into_owned();
    if entry.encrypted()
        || entry.is_symlink()
        || name.contains([':', '\0'])
        || name
            .replace('\\', "/")
            .trim_end_matches('/')
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.ends_with([' ', '.']))
    {
        return Err(ArchiveError::Invalid);
    }
    let compression_method = match entry.compression() {
        CompressionMethod::Stored => ZIP_STORED,
        CompressionMethod::Deflated => ZIP_DEFLATED,
        _ => return Err(ArchiveError::Unsupported),
    };
    Ok((
        ArchiveEntry {
            original_name: name.clone(),
            name,
            is_dir: entry.is_dir(),
            size: entry.size(),
            encrypted: false,
            compression_method,
        },
        entry.compressed_size(),
        entry.unix_mode().unwrap_or_default(),
    ))
}

fn copy(
    archive: &mut ZipArchive<File>,
    index: usize,
    target: &mut impl Write,
    limit: u64,
) -> Result<u64> {
    let file = archive.by_index(index).map_err(|_| ArchiveError::Invalid)?;
    let expected = file.size();
    if expected > limit {
        return Err(ArchiveError::TooLarge);
    }
    let written = io::copy(&mut file.take(expected.saturating_add(1)), target)
        .map_err(|_| ArchiveError::Invalid)?;
    if written != expected {
        return Err(ArchiveError::Invalid);
    }
    Ok(written)
}

impl Archives {
    fn copy(&self, path: &Path, index: usize, target: &mut impl Write, limit: u64) -> Result<u64> {
        let mut cached = self.0.lock().map_err(|_| ArchiveError::Io)?;
        let mut archive = match cached.take() {
            Some((source, archive)) if source == path => archive,
            _ => open(path, u64::MAX, u64::MAX)?.0,
        };
        let written = copy(&mut archive, index, target, limit)?;
        if index + 1 < archive.len() {
            *cached = Some((path.to_owned(), archive));
        }
        Ok(written)
    }
}

impl ArchiveReader for Archives {
    fn directory(
        &self,
        path: &Path,
        max_entries: u64,
        max_directory_bytes: u64,
    ) -> Result<ArchiveDirectory> {
        let (archive, directory_bytes) = open(path, max_entries, max_directory_bytes)?;
        let entries = (0..archive.len())
            .map(|i| member(&archive, i).map(|item| item.0))
            .collect::<Result<Vec<_>>>()?;
        *self.0.lock().map_err(|_| ArchiveError::Io)? = Some((path.to_owned(), archive));
        Ok(ArchiveDirectory {
            declared_entries: entries.len() as u64,
            entries,
            directory_bytes,
        })
    }

    fn read(&self, path: &Path, index: usize, max_bytes: u64) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        self.copy(path, index, &mut data, max_bytes)?;
        Ok(data)
    }

    fn extract(
        &self,
        path: &Path,
        index: usize,
        destination: &Path,
        max_bytes: u64,
    ) -> Result<u64> {
        let mut file = File::create_new(destination).map_err(|_| ArchiveError::Invalid)?;
        self.copy(path, index, &mut file, max_bytes)
    }
}

#[async_trait]
impl TableauPackageReader for Native {
    async fn extract_twb_from_twbx(
        &self,
        source: &Path,
        destination: &Path,
    ) -> ServiceResult<PathBuf> {
        let (path, root) = (source.to_owned(), destination.to_owned());
        blocking(move || extract(&path, &root)).await
    }
}

const PACKAGE_BYTES: i64 = 8 * 1024 * 1024 * 1024;

fn extract(path: &Path, root: &Path) -> ServiceResult<PathBuf> {
    use dataviz_twbx_extractor as twbx;
    let invalid =
        || migration::errors::invalid_migration_input("Invalid or unsafe Tableau package.");
    let package_error = |error| match error {
        ArchiveError::Io => invalid(),
        ArchiveError::TooLarge => migration::errors::migration_input_error(
            "TOO_LARGE",
            "The Tableau package exceeds import limits.",
        ),
        _ => migration::errors::migration_input_error(
            "ARCHIVE",
            "Invalid or unsafe Tableau package.",
        ),
    };
    let size = fs::metadata(path).map_err(ServiceError::internal)?.len();
    let (mut archive, _) =
        open(path, twbx::DEFAULT_MAX_MEMBERS as u64, u64::MAX).map_err(package_error)?;
    let mut entries = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let (entry, compressed, mode) = member(&archive, i).map_err(package_error)?;
        entries.push(json!({"filename":entry.name,"external_attr":u64::from(mode)<<16,"file_size":entry.size,"compress_size":compressed,"is_dir":entry.is_dir}));
    }
    let plan = invoke(
        json!({"protocol":twbx::PROTOCOL,"op":"plan_extract","entries":entries,"output_dir":root,"is_windows":cfg!(windows),"archive_size":size,"max_size_bytes":PACKAGE_BYTES,"max_ratio":100.0,"max_ratio_text":"100"}),
        twbx::run,
    )?;
    for item in items(&plan, "plan") {
        let index = item["index"].as_u64().ok_or_else(invalid)? as usize;
        let target = root.join(item["relative_path"].as_str().ok_or_else(invalid)?);
        if item["is_dir"] == true {
            fs::create_dir_all(&target).map_err(ServiceError::internal)?;
        } else {
            fs::create_dir_all(target.parent().ok_or_else(invalid)?)
                .map_err(ServiceError::internal)?;
            let mut file = File::create_new(target).map_err(|_| invalid())?;
            copy(&mut archive, index, &mut file, PACKAGE_BYTES as u64).map_err(package_error)?;
        }
    }
    Ok(root.join(plan["twb_relative_path"].as_str().ok_or_else(invalid)?))
}

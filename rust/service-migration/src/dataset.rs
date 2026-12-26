use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use dataviz_service_core::{ServiceError, ServiceResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetColumn {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializedDataset {
    pub name: String,
    pub parquet_path: PathBuf,
    pub schema: Vec<DatasetColumn>,
    pub row_count: usize,
    pub aliases: BTreeMap<String, String>,
    #[serde(skip)]
    pub omitted_columns: Vec<String>,
}

pub type Datasets = BTreeMap<String, MaterializedDataset>;

pub fn file_identity(path: &Path) -> ServiceResult<(String, u64)> {
    let mut reader = BufReader::new(File::open(path).map_err(ServiceError::internal)?);
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut size = 0_u64;
    loop {
        let read = reader.read(&mut buffer).map_err(ServiceError::internal)?;
        if read == 0 {
            return Ok((hex::encode(digest.finalize()), size));
        }
        digest.update(&buffer[..read]);
        size += read as u64;
    }
}

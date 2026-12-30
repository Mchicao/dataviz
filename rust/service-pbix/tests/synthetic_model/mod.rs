use std::fs::File;
use std::io::{Cursor, Write};

use arrow_array::ArrayRef;
use dataviz_service_pbix::MaterializedDataset;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use rusqlite::{Connection, params};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

pub const INTEGER: i64 = 6;
pub const DECIMAL: i64 = 10;
pub const TEXT: i64 = 2;
pub const NULL_ID: u32 = 2;

const HEADER_OFFSET: usize = 72;
const HEADER_PAGE_END: usize = 4096;
const PARTITION_STORAGE: i64 = 10;
const HASH_DICTIONARY: i64 = 1;
const VALUE_DICTIONARY: i64 = 2;

pub enum Storage {
    Dictionary(Vec<u8>),
    Encoded {
        hierarchy: bool,
        base_id: f64,
        magnitude: f64,
    },
    Blank,
}

pub struct BitPacked {
    pub bit_width: u32,
    pub count: u64,
    pub words: Vec<u64>,
}

pub struct ModelColumn {
    pub name: &'static str,
    pub data_type: i64,
    pub storage: Storage,
    pub runs: Vec<(u32, u32)>,
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

pub fn integer_dictionary(values: &[i64]) -> Vec<u8> {
    let mut out = 0_i32.to_le_bytes().to_vec();
    out.extend([0_u8; 24]);
    out.extend((values.len() as u64).to_le_bytes());
    out.extend(8_u32.to_le_bytes());
    out.extend(values.iter().flat_map(|value| value.to_le_bytes()));
    out
}

pub fn text_dictionary(pages: &[(&[&str], u64)]) -> Vec<u8> {
    let mut out = 2_i32.to_le_bytes().to_vec();
    out.extend([0_u8; 24 + 8 + 1 + 8]);
    out.extend((pages.len() as u64).to_le_bytes());
    for (texts, declared) in pages {
        let content: Vec<u8> = texts
            .iter()
            .flat_map(|text| utf16(&format!("{text}\0")))
            .collect();
        out.extend([0_u8; 8 + 1 + 8]);
        out.extend(declared.to_le_bytes());
        out.push(0);
        out.extend([0xdd, 0xcc, 0xbb, 0xaa]);
        out.extend(0_u64.to_le_bytes());
        out.extend((content.len() as u64 / 2).to_le_bytes());
        out.extend((content.len() as u64).to_le_bytes());
        out.extend(content);
        out.extend([0xcd, 0xab, 0xcd, 0xab]);
    }
    out.extend(0_u64.to_le_bytes());
    out.extend(8_u32.to_le_bytes());
    out
}

fn segment_data(runs: &[(u32, u32)], packed: Option<&BitPacked>) -> Vec<u8> {
    let mut out = (runs.len() as u64).to_le_bytes().to_vec();
    for (id, repeat) in runs {
        out.extend(id.to_le_bytes());
        out.extend(repeat.to_le_bytes());
    }
    let words = packed.map_or(&[][..], |bp| bp.words.as_slice());
    out.extend((words.len() as u64).to_le_bytes());
    for word in words {
        out.extend(word.to_le_bytes());
    }
    out
}

fn segment_metadata(runs: &[(u32, u32)], packed: Option<&BitPacked>) -> Vec<u8> {
    let records: u64 = runs.iter().map(|(_, repeat)| u64::from(*repeat)).sum();
    let ids = || runs.iter().map(|(id, _)| *id);
    let class_id = packed.map_or(0_u32, |bp| {
        if bp.bit_width > 0 {
            703_030 + bp.bit_width
        } else {
            0
        }
    });
    let mut out = b"<1:CP\0".to_vec();
    out.extend(1_u64.to_le_bytes());
    out.extend(b"<1:CS\0");
    out.extend(records.to_le_bytes());
    out.extend(0_u64.to_le_bytes());
    out.extend(class_id.to_le_bytes());
    out.extend([0_u8; 4 + 4]);
    out.extend(b"<1:SS\0");
    out.extend([0_u8; 8]);
    out.extend(ids().min().unwrap_or(0).to_le_bytes());
    out.extend(ids().max().unwrap_or(0).to_le_bytes());
    out.extend([0_u8; 4 + 8 + 8]);
    out.push(u8::from(ids().any(|id| id == NULL_ID)));
    out.extend([0_u8; 8 + 8]);
    out.extend(b"SS:1>\0");
    if let Some(bp) = packed {
        out.push(1);
        out.extend(b"<1:CS\0");
        out.extend(bp.count.to_le_bytes());
        out.extend(0_u64.to_le_bytes());
        out.push(0);
        out.extend(b"CS:1>\0");
    } else {
        out.push(0);
    }
    out.extend(b"CS:1>\0");
    out.extend(b"CP:1>\0");
    out
}

fn container(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let entry = |path: &str, size: usize, offset: usize| {
        format!(
            "<BackupFile><Path>{path}</Path><Size>{size}</Size>\
             <m_cbOffsetHeader>{offset}</m_cbOffsetHeader></BackupFile>"
        )
    };
    let mut buffer = vec![0; HEADER_PAGE_END];
    let mut stored = String::new();
    let mut logged = String::new();
    for (name, content) in files {
        stored += &entry(name, content.len(), buffer.len());
        logged += &format!(
            "<BackupFile><Path>model\\{name}</Path><StoragePath>{name}</StoragePath>\
             <Size>{}</Size></BackupFile>",
            content.len()
        );
        buffer.extend_from_slice(content);
    }
    let log = utf16(&format!(
        "<BackupLog><FileGroups><FileGroup><FileList>{logged}</FileList></FileGroup>\
         </FileGroups></BackupLog>"
    ));
    stored += &entry("log", log.len(), buffer.len());
    buffer.extend(log);
    let directory = utf16(&format!("<VirtualDirectory>{stored}</VirtualDirectory>"));
    let header = utf16(&format!(
        "<BackupLogHeader><m_cbOffsetHeader>{}</m_cbOffsetHeader><DataSize>{}</DataSize>\
         <ErrorCode>false</ErrorCode><ApplyCompression>false</ApplyCompression>\
         </BackupLogHeader>",
        buffer.len(),
        directory.len()
    ));
    buffer.extend(directory);
    let signature = utf16("\u{feff}STREAM_STORAGE_SIGNATURE_)!@#$%^&*(");
    buffer[..HEADER_OFFSET].copy_from_slice(&signature);
    buffer[HEADER_OFFSET..HEADER_OFFSET + header.len()].copy_from_slice(&header);
    buffer
}

pub fn raw_model(conn: &Connection, columns: &[ModelColumn]) -> Vec<u8> {
    let entries: Vec<(&ModelColumn, Option<&BitPacked>)> =
        columns.iter().map(|c| (c, None)).collect();
    raw_model_with_packed(conn, &entries)
}

pub fn raw_model_with_packed(
    conn: &Connection,
    columns: &[(&ModelColumn, Option<&BitPacked>)],
) -> Vec<u8> {
    conn.execute_batch(
        "DELETE FROM [Column];
         ALTER TABLE [Column] ADD COLUMN ColumnStorageID INTEGER;
         CREATE TABLE StorageFile (ID INTEGER PRIMARY KEY, FileName TEXT);
         CREATE TABLE DictionaryStorage (
             ID INTEGER, Type INTEGER, BaseId REAL, Magnitude REAL, StorageFileID INTEGER
         );
         CREATE TABLE ColumnStorage (
             ID INTEGER, StoragePosition INTEGER, DictionaryStorageID INTEGER
         );
         CREATE TABLE AttributeHierarchy (ColumnID INTEGER, AttributeHierarchyStorageID INTEGER);
         CREATE TABLE AttributeHierarchyStorage (ID INTEGER, StorageFileID INTEGER);
         CREATE TABLE ColumnPartitionStorage (
             ColumnStorageID INTEGER, PartitionStorageID INTEGER, StorageFileID INTEGER
         );",
    )
    .expect("storage tables");
    let mut files = Vec::new();
    let mut add_file = |name: String, content: Option<Vec<u8>>| {
        conn.execute("INSERT INTO StorageFile (FileName) VALUES (?1)", [&name])
            .expect("storage file");
        files.extend(content.map(|content| (name, content)));
        conn.last_insert_rowid()
    };
    for (id, (column, packed)) in (1_i64..).zip(columns) {
        let (kind, base_id, magnitude) = match column.storage {
            Storage::Encoded {
                base_id, magnitude, ..
            } => (VALUE_DICTIONARY, base_id, magnitude),
            _ => (HASH_DICTIONARY, 0.0, 0.0),
        };
        let dictionary = match &column.storage {
            Storage::Dictionary(content) => {
                Some(add_file(format!("{id}.dictionary"), Some(content.clone())))
            }
            _ => None,
        };
        let hierarchy = matches!(
            column.storage,
            Storage::Encoded {
                hierarchy: true,
                ..
            }
        )
        .then(|| add_file(format!("{id}.hidx"), None));
        let data = add_file(
            format!("{id}.idf"),
            Some(segment_data(&column.runs, *packed)),
        );
        add_file(
            format!("{id}.idfmeta"),
            Some(segment_metadata(&column.runs, *packed)),
        );
        for (sql, values) in [
            (
                "INSERT INTO [Column] VALUES \
                 (?1, 1, ?2, NULL, 1, 1, ?3, 19, ?2, NULL, 0, 0, '', 2, NULL, ?1)",
                params![id, column.name, column.data_type],
            ),
            (
                "INSERT INTO DictionaryStorage VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, kind, base_id, magnitude, dictionary],
            ),
            ("INSERT INTO ColumnStorage VALUES (?1, ?1, ?1)", params![id]),
            (
                "INSERT INTO AttributeHierarchy VALUES (?1, ?1)",
                params![id],
            ),
            (
                "INSERT INTO AttributeHierarchyStorage VALUES (?1, ?2)",
                params![id, hierarchy],
            ),
            (
                "INSERT INTO ColumnPartitionStorage VALUES (?1, ?2, ?3)",
                params![id, PARTITION_STORAGE, data],
            ),
        ] {
            conn.execute(sql, values).expect("column storage");
        }
    }
    let folder = TempDir::new().expect("tempdir");
    let image = folder.path().join("metadata.sqlitedb");
    conn.execute("VACUUM INTO ?1", [image.to_str().expect("path")])
        .expect("metadata image");
    files.push((
        "metadata.sqlitedb".to_owned(),
        std::fs::read(&image).expect("metadata bytes"),
    ));
    container(&files)
}

pub fn pbix_archive(data_model: &[u8]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "DataModel",
        SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
    )
    .expect("start");
    zip.write_all(data_model).expect("write");
    zip.finish().expect("finish").into_inner()
}

pub fn read_column(dataset: &MaterializedDataset, name: &str) -> ArrayRef {
    let file = File::open(&dataset.parquet_path).expect("parquet");
    let mut batches = ParquetRecordBatchReaderBuilder::try_new(file)
        .expect("builder")
        .build()
        .expect("reader");
    let batch = batches.next().expect("rows").expect("batch");
    assert_eq!(batch.num_rows(), dataset.row_count);
    batch.column_by_name(name).expect("column").clone()
}

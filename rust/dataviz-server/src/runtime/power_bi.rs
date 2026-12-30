use super::*;
use dataviz_service_migration::{
    dataset::{DatasetColumn, Datasets, MaterializedDataset},
    images,
    pbip_export::{
        ExportedVersion, MAX_MODEL_BYTES, MAX_PROJECT_BYTES, StoredTable, check, export_version,
        nothing_to_export, too_large,
    },
    ports::{PbipFile, SharedTables, TableFiles},
};
use std::io::{self, Cursor, Write};
use std::sync::Mutex;
use zip::{ZipWriter, write::SimpleFileOptions};

fn written_at(now: chrono::NaiveDateTime) -> zip::DateTime {
    use chrono::{Datelike, Timelike};
    let part = |value: u32| u8::try_from(value).unwrap_or(0);
    zip::DateTime::from_date_and_time(
        u16::try_from(now.year()).unwrap_or(0),
        part(now.month()),
        part(now.day()),
        part(now.hour()),
        part(now.minute()),
        part(now.second()),
    )
    .unwrap_or_default()
}

struct ProjectArchive {
    zip: ZipWriter<Cursor<Vec<u8>>>,
    options: SimpleFileOptions,
    left: usize,
    model_left: usize,
    is_model: bool,
}

impl ProjectArchive {
    fn new(limit: usize, model_limit: usize) -> Self {
        Self {
            zip: ZipWriter::new(Cursor::new(Vec::new())),
            options: SimpleFileOptions::default()
                .last_modified_time(written_at(chrono::Utc::now().naive_utc())),
            left: limit,
            model_left: model_limit,
            is_model: false,
        }
    }

    fn add(
        &mut self,
        files: &[PbipFile],
        pictures: &BTreeMap<String, Vec<u8>>,
    ) -> io::Result<Vec<u8>> {
        let texts = files
            .iter()
            .map(|file| (file.relative_path.as_str(), file.content.as_str()));
        let resources = images::exported(texts.clone(), pictures);
        let resources = resources
            .iter()
            .map(|(path, bytes)| (path.as_str(), *bytes));
        let texts = texts.map(|(path, content)| (path, content.as_bytes()));
        for (path, content) in texts.chain(resources) {
            self.create(path)?.write_all(content)?;
        }
        let empty = ZipWriter::new(Cursor::new(Vec::new()));
        Ok(std::mem::replace(&mut self.zip, empty)
            .finish()?
            .into_inner())
    }
}

impl Write for ProjectArchive {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.left = self
            .left
            .checked_sub(bytes.len())
            .ok_or(io::ErrorKind::FileTooLarge)?;
        if self.is_model {
            self.model_left = self
                .model_left
                .checked_sub(bytes.len())
                .ok_or(io::ErrorKind::FileTooLarge)?;
        }
        self.zip.write_all(bytes)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.zip.flush()
    }
}

impl TableFiles for ProjectArchive {
    fn create(&mut self, path: &str) -> io::Result<&mut dyn Write> {
        self.zip.start_file(path, self.options)?;
        self.is_model = path.ends_with(".tmdl");
        Ok(self)
    }
}

fn project_file_name(files: &[PbipFile]) -> ServiceResult<String> {
    let name = files
        .iter()
        .find_map(|file| file.relative_path.strip_suffix(".pbip"))
        .ok_or_else(|| ServiceError::internal("The Power BI project has no entry file"))?;
    Ok(format!("{name}.zip"))
}

impl Runtime {
    pub(super) async fn build_power_bi(
        &self,
        tenant: &str,
        version_id: &str,
        display_name: &str,
        include_data: bool,
    ) -> ServiceResult<api::PowerBiProject> {
        let (content, page) = self.store.runtime_row(tenant, version_id).await?;
        let st::VersionContent {
            version,
            render_plan,
        } = content;
        let (Some(semantic), Some(presentation), Some(interaction), Some(render_plan)) = (
            version.semantic_model,
            version.presentation_ir,
            version.interaction_ir,
            render_plan,
        ) else {
            return Err(nothing_to_export());
        };
        let entities: Vec<String> = semantic["entities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entity| entity["name"].as_str().map(str::to_owned))
            .collect();
        let bindings = self
            .store
            .snapshot_query_metadata_batch(tenant, version_id, &entities)
            .await?;
        let mut stored = BTreeMap::new();
        for (entity, binding) in entities.into_iter().zip(bindings) {
            if let Some(bound) = binding?.and_then(|metadata| metadata.snapshot) {
                let manifest = q::manifest_from_dict(bound.manifest.to_value()?)?;
                stored.insert(entity, (manifest, bound.manifest_sha256));
            }
        }
        let sizes = stored
            .iter()
            .map(|(entity, (manifest, _))| {
                let table = StoredTable {
                    rows: manifest.total_rows,
                    columns: manifest.schema.len(),
                    bytes: manifest
                        .files
                        .iter()
                        .fold(0u64, |sum, file| sum.saturating_add(file.bytes)),
                };
                (entity.clone(), table)
            })
            .collect();
        check(&semantic, &sizes)?;
        let lease = self.store.lifecycle_lease(tenant).await?;
        let mut staged = Vec::new();
        let mut datasets = Datasets::new();
        for (entity, (manifest, digest)) in &stored {
            let parquet_path = if include_data {
                let files = self.storage.stage(tenant, manifest, digest, true).await?;
                let [path] = files.paths.as_slice() else {
                    return Err(ServiceError::internal("Unexpected snapshot files"));
                };
                let path = path.clone();
                staged.push(files);
                path
            } else {
                Default::default()
            };
            let dataset = MaterializedDataset {
                name: entity.clone(),
                parquet_path,
                schema: manifest
                    .schema
                    .iter()
                    .map(|field| DatasetColumn {
                        name: field.name.clone(),
                        data_type: field.physical_type.as_str().into(),
                        nullable: field.nullable,
                    })
                    .collect(),
                row_count: manifest.total_rows,
                aliases: BTreeMap::new(),
                omitted_columns: Vec::new(),
            };
            datasets.insert(entity.clone(), dataset);
        }
        let mut pictures = BTreeMap::new();
        if include_data {
            for digest in images::used(&presentation) {
                let bytes = self.store.version_image(tenant, version_id, digest).await?;
                pictures.insert(digest.to_owned(), bytes);
            }
        }
        let results = page.runtime_results.unwrap_or_default();
        let diagnostics: &[Value] = results["diagnostics"].as_array().map_or(&[], Vec::as_slice);
        let archive = include_data.then(|| {
            Arc::new(Mutex::new(ProjectArchive::new(
                MAX_PROJECT_BYTES,
                MAX_MODEL_BYTES,
            )))
        });
        let project = export_version(
            &crate::worker::pbip_projects(),
            ExportedVersion {
                semantic_model: &semantic,
                presentation: &presentation,
                interaction: &interaction,
                render_plan: &render_plan,
                datasets: &datasets,
                display_name,
            },
            diagnostics,
            archive.clone().map(|archive| archive as SharedTables),
        )
        .await?;
        drop(staged);
        self.store.finish_lease(lease, false).await?;
        let files = project.files;
        let file_name = project_file_name(&files)?;
        let content = match archive {
            Some(archive) => {
                blocking(move || {
                    let mut archive = archive.lock().map_err(ServiceError::internal)?;
                    archive.add(&files, &pictures).map_err(|error| {
                        if error.kind() == io::ErrorKind::FileTooLarge {
                            too_large()
                        } else {
                            ServiceError::internal(error)
                        }
                    })
                })
                .await?
            }
            None => Vec::new(),
        };
        Ok(api::PowerBiProject {
            file_name,
            content,
            notices: project.notices,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn the_download_holds_the_project_and_its_pictures() {
        let file = |path: &str, content: &str| PbipFile {
            relative_path: path.into(),
            content: content.into(),
        };
        let report = r#"{"resourcePackages":[{"items":[{"path":"aa.png"}]}]}"#;
        let files = [
            file("Sales.SemanticModel/definition/model.tmdl", "model Model"),
            file("Sales.Report/definition/report.json", report),
            file("Sales.pbip", "{}"),
        ];
        let pictures = BTreeMap::from([("aa".to_owned(), b"logo".to_vec())]);
        let name = project_file_name(&files).unwrap();
        let mut archive = ProjectArchive::new(1 << 10, 23);
        let table = "Sales.SemanticModel/definition/tables/orders.tmdl";
        archive
            .create(table)
            .and_then(|file| file.write_all(b"table orders"))
            .unwrap();
        let content = archive.add(&files, &pictures).unwrap();
        for (whole, model) in [(60, 60), (1 << 10, 10)] {
            let mut full = ProjectArchive::new(whole, model);
            let refused = full.add(&files, &pictures).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::FileTooLarge);
        }
        assert_eq!(name, "Sales.zip");
        let mut zip = zip::ZipArchive::new(Cursor::new(content)).unwrap();
        let mut found = BTreeMap::new();
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index).unwrap();
            assert!(entry.last_modified().unwrap().year() > 1980);
            let mut text = String::new();
            entry.read_to_string(&mut text).unwrap();
            found.insert(entry.name().unwrap().into_owned(), text);
        }
        assert_eq!(
            found,
            BTreeMap::from(
                [
                    (
                        "Sales.Report/StaticResources/RegisteredResources/aa.png",
                        "logo"
                    ),
                    ("Sales.Report/definition/report.json", report),
                    ("Sales.SemanticModel/definition/model.tmdl", "model Model"),
                    (table, "table orders"),
                    ("Sales.pbip", "{}"),
                ]
                .map(|(path, text)| (path.to_owned(), text.to_owned()))
            )
        );
        assert!(project_file_name(&files[..2]).is_err());
    }
}

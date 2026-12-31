use std::collections::BTreeMap;
use std::path::Path;

use dataviz_credential_safety::Finding;
use dataviz_service_core::{ServiceError, ServiceResult};
use dataviz_service_hydration as hydration_crate;
use dataviz_service_migration::{
    credentials::CredentialScanReport,
    dataset::{DatasetColumn, Datasets, MaterializedDataset},
    ports::{HydrationFailure, HydrationLimits, PbixImportFailure, PowerBiHydration, SourceStatus},
    powerbi_import::pbix_failure,
    source_ast::SourceAst,
};
use dataviz_service_pbix as pbix_crate;
use dataviz_service_powerquery as pq_crate;
use serde::de::DeserializeOwned;
use serde_json::json;

pub(super) fn convert_ast<T: DeserializeOwned>(ast: &SourceAst) -> ServiceResult<T> {
    serde_json::from_value(ast.to_value()).map_err(ServiceError::internal)
}

pub(super) fn from_ast_value<T: serde::Serialize>(ast: &T) -> ServiceResult<SourceAst> {
    let value = serde_json::to_value(ast).map_err(ServiceError::internal)?;
    SourceAst::from_value(value).map_err(ServiceError::internal)
}

pub(super) fn to_pq_limits(limits: &HydrationLimits) -> pq_crate::HydrationLimits {
    pq_crate::HydrationLimits {
        max_rows: usize::try_from(limits.max_rows).unwrap_or(usize::MAX),
        max_cells: usize::try_from(limits.max_cells).unwrap_or(usize::MAX),
        max_decoder_calls: usize::try_from(limits.max_decoder_calls).unwrap_or(usize::MAX),
        max_output_bytes: usize::try_from(limits.max_output_bytes).unwrap_or(usize::MAX),
        max_seconds: limits.max_seconds,
    }
}

pub(super) fn to_pbix_limits(limits: &HydrationLimits) -> pbix_crate::HydrationLimits {
    pbix_crate::HydrationLimits {
        max_rows: usize::try_from(limits.max_rows).unwrap_or(usize::MAX),
        max_cells: usize::try_from(limits.max_cells).unwrap_or(usize::MAX),
        max_decoder_calls: usize::try_from(limits.max_decoder_calls).unwrap_or(usize::MAX),
        max_output_bytes: usize::try_from(limits.max_output_bytes).unwrap_or(usize::MAX),
        max_seconds: limits.max_seconds,
        max_memory_bytes: pbix_crate::MEMORY_CAP_BYTES,
    }
}

fn static_kind(kind: &str) -> &'static str {
    match kind {
        "sensitive_field" => "sensitive_field",
        "bearer_token" => "bearer_token",
        "embedded_secret" => "embedded_secret",
        "connection_string" => "connection_string",
        "api_key" => "api_key",
        "password" => "password",
        _ => "embedded_secret",
    }
}

fn static_severity(severity: &str) -> &'static str {
    match severity {
        "critical" => "critical",
        "high" => "high",
        "medium" => "medium",
        "low" => "low",
        _ => "high",
    }
}

pub(super) fn map_pbix_scan(
    scan: &pbix_crate::types::CredentialScanReport,
) -> CredentialScanReport {
    CredentialScanReport {
        findings: scan
            .findings
            .iter()
            .map(|f| Finding {
                kind: static_kind(&f.kind),
                severity: static_severity(&f.severity),
                source: f.source.clone(),
                line: f.line,
                message: f.message.clone(),
            })
            .collect(),
        scanned_files: scan.scanned_files,
        redactions: scan.redactions,
        skipped_files: scan.skipped_files,
    }
}

pub(super) fn from_pbix_hydration(
    hydration: &pbix_crate::types::PbixModelHydration,
) -> PowerBiHydration {
    let datasets: Datasets = hydration
        .datasets
        .iter()
        .map(|(name, ds)| {
            (
                name.clone(),
                MaterializedDataset {
                    name: ds.name.clone(),
                    parquet_path: ds.parquet_path.clone(),
                    schema: ds
                        .schema
                        .iter()
                        .map(|c| DatasetColumn {
                            name: c.name.clone(),
                            data_type: c.data_type.clone(),
                            nullable: c.nullable,
                        })
                        .collect(),
                    row_count: ds.row_count,
                    aliases: ds.aliases.clone(),
                    omitted_columns: Vec::new(),
                },
            )
        })
        .collect();
    let sources = hydration
        .sources
        .iter()
        .map(|(name, st)| {
            let stored = st.status == "materialized";
            (
                name.clone(),
                SourceStatus {
                    status: st.status.clone(),
                    reason: (!stored).then(|| "connector_not_supported".to_owned()),
                    rows: stored.then_some(st.rows as u64),
                    partitions: st.partitions as u64,
                },
            )
        })
        .collect();
    let decoder_sha256 =
        (!hydration.decoder_sha256.is_empty()).then(|| hydration.decoder_sha256.clone());
    let decoder_versions =
        (!hydration.decoder_versions.is_empty()).then(|| json!(hydration.decoder_versions));
    PowerBiHydration {
        datasets,
        sources,
        decoder_sha256,
        decoder_versions,
    }
}

pub(super) fn from_pq_hydration(hydration: pq_crate::PowerBIHydration) -> PowerBiHydration {
    let datasets: Datasets = hydration
        .datasets
        .into_iter()
        .map(|(name, ds)| {
            (
                name,
                MaterializedDataset {
                    name: ds.name,
                    parquet_path: ds.parquet_path,
                    schema: ds
                        .schema
                        .into_iter()
                        .map(|c| DatasetColumn {
                            name: c.name,
                            data_type: c.data_type,
                            nullable: c.nullable,
                        })
                        .collect(),
                    row_count: ds.row_count,
                    aliases: ds.aliases,
                    omitted_columns: Vec::new(),
                },
            )
        })
        .collect();
    let sources = hydration
        .sources
        .into_iter()
        .map(|(name, st)| {
            (
                name,
                SourceStatus {
                    status: st.status,
                    reason: st.reason,
                    rows: st.rows.map(|r| r as u64),
                    partitions: st.partitions as u64,
                },
            )
        })
        .collect();
    PowerBiHydration {
        datasets,
        sources,
        decoder_sha256: hydration.decoder_sha256,
        decoder_versions: None,
    }
}

pub(super) fn from_hydration_datasets(
    datasets: BTreeMap<String, hydration_crate::MaterializedDataset>,
) -> Datasets {
    datasets
        .into_iter()
        .map(|(name, ds)| {
            (
                name,
                MaterializedDataset {
                    name: ds.name,
                    parquet_path: ds.parquet_path,
                    schema: ds
                        .schema
                        .into_iter()
                        .map(|c| DatasetColumn {
                            name: c.name,
                            data_type: c.data_type,
                            nullable: c.nullable,
                        })
                        .collect(),
                    row_count: ds.row_count,
                    aliases: ds.aliases,
                    omitted_columns: ds.omitted_columns,
                },
            )
        })
        .collect()
}

fn fill_missing_tables(
    hydration: &mut PowerBiHydration,
    datasets: Datasets,
    sources: Vec<(String, SourceStatus)>,
) {
    for (name, status) in sources {
        let filled = datasets.contains_key(&name) && !hydration.datasets.contains_key(&name);
        match hydration
            .sources
            .iter_mut()
            .find(|(known, _)| *known == name)
        {
            Some((_, known)) if filled => *known = status,
            Some(_) => {}
            None => hydration.sources.push((name, status)),
        }
    }
    for (name, dataset) in datasets {
        hydration.datasets.entry(name).or_insert(dataset);
    }
}

pub(super) async fn hydrate_model_cache(
    model_cache: Option<&Path>,
    mut hydration: PowerBiHydration,
    limits: &HydrationLimits,
    output_dir: &Path,
) -> Result<PowerBiHydration, HydrationFailure> {
    let Some(cache_path) = model_cache else {
        return Ok(hydration);
    };
    let pbix_limits = to_pbix_limits(limits);
    let decoded = match pbix_crate::decode_model_cache(
        cache_path.to_owned(),
        pbix_limits,
        Some(output_dir.to_owned()),
    )
    .await
    {
        Ok(output) => from_pbix_hydration(&output.hydration),
        Err(error)
            if !hydration.datasets.is_empty()
                && error.code != pbix_crate::PbixRejectionCode::Security =>
        {
            tracing::warn!(reason = %error.reason, "powerbi_model_cache_ignored");
            return Ok(hydration);
        }
        Err(error) => {
            return Err(HydrationFailure::Service(pbix_failure(
                PbixImportFailure::Model {
                    reason: error.reason,
                },
            )));
        }
    };
    fill_missing_tables(&mut hydration, decoded.datasets, decoded.sources);
    if hydration.decoder_sha256.is_none() {
        hydration.decoder_sha256 = decoded.decoder_sha256;
    }
    if hydration.decoder_versions.is_none() {
        hydration.decoder_versions = decoded.decoder_versions;
    }
    Ok(hydration)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dataset(name: &str, row_count: usize) -> MaterializedDataset {
        MaterializedDataset {
            name: name.to_owned(),
            parquet_path: Path::new("rows.parquet").to_owned(),
            schema: Vec::new(),
            row_count,
            aliases: BTreeMap::new(),
            omitted_columns: Vec::new(),
        }
    }

    #[test]
    fn a_table_filled_from_the_cache_is_no_longer_reported_as_missing() {
        let state = |name: &str, status: &str, rows| {
            let reason = (status != "materialized").then(|| "connector_not_supported".to_owned());
            let state = SourceStatus {
                status: status.to_owned(),
                reason,
                rows,
                partitions: 1,
            };
            (name.to_owned(), state)
        };
        let mut hydration = PowerBiHydration {
            sources: vec![
                state("Orders", "external_data_required", None),
                state("Regions", "materialized", Some(3)),
                state("Lost", "external_data_required", None),
            ],
            ..PowerBiHydration::default()
        };
        hydration
            .datasets
            .insert("Regions".to_owned(), dataset("Regions", 3));
        let cached = ["Orders", "Regions", "Dates"];
        fill_missing_tables(
            &mut hydration,
            cached
                .map(|name| (name.to_owned(), dataset(name, 9)))
                .into(),
            cached
                .map(|name| state(name, "materialized", Some(9)))
                .into(),
        );
        let rows: Vec<_> = hydration
            .sources
            .iter()
            .map(|(name, status)| (name.as_str(), status.is_materialized(), status.rows))
            .collect();
        assert_eq!(
            rows,
            [
                ("Orders", true, Some(9)),
                ("Regions", true, Some(3)),
                ("Lost", false, None),
                ("Dates", true, Some(9)),
            ]
        );
        assert_eq!(hydration.datasets.len(), 3);
        assert_eq!(hydration.datasets["Regions"].row_count, 3);
    }

    async fn hydrate_with_cache(
        cache: &[u8],
        datasets: &[&str],
        max_seconds: f64,
    ) -> Result<PowerBiHydration, HydrationFailure> {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("cache.abf");
        std::fs::write(&path, cache).unwrap();
        let mut hydration = PowerBiHydration::default();
        for name in datasets {
            hydration
                .datasets
                .insert((*name).to_owned(), dataset(name, 3));
        }
        let limits = HydrationLimits {
            max_seconds,
            ..HydrationLimits::default()
        };
        hydrate_model_cache(Some(&path), hydration, &limits, folder.path()).await
    }

    #[tokio::test]
    async fn an_unreadable_model_cache_is_a_final_error() {
        for (cache, max_seconds) in [(&b"model-cache"[..], 300.0), (&[0; 4096][..], 1e-9)] {
            let failure = hydrate_with_cache(cache, &[], max_seconds).await;
            let Err(HydrationFailure::Service(error)) = failure else {
                panic!("the cache must be refused with a service error");
            };
            assert_eq!(
                (error.status, error.code.as_str()),
                (422, "PBIX_EXTRACTION_FAILED")
            );
        }
    }

    #[tokio::test]
    async fn an_unreadable_model_cache_keeps_the_tables_already_loaded() {
        let kept = hydrate_with_cache(b"model-cache", &["Sales"], 300.0)
            .await
            .unwrap();
        assert_eq!(kept.datasets.keys().collect::<Vec<_>>(), ["Sales"]);
    }
}

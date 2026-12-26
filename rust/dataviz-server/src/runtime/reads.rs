use super::*;
use dataviz_service_core::Version;
use versions::{VersionCache, current_revision};

pub(super) struct Reads {
    store: Arc<st::PostgresStore>,
    versions: VersionCache<Value>,
}
impl Reads {
    pub fn new(store: Arc<st::PostgresStore>) -> Self {
        Self {
            store,
            versions: VersionCache::default(),
        }
    }
}

fn normalize(mut v: st::QueryVersion) -> ServiceResult<Value> {
    if let (Some(semantic), Some(presentation), Some(interaction)) =
        (&v.semantic_model, &v.presentation_ir, &v.interaction_ir)
    {
        let snapshot =
            st::canonical_ir_snapshot(Some(semantic), Some(presentation), Some(interaction))?;
        if snapshot.checksum != v.checksum {
            return Err(st::runtime_materialization(
                "Persisted canonical version checksum does not match its three-IR content.",
            ));
        }
        v.semantic_model = Some(snapshot.ir.semantic.to_value());
        v.presentation_ir = Some(snapshot.ir.presentation);
        v.interaction_ir = Some(snapshot.ir.interaction);
    }
    Ok(
        json!({"semantic_model":v.semantic_model,"presentation_ir":v.presentation_ir,"interaction_ir":v.interaction_ir,"checksum":v.checksum,"dataset_binding_sha256":v.dataset_binding_sha256,"runtime_revision":v.runtime_revision}),
    )
}

fn snapshot_binding(row: st::SnapshotQueryMetadata) -> ServiceResult<q::SnapshotBinding> {
    Ok(q::SnapshotBinding {
        runtime_revision: row.runtime_revision,
        checksum: Some(row.checksum),
        dataset_binding_sha256: Some(row.dataset_binding_sha256),
        binding_identity: row.binding_identity,
        snapshot: row
            .snapshot
            .map(|s| {
                Ok::<_, ServiceError>(q::BoundSnapshot {
                    manifest: s.manifest.to_value()?,
                    manifest_sha256: s.manifest_sha256,
                    dataset_name: s.dataset_name,
                })
            })
            .transpose()?,
    })
}

#[async_trait]
impl q::QueryReads for Reads {
    async fn lifecycle_lease(&self, t: &str) -> ServiceResult<Box<dyn Send + Sync>> {
        Ok(Box::new(self.store.lifecycle_lease(t).await?))
    }
    async fn version_state(&self, t: &str, p: &str, v: &str) -> ServiceResult<q::VersionState> {
        let state = self.store.version_state(t, p, v).await?;
        Ok(q::VersionState {
            revision: state.revision,
            readable: state.readable,
        })
    }
    async fn query_version_row(
        &self,
        t: &str,
        v: &str,
        known: Option<&str>,
    ) -> ServiceResult<Arc<Value>> {
        let revision = match known {
            Some(revision) => Some(revision.to_owned()),
            None => current_revision(&self.store, t, v).await?,
        };
        if let Some(revision) = revision
            && let Some(row) = self.versions.get(t, v, &revision)
        {
            return Ok(row);
        }
        let row = self.store.query_version_row(t, v).await?;
        let revision = row.runtime_revision.clone();
        let row = blocking(move || normalize(row)).await?;
        Ok(self.versions.put(t, v, revision, row))
    }
    async fn snapshot_query_metadata(
        &self,
        t: &str,
        v: &str,
        d: &str,
    ) -> ServiceResult<Option<q::SnapshotBinding>> {
        self.store
            .snapshot_query_metadata(t, v, d)
            .await?
            .map(snapshot_binding)
            .transpose()
    }
    async fn snapshot_query_metadata_batch(
        &self,
        t: &str,
        v: &str,
        datasources: &[String],
    ) -> ServiceResult<Vec<ServiceResult<Option<q::SnapshotBinding>>>> {
        let rows = self
            .store
            .snapshot_query_metadata_batch(t, v, datasources)
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| row.and_then(|row| row.map(snapshot_binding).transpose()))
            .collect())
    }
    async fn query_dataset(&self, t: &str, v: &str, d: &str, max: usize) -> ServiceResult<Value> {
        let row = self.store.query_dataset_row(t, v, d).await?;
        let name = d.to_owned();
        blocking(move || {
            let mut result = normalize(row.version)?;
            result["status"] = json!(match row.status {
                st::DatasetStatus::Ready
                    if row
                        .dataset
                        .as_ref()
                        .and_then(|x| x["rows"].as_array())
                        .is_some_and(|x| x.len() > max) =>
                    "oversized",
                st::DatasetStatus::Ready => "ready",
                st::DatasetStatus::Missing => "missing",
                st::DatasetStatus::Oversized => "oversized",
                st::DatasetStatus::Malformed => "malformed",
            });
            let mut data = row.dataset.unwrap_or(Value::Null);
            if result["status"] == "ready"
                && data["scalar_types"].as_object().is_some_and(|rows| {
                    rows.values().any(|tags| {
                        tags.as_object()
                            .is_some_and(|fields| fields.values().any(|tag| tag == "timestamp"))
                    })
                })
            {
                q::decode_dataset(&data, &name)?;
                for row in data["scalar_types"]
                    .as_object_mut()
                    .into_iter()
                    .flat_map(|r| r.values_mut())
                {
                    for tag in row.as_object_mut().into_iter().flat_map(|r| r.values_mut()) {
                        if *tag == "timestamp" {
                            *tag = json!("datetime");
                        }
                    }
                }
            }
            result["dataset"] = data;
            Ok(result)
        })
        .await
    }
    async fn get_version(&self, t: &str, v: &str) -> ServiceResult<Version> {
        self.store.get_version(t, v).await
    }
    async fn authorization_grants(
        &self,
        t: &str,
        p: &str,
        o: &str,
        project: &str,
        v: &str,
    ) -> ServiceResult<BTreeSet<String>> {
        let (mut roles, _) = self
            .store
            .authorization_grants(t, p, o, Some(project), Some(v))
            .await?;
        roles.extend(self.store.data_roles(t, project, p).await?);
        Ok(roles)
    }
    async fn runtime_revision(&self, t: &str, v: &str) -> ServiceResult<Option<String>> {
        current_revision(&self.store, t, v).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_versions_bind_all_three_documents() -> ServiceResult<()> {
        let mut version = st::QueryVersion {
            semantic_model: Some(json!({"schema_version":"2.0.0","name":"Orders"})),
            presentation_ir: Some(
                json!({"schema_version":"1.0.0","doc_id":"document","pages":[{"page_id":"p","name":"Overview"}]}),
            ),
            interaction_ir: Some(
                json!({"schema_version":"1.1.0","doc_id":"document","pages":[{"page_id":"p"}]}),
            ),
            checksum: String::new(),
            dataset_binding_sha256: None,
            runtime_revision: "v".into(),
        };
        let canonical = st::canonical_ir_snapshot(
            version.semantic_model.as_ref(),
            version.presentation_ir.as_ref(),
            version.interaction_ir.as_ref(),
        )?;
        assert!(normalize(version.clone()).is_err());
        version.checksum = canonical.checksum;
        let result = normalize(version.clone())?;
        assert_eq!(result["semantic_model"], canonical.payload["semantic"]);
        version.interaction_ir = Some(
            json!({"schema_version":"1.1.0","doc_id":"document","pages":[{"page_id":"missing"}]}),
        );
        assert_eq!(
            normalize(version).unwrap_err().code,
            st::PUBLICATION_CONFLICT
        );
        Ok(())
    }
}

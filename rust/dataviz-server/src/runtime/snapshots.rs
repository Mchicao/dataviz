use super::*;
use chrono::{DateTime, TimeDelta, Utc};

fn prepared(snapshot: q::PreparedSnapshot) -> ServiceResult<st::PreparedSnapshot> {
    let manifest = st::DatasetManifest::from_value(&value(snapshot.manifest)?)?;
    if manifest.sha256()? != snapshot.manifest_sha256 {
        return Err(st::runtime_materialization(
            "Dataset manifest digest mismatch.",
        ));
    }
    Ok(st::PreparedSnapshot {
        manifest,
        manifest_sha256: snapshot.manifest_sha256,
        manifest_key: snapshot.manifest_key,
        dataset_name: snapshot.dataset_name,
    })
}

#[async_trait]
impl st::DatasetSnapshotStorage for Storage {
    async fn prepare(&self, t: &str, d: &str, raw: &Value) -> ServiceResult<st::PreparedSnapshot> {
        if let Some(key) = raw.get("pending_parquet").and_then(Value::as_str) {
            let parquet = self
                .pending
                .lock()
                .map_err(|_| ServiceError::internal("Snapshot registry unavailable"))?
                .remove(key)
                .ok_or_else(|| ServiceError::bad_request("Invalid dataset reference"))?;
            return prepared(self.storage.prepare_parquet(t, d, parquet).await?);
        }
        let dataset = raw.clone();
        let name = d.to_owned();
        let data = blocking(move || q::decode_dataset(&dataset, &name)).await?;
        prepared(self.storage.prepare(t, d, data, None).await?)
    }
    async fn load(
        &self,
        t: &str,
        m: &st::DatasetManifest,
        name: &str,
        hash: &str,
    ) -> ServiceResult<Value> {
        let manifest = q::manifest_from_dict(m.to_value()?)?;
        let data = self.storage.load(t, &manifest, name, hash, true).await?;
        blocking(move || data.encode()).await
    }
    async fn normalize_dataset(&self, name: &str, raw: &Value) -> ServiceResult<Value> {
        let name = name.to_owned();
        let data = raw.clone();
        blocking(move || q::decode_dataset(&data, &name)?.encode()).await
    }
    async fn assert_publication_unfenced(&self, t: &str) -> ServiceResult<()> {
        self.storage.assert_publication_unfenced(t).await
    }
    async fn scan_unreachable(
        &self,
        t: &str,
        reachable: &BTreeSet<String>,
        cutoff: DateTime<Utc>,
    ) -> ServiceResult<st::SnapshotScan> {
        let scan = self
            .storage
            .scan_unreachable(t, reachable, cutoff, TimeDelta::zero())
            .await?;
        Ok(st::SnapshotScan {
            candidates: scan.candidates().clone(),
            ..Default::default()
        })
    }
    async fn begin_collection(&self, t: &str) -> ServiceResult<String> {
        self.storage.begin_collection(t).await
    }
    async fn collect_unreachable(
        &self,
        t: &str,
        reachable: &BTreeSet<String>,
        cutoff: DateTime<Utc>,
        fence: &str,
        guard: &dyn st::BeforeDelete,
        prior: Option<&st::SnapshotScan>,
    ) -> ServiceResult<i64> {
        let scan = self
            .storage
            .scan_unreachable(t, reachable, cutoff, TimeDelta::zero())
            .await?;
        if prior.is_some_and(|old| scan.candidates() != &old.candidates) {
            return Err(st::runtime_materialization(
                "Dataset collection candidates changed.",
            ));
        }
        let count = self
            .storage
            .collect_unreachable(t, reachable, fence, scan, || guard.before_delete())
            .await?;
        i64::try_from(count).map_err(ServiceError::internal)
    }
    async fn finish_collection(&self, t: &str, owner: &str) -> ServiceResult<()> {
        self.storage.finish_collection(t, owner).await
    }
    async fn abort_collection(&self, t: &str, owner: &str) {
        self.storage.abort_collection(t, owner).await
    }
}

#[async_trait]
impl st::TenantCache for Storage {
    async fn evict_tenant(&self, t: &str) -> ServiceResult<()> {
        self.executor.evict_tenant(t).await?;
        self.storage.evict_tenant(t).await
    }
    async fn close(&self) {
        if let Err(e) = self.executor.close().await {
            tracing::error!(code=%e.code,"DuckDB shutdown failed")
        }
    }
}

fn typed_dataset(mut data: q::Dataset) -> ServiceResult<q::Dataset> {
    for cell in data.rows.iter_mut().flatten() {
        if let q::Cell::Timestamp(timestamp) = cell {
            *cell = q::Cell::Scalar(
                q::Scalar::timestamp(timestamp)
                    .map_err(|_| ServiceError::bad_request("Invalid dataset scalar encoding"))?,
            );
        }
    }
    Ok(data)
}

#[async_trait]
impl st::RuntimeResults for Storage {
    async fn materialize_runtime_results(
        &self,
        plan: &Value,
        model: &Value,
        datasets: &Value,
    ) -> ServiceResult<Value> {
        let (plan, model, datasets) = (plan.clone(), model.clone(), datasets.clone());
        let (plan, model, datasets) = blocking(move || {
            let datasets = q::deserialize_datasets(&datasets)?
                .into_iter()
                .map(|(k, v)| Ok((k, Arc::new(typed_dataset(v)?))))
                .collect::<ServiceResult<BTreeMap<_, _>>>()?;
            Ok((
                from_value::<q::RenderPlan>(plan)?,
                Arc::new(from_value::<q::SemanticModel>(model)?),
                Arc::new(datasets),
            ))
        })
        .await?;
        let runner = q::MemoryVisualRunner {
            model: model.clone(),
            datasets,
            parameters: Default::default(),
            limits: self.executor.limits().clone(),
            forecasts: Some(Arc::new(Forecast)),
        };
        q::materialize_runtime_results(&plan, &model, None, Arc::new(runner), Default::default())
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use q::VisualQueryRunner;

    #[test]
    fn manifest_conversion_preserves_digest_and_rejects_tampering() -> ServiceResult<()> {
        let blob = "a".repeat(64);
        let manifest = q::manifest_from_dict(json!({
            "tenant_id":"t","datasource":"café","schema":[{"name":"x","physical_type":"int64","nullable":false}],
            "logical_content_sha256":"e".repeat(64),"files":[{"reference":format!("tenants/t/datasets/blobs/sha256/aa/{blob}.parquet"),"sha256":blob,"bytes":101,"rows":1}],
            "total_rows":1,"provenance_references":[]
        }))?;
        let mut snapshot = q::PreparedSnapshot {
            manifest_sha256: manifest.sha256()?,
            manifest,
            manifest_key: "index".into(),
            dataset_name: "dataset".into(),
        };
        let stored = prepared(snapshot.clone())?;
        assert_eq!(
            q::manifest_from_dict(stored.manifest.to_value()?)?,
            snapshot.manifest
        );
        snapshot.manifest_sha256 = "f".repeat(64);
        assert!(prepared(snapshot).is_err());
        Ok(())
    }
    #[tokio::test]
    async fn typed_timestamp_aggregation_keeps_distinct_instants() -> ServiceResult<()> {
        let input = q::decode_dataset(
            &json!({"columns":["day","x"],
            "rows":[{"day":"2017-11-08T00:00:00","x":2},{"day":"2017-11-08T00:00:00.000000001","x":6},{"day":"2017-11-08T00:00:00","x":3}],
            "scalar_encoding_version":1,"scalar_types":{"0":{"day":"timestamp"},"1":{"day":"timestamp"},"2":{"day":"timestamp"}}}),
            "d",
        )?;
        let runner = q::MemoryVisualRunner {
            model: Arc::new(q::SemanticModel::default()),
            datasets: Arc::new(BTreeMap::from([(
                "d".into(),
                Arc::new(typed_dataset(input)?),
            )])),
            parameters: Default::default(),
            limits: Default::default(),
            forecasts: None,
        };
        let query = from_value(
            json!({"from_datasource":"d","select":[{"expression":{"kind":"field_ref","name":"day"}},{"alias":"total","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"x"}]}}],"group_by":[{"kind":"field_ref","name":"day"}]}),
        )?;
        let dataset = runner.execute_query(query).await?;
        assert_eq!(
            dataset.encode()?["rows"],
            json!([{"day":"2017-11-08T00:00:00","total":5},{"day":"2017-11-08T00:00:00.000000001","total":6}])
        );
        Ok(())
    }
}

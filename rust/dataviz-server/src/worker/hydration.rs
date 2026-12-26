use std::path::Path;

use super::cache;
use async_trait::async_trait;
use dataviz_service_migration::{
    ports::{HydrationFailure, HydrationLimits, PowerBiDatasetHydrator, PowerBiHydration},
    source_ast::SourceAst,
};
use dataviz_service_powerquery as pq;

pub(super) struct PowerQuery {
    decoder: pq::EmbeddedMDecoder,
}

impl PowerQuery {
    pub(super) fn new() -> Self {
        Self {
            decoder: pq::EmbeddedMDecoder::in_process(),
        }
    }
}

#[async_trait]
impl PowerBiDatasetHydrator for PowerQuery {
    async fn hydrate_powerbi_datasets(
        &self,
        source_ast: &SourceAst,
        limits: &HydrationLimits,
        output_dir: &Path,
    ) -> Result<PowerBiHydration, HydrationFailure> {
        let ast: pq::SourceAst =
            cache::convert_ast(source_ast).map_err(HydrationFailure::Service)?;
        let pq_limits = cache::to_pq_limits(limits);
        let hydration = pq::hydrate_powerbi_datasets_async(
            ast,
            output_dir.to_owned(),
            Some(self.decoder.clone()),
            pq_limits,
            None,
            None,
            None,
        )
        .await
        .map_err(HydrationFailure::Service)?;
        Ok(cache::from_pq_hydration(hydration))
    }

    async fn hydrate_pbip_model_cache(
        &self,
        _source_ast: &SourceAst,
        model_cache: Option<&Path>,
        hydration: PowerBiHydration,
        limits: &HydrationLimits,
        output_dir: &Path,
    ) -> Result<PowerBiHydration, HydrationFailure> {
        cache::hydrate_model_cache(model_cache, hydration, limits, output_dir).await
    }
}

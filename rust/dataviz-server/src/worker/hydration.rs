use std::path::Path;

use super::cache;
use async_trait::async_trait;
use dataviz_service_migration::{
    ports::{HydrationFailure, HydrationLimits, PowerBiDatasetHydrator, PowerBiHydration},
    source_ast::SourceAst,
};
use dataviz_service_powerquery as pq;
use serde_json::{Value, json};

fn prepare_calculated_tables(root: &mut pq::SourceNode) {
    let mut pending = vec![root];
    while let Some(table) = pending.pop() {
        if table.origin_tag != "table" {
            pending.extend(&mut table.children);
            continue;
        }
        let partition = table.children.iter().any(|n| {
            n.origin_tag == "partition"
                && n.attributes.get("source_kind").and_then(Value::as_str) == Some("calculated")
        });
        let tom = table
            .raw_payload
            .as_ref()
            .and_then(|p| p.get("partitions"))
            .and_then(Value::as_array)
            .is_some_and(
                |parts| matches!(parts.as_slice(),[p] if p["source"]["type"]=="calculated"),
            );
        if !partition && !tom {
            continue;
        }
        let mut fields = Vec::new();
        for column in &mut table.children {
            if !matches!(column.origin_tag.as_str(), "column" | "calculated_column") {
                continue;
            }
            let source = column.attributes.get("source_column").cloned();
            let expression = if tom {
                column
                    .raw_payload
                    .as_ref()
                    .and_then(|p| p.get("expression"))
            } else {
                column.attributes.get("expression")
            };
            let kind = if expression.is_some() {
                "calculated"
            } else {
                "calculatedTableColumn"
            };
            fields.push(json!({"name":column.name,"sourceColumn":source,"dataType":column.attributes.get("tmdl_data_type"),"type":kind,"expression":expression}));
            column.kind = pq::NodeKind::Field;
            column.origin_tag = "column".into();
            column
                .attributes
                .insert("source_column".into(), column.name.clone().into());
        }
        table
            .raw_payload
            .get_or_insert_default()
            .insert("columns".into(), fields.into());
    }
}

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
        let mut ast: pq::SourceAst =
            cache::convert_ast(source_ast).map_err(HydrationFailure::Service)?;
        prepare_calculated_tables(&mut ast.root);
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

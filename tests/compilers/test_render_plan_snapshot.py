
from __future__ import annotations

from core.contracts.interaction_ir import (
    CrossFilterBehavior,
    CrossFilterRule,
    DrillSpec,
    FilterCondition,
    FilterOperator,
    FilterScope,
    InteractionIR,
    NavigationAction,
    NavigationKind,
    PageInteractionSpec,
    SelectionContract,
    TooltipSpec,
)


def _interaction() -> InteractionIR:
    return InteractionIR(
        schema_version="1.1.0",
        doc_id="inter-1",
        pages=(
            PageInteractionSpec(
                page_id="overview",
                cross_filters=(
                    CrossFilterRule(
                        rule_id="cf_sales_to_kpi",
                        source_visual_id="sales_by_region",
                        target_visual_ids=("total_kpi", "region_filter"),
                        behavior=CrossFilterBehavior.FILTER,
                    ),
                    CrossFilterRule(
                        rule_id="cf_highlight",
                        source_visual_id="total_kpi",
                        target_visual_ids=("sales_by_region",),
                        behavior=CrossFilterBehavior.HIGHLIGHT,
                    ),
                    CrossFilterRule(
                        rule_id="cf_none",
                        source_visual_id="total_kpi",
                        target_visual_ids=("region_filter",),
                        behavior=CrossFilterBehavior.NONE,
                    ),
                ),
                drills=(
                    DrillSpec(
                        drill_id="drill_sales",
                        target_visual_id="sales_by_region",
                        hierarchy_levels=("region", "order_id"),
                    ),
                ),
                navigations=(
                    NavigationAction(
                        action_id="nav_details",
                        trigger_source_id="sales_by_region",
                        kind=NavigationKind.PAGE_NAV,
                        target_page_id="details",
                    ),
                    NavigationAction(
                        action_id="nav_external",
                        trigger_source_id="total_kpi",
                        kind=NavigationKind.URL_NAV,
                        target_url="https://example.com",
                    ),
                ),
                selections=(
                    SelectionContract(
                        selection_id="sel_region",
                        source_visual_id="sales_by_region",
                        target_field="region",
                    ),
                ),
                tooltips=(
                    TooltipSpec(
                        tooltip_id="tt_sales",
                        source_visual_id="sales_by_region",
                    ),
                ),
                filters=(
                    FilterCondition(
                        filter_id="f_page",
                        name="Region",
                        target_field="region",
                        operator=FilterOperator.EQUALS,
                        scope=FilterScope.PAGE,
                    ),
                ),
            ),
        ),
        global_filters=(
            FilterCondition(
                filter_id="gf_global",
                name="Global",
                target_field="region",
                operator=FilterOperator.IN,
                values=("West", "East"),
                scope=FilterScope.WORKBOOK,
            ),
        ),
    )

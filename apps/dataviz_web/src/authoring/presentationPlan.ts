import { RENDER_PLAN_SCHEMA_VERSION } from '../runtime/types';
import type { RenderPlan } from '../runtime/types';
import type { PresentationSnapshot, SemanticModel } from './types';

export function renderPlanForPresentation(
  presentation: PresentationSnapshot,
  model?: SemanticModel | null,
): RenderPlan {
  return {
    description: 'Vista previa local del editor DataVIZ',
    schema_version: RENDER_PLAN_SCHEMA_VERSION,
    visuals: presentation.visuals.map((visual) => {
      const metricRef = Object.values(visual.data_roles).find((r) => r.startsWith('measure:'));
      const metricName = metricRef ? metricRef.slice('measure:'.length) : undefined;
      const metric = model?.metrics.find((m) => m.name === metricName);
      const formatString = metric?.format_string || undefined;
      return {
        data_roles: visual.data_roles,
        format_string: formatString,
        geometry: { ...visual.geometry },
        kind: visual.kind,
        name: visual.name,
        page: 'Canvas',
        properties: {
          show_category_labels: visual.format_settings?.show_category_labels ?? true,
          show_data_labels: visual.format_settings?.show_data_labels ?? true,
        },
        title: visual.title,
        ...(visual.custom_spec ? { custom_spec: visual.custom_spec } : {}),
        ...(visual.figure ? { 'shape': visual.figure } : {}),
        ...(visual.map_style ? { map_style: visual.map_style } : {}),
      };
    }),
  };
}

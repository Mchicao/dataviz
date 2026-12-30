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
      const inline = visual.kind === 'text_box' && metricRef !== undefined;
      const formats = (inline || visual.number_formats) && Object.fromEntries(Object.values(visual.data_roles).flatMap((ref) => {
        const name = ref.slice(ref.indexOf(':') + 1);
        const format = visual.number_formats?.[name]
          ?? (ref.startsWith('measure:') ? model?.metrics.find((m) => m.name === name)?.format_string : undefined);
        return format ? [[ref, format]] : [];
      }));
      return {
        data_roles: visual.data_roles,
        format_string: formatString,
        ...(formats ? { role_formats: formats } : {}),
        geometry: { ...visual.geometry, ...(presentation.pbi_backgrounds && { z_index: visual.layer ?? 0 }) },
        ...(presentation.pbi_backgrounds && visual.tab_order && { tab_order: visual.tab_order }),
        kind: visual.kind,
        ...(visual.look && { look: visual.look_title === visual.title ? visual.look : { ...visual.look, paragraphs: undefined } }),
        name: visual.name,
        page: 'Canvas',
        properties: {
          ...visual.display_style,
          ...(presentation.pbi_backgrounds || !/^#fff(?:fff)?$/i.test(visual.format_settings.background_color) ? { background_color: visual.format_settings.background_color } : {}),
          show_title: visual.format_settings.show_title,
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

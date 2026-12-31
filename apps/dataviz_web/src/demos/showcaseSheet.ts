import type { RuntimePayload } from '../runtime/client';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../runtime/types';
import type { QueryResults, VisualLook, VisualSpec } from '../runtime/types';

export const SHOWCASE_CANVAS = { width: 1440, height: 676 };
export const PAPER = '#fffaf5';

export type Box = readonly [x: number, y: number, width: number, height: number];

export const measure = (name: string) => `measure:${name}`;
export const field = (name: string) => `field:${name}`;
export const palette = (names: readonly string[], colors: readonly string[]) => Object.fromEntries(names.map((name, index) => [name, colors[index % colors.length]]));
export const total = <T,>(items: readonly T[], value: (item: T) => number) => items.reduce((sum, item) => sum + value(item), 0);

export function createSheet() {
  const visuals: VisualSpec[] = [];
  const results: Record<string, QueryResults> = {};
  const add = (name: string, kind: string, title: string, box: Box, roles: Record<string, string>, data: QueryResults, format: string | Record<string, string>, look?: VisualLook, properties?: Record<string, unknown>) => {
    const [x, y, width, height] = box;
    const formatOf = (ref: string) => typeof format === 'string' ? format : format[ref];
    visuals.push({
      data_roles: roles, geometry: { height, width, x, y }, kind, look, name, page: 'Clinic', title,
      properties: { background_color: PAPER, show_category_labels: true, show_data_labels: kind === 'column' || kind === 'donut', show_title: true, ...properties },
      role_formats: Object.fromEntries(Object.values(roles).filter((ref) => ref.startsWith('measure:')).map((ref) => [ref, formatOf(ref)])),
    });
    results[name] = data;
  };
  const card = (index: number, title: string, value: number, format: string, box: Box) => {
    add(`kpi-${index}`, 'card', title, box, { value: measure(title) }, { [measure(title)]: value }, format);
  };
  const payload = (): RuntimePayload => ({
    plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: results },
  });
  return { add, card, payload };
}

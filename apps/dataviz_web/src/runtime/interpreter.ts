
import type {
  InterpretedRole,
  InterpretedVisual,
  QueryResults,
  RenderPlan,
  RuntimeResults,
  VisualRenderProperties,
  VisualSpec,
} from './types';
import {
  RENDER_PLAN_SCHEMA_VERSION,
  RUNTIME_RESULTS_SCHEMA_VERSION,
  SUPPORTED_VISUAL_KINDS,
} from './types';
import { fieldLabel } from '../visuals/base/title';
import { isObject } from '../interactions/slicerDefaults';

const SUPPORTED: ReadonlySet<string> = new Set(SUPPORTED_VISUAL_KINDS);

const EMPTY_RESULTS: RuntimeResults = {
  schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
  visuals: {},
};

export class RenderPlanInterpreter {
  private readonly results: RuntimeResults;

  constructor(results: RuntimeResults = EMPTY_RESULTS) {
    this.results = results;
  }

  interpret(plan: RenderPlan): InterpretedVisual[] {
    if (plan.schema_version !== RENDER_PLAN_SCHEMA_VERSION) {
      throw new Error(
        `schema_version incompatible: expected "${RENDER_PLAN_SCHEMA_VERSION}", received "${String(
          plan.schema_version ?? '',
        )}"`,
      );
    }
    const labelled = plan.metadata?.origin === 'power_bi';
    const source = plan.metadata?.source;
    const tableau = plan.metadata?.origin === 'tableau'
      || (isObject(source) && 'origin' in source && source.origin === 'tableau');
    return plan.visuals.map((spec) => this.interpretVisual(labelled ? { ...spec, role_labels: { ...qualifiedLabels(spec), ...spec.role_labels } } : spec, tableau));
  }

  private interpretVisual(spec: VisualSpec, tableau = false): InterpretedVisual {
    const { name } = spec;
    const { 'shape': figure, image, map_style, title: rawTitle, ...rest } = spec;
    const picked = pickRenderProperties(spec.properties);
    const hasLabel = Object.keys(spec.data_roles ?? {}).some((role) => /^label(?:_\d+)?$/.test(role));
    const properties = tableau && !hasLabel && picked?.show_data_labels === undefined
      ? { ...picked, show_data_labels: false }
      : picked;
    return {
      ...rest,
      custom_spec: spec.custom_spec ?? undefined,
      forecast: spec.forecast ?? undefined,
      format_string: spec.format_string ?? undefined,
      geometry: { ...spec.geometry },
      ...(image && { image }),
      ...(figure && { figure }),
      ...(map_style && { map_style }),
      name,
      properties,
      roles: RenderPlanInterpreter.resolveRoles(spec, this.results.visuals[name] ?? {}),
      ...(this.results.row_limited?.includes(name) && { row_limited: true }),
      supported: SUPPORTED.has(spec.kind),
      title: rawTitle || titleFromName(name),
    };
  }

  private static resolveRoles(
    spec: VisualSpec,
    results: QueryResults,
  ): Record<string, InterpretedRole> {
    const roles: Record<string, InterpretedRole> = {};
    const select = Array.isArray(spec.query?.select) ? spec.query.select : [];
    const aggregated = new Set(select.flatMap((item: { alias?: string; expression?: { kind?: string } }) =>
      (item.expression?.kind === 'agg' ? [`field:${item.alias}`] : [])));
    for (const [roleName, ref] of Object.entries(spec.data_roles ?? {})) {
      const data = results[ref];
      roles[roleName] = { data: ref.startsWith('measure:') || aggregated.has(ref) ? decimalNumbers(data) : data, ref };
    }
    return roles;
  }
}

function qualifiedLabels(spec: VisualSpec): Record<string, string> {
  const { input } = spec.look?.color_scale ?? {};
  const helper = 'measure:__format_color';
  return Object.fromEntries(Object.values(spec.data_roles ?? {})
    .map((ref) => [ref, fieldLabel(ref === helper && input ? input : ref)]).filter(([ref, label]) => !ref.endsWith(`:${label}`)));
}

const DECIMAL = /^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/;

export function decimalNumbers(data: InterpretedRole['data']): InterpretedRole['data'] {
  if (!Array.isArray(data)) {return DECIMAL.test(String(data)) ? Number(data) : data;}
  return data.every((value) => value === null || DECIMAL.test(String(value)))
    ? data.map((value) => (value === null ? null : Number(value))) : data;
}

function pickRenderProperties(properties: VisualRenderProperties | undefined): VisualRenderProperties | undefined {
  if (!properties) {return undefined;}
  const picked: VisualRenderProperties = {};
  if (properties.background_color !== undefined) {picked.background_color = properties.background_color;}
  if (properties.bold !== undefined) {picked.bold = properties.bold;}
  if (properties.show_category_labels !== undefined) {picked.show_category_labels = properties.show_category_labels;}
  if (properties.show_data_labels !== undefined) {picked.show_data_labels = properties.show_data_labels;}
  return Object.keys(picked).length > 0 ? picked : undefined;
}

function titleFromName(name: string): string {
  return name.replaceAll(/[_-]+/g, ' ').replaceAll(/\s+/g, ' ').trim();
}


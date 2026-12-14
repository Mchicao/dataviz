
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
import { parseCustomVisualSpec } from '../visuals/custom/spec';
import type { CustomVisualSpec } from '../visuals/custom/spec';

const SUPPORTED: ReadonlySet<string> = new Set(SUPPORTED_VISUAL_KINDS);

const EMPTY_RESULTS: RuntimeResults = {
  schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
  visuals: {},
};

function safeParseCustomSpec(payload: unknown): CustomVisualSpec | undefined {
  if (payload === undefined || payload === null) {return undefined;}
  try {
    return parseCustomVisualSpec(payload);
  } catch {
    return undefined;
  }
}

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
    const seen = new Set<string>();
    const out: InterpretedVisual[] = [];
    for (const spec of plan.visuals) {
      out.push(this.interpretVisual(spec, seen));
    }
    return out;
  }

  private interpretVisual(spec: VisualSpec, seen: Set<string>): InterpretedVisual {
    const name = (spec.name ?? '').trim();
    if (!name) {throw new Error('visual.name is required');}
    if (seen.has(name)) {throw new Error(`duplicate visual name: "${name}"`);}
    seen.add(name);

    const rawTitle = spec.title;
    return {
      custom_spec: safeParseCustomSpec(spec.custom_spec),
      format_string: spec.format_string ?? undefined,
      geometry: { ...spec.geometry },
      kind: spec.kind,
      name,
      properties: pickRenderProperties(spec.properties),
      roles: RenderPlanInterpreter.resolveRoles(spec.data_roles ?? {}, this.results.visuals[name] ?? {}),
      supported: SUPPORTED.has(spec.kind),
      title: rawTitle || titleFromName(name),
    };
  }

  private static resolveRoles(
    dataRoles: Record<string, string>,
    results: QueryResults,
  ): Record<string, InterpretedRole> {
    const roles: Record<string, InterpretedRole> = {};
    for (const [roleName, ref] of Object.entries(dataRoles)) {
      roles[roleName] = { data: results[ref], ref };
    }
    return roles;
  }
}

function pickRenderProperties(properties: VisualRenderProperties | undefined): VisualRenderProperties | undefined {
  if (!properties) {return undefined;}
  const picked: VisualRenderProperties = {};
  if (properties.show_category_labels !== undefined) {picked.show_category_labels = properties.show_category_labels;}
  if (properties.show_data_labels !== undefined) {picked.show_data_labels = properties.show_data_labels;}
  return Object.keys(picked).length > 0 ? picked : undefined;
}

export function titleFromName(name: string): string {
  return name.replaceAll(/[_-]+/g, ' ').replaceAll(/\s+/g, ' ').trim();
}


import type { RenderPlan } from '../runtime/types';

export type ReportAction =
  | { readonly kind: 'back' }
  | { readonly kind: 'page' | 'bookmark'; readonly targetPageId: string | null }
  | { readonly kind: 'drillthrough'; readonly targetPageId: string; readonly fields: readonly string[] };

export interface DrillthroughSelection {
  readonly pageId: string;
  readonly field: string;
  readonly target?: { readonly target_entity: string; readonly target_field: string };
  readonly value: string | number;
}

function record(value: unknown): Record<string, unknown> | null {
  return value && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, unknown> : null;
}

function list(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

export function reportActionsFromPlan(plan: RenderPlan): Map<string, ReportAction> {
  const actions = new Map<string, ReportAction>();
  const pages = new Set(plan.visuals.map((visual) => visual.page || 'Overview'));
  const triggers = new Set(plan.visuals.filter((visual) => !visual.query).map((visual) => visual.name));
  for (const interaction of plan.interactions ?? []) {
    if (interaction.kind === 'page_navigation' && triggers.has(interaction.source) && pages.has(interaction.target)) {
      actions.set(interaction.source, { kind: 'page', targetPageId: interaction.target });
    }
  }
  for (const rawPage of list(record(plan.metadata?.interaction_ir)?.pages)) {
    const page = record(rawPage);
    for (const rawNavigation of list(page?.navigations)) {
      const navigation = record(rawNavigation);
      const source = navigation?.trigger_source_id;
      if (!navigation || typeof source !== 'string' || !triggers.has(source)) {continue;}
      const target = navigation.target_page_id;
      const known = typeof target === 'string' && pages.has(target) ? target : null;
      if (navigation.kind === 'back') {
        actions.set(source, { kind: 'back' });
      } else if (navigation.kind === 'page_nav' && known) {
        actions.set(source, { kind: 'page', targetPageId: known });
      } else if (navigation.kind === 'bookmark' && known) {
        actions.set(source, { kind: 'bookmark', targetPageId: known });
      }
    }
    for (const rawDrill of list(page?.drills)) {
      const drill = record(rawDrill);
      const source = drill?.target_visual_id;
      const target = drill?.drill_through_page_id;
      const fields = list(drill?.hierarchy_levels);
      if (
        drill && typeof source === 'string' && triggers.has(source)
        && typeof target === 'string' && pages.has(target)
        && drill.allow_drill_down === false && drill.allow_drill_up === false
        && fields.length > 0 && fields.every((field): field is string => typeof field === 'string' && field !== '')
      ) {
        actions.set(source, { fields, kind: 'drillthrough', targetPageId: target });
      }
    }
  }
  return actions;
}

export function drillthroughFieldsByPage(
  plan: RenderPlan,
  actions: ReadonlyMap<string, ReportAction>,
): Map<string, Set<string>> {
  const fieldsByPage = new Map<string, Set<string>>();
  for (const visual of plan.visuals) {
    const action = actions.get(visual.name);
    if (action?.kind !== 'drillthrough') {continue;}
    const page = visual.page || 'Overview';
    const fields = fieldsByPage.get(page) ?? new Set<string>();
    action.fields.forEach((field) => fields.add(field));
    fieldsByPage.set(page, fields);
  }
  return fieldsByPage;
}

const DEFAULT_LABELS: Record<ReportAction['kind'], string> = {
  back: 'Atrás',
  bookmark: 'Aplicar marcador',
  drillthrough: 'Obtener detalles',
  page: 'Ir a página',
};

const ICONS: Partial<Record<ReportAction['kind'], string>> = { back: '←', drillthrough: '→' };

export interface ReportActionButtonProps {
  readonly action: ReportAction;
  readonly label?: string;
  readonly disabledReason?: string;
  readonly onActivate: () => void;
}

export function ReportActionButton({ action, label, disabledReason, onActivate }: ReportActionButtonProps) {
  const name = label?.trim() || DEFAULT_LABELS[action.kind];
  return (
    <button
      aria-label={label?.trim() ? undefined : name}
      className="dv-report-action-btn"
      data-action-kind={action.kind}
      disabled={Boolean(disabledReason)}
      onClick={onActivate}
      style={{ height: '100%', width: '100%' }}
      title={disabledReason}
      type="button"
    >
      {label?.trim() || ICONS[action.kind] || name}
    </button>
  );
}

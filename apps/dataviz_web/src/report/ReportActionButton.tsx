import type { ReactNode } from 'react';
import { isMarkRule } from '../interactions/markActions';
import { usableFilter } from '../interactions/filterRules';
import { slicerDefaults } from '../interactions/slicerDefaults';
import type { FilterCondition, SavedSort } from '../interactions/types';
import type { RenderPlan, VisualSpec } from '../runtime/types';
import { tr } from '../uiText';
import { FittedText } from '../visuals/base/FittedText';

export type ReportAction =
  | { readonly kind: 'back' }
  | { readonly kind: 'clear' }
  | { readonly kind: 'apply' }
  | { readonly kind: 'withheld' }
  | { readonly kind: 'page'; readonly targetPageId: string | null }
  | { readonly kind: 'bookmark'; readonly targetPageId: string | null; readonly show: readonly string[]; readonly hide: readonly string[]; readonly missingPageId?: string; readonly reset?: true | readonly string[]; readonly filters?: readonly FilterCondition[]; readonly sorts?: readonly SavedSort[] }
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

export interface NavigatorBookmark {
  readonly action: Extract<ReportAction, { kind: 'bookmark' }>;
  readonly label: string;
}

export const isBookmarkNavigator = (spec: VisualSpec): boolean => spec.title === 'Bookmark navigator' && !spec.query;

function savedFilters(plan: RenderPlan, parameters: Record<string, unknown> | null): readonly FilterCondition[] | null {
  const filters = list(parameters?.active_filters) as FilterCondition[];
  const names = new Set(plan.visuals.map(({ name }) => name));
  const replaced = list(parameters?.replaced);
  const replaceable = new Set<unknown>(replaced.length ? slicerDefaults(plan).map(({ slicer }) => slicer) : []);
  return replaced.every((name) => replaceable.has(name))
    && filters.every((filter) => usableFilter(filter) && names.has(filter.is_interactive_slicer ? filter.filter_id : filter.target_visual_ids?.[0] ?? '')) ? filters : null;
}

function savedSorts(plan: RenderPlan, parameters: Record<string, unknown> | null): readonly SavedSort[] | null {
  const sorts = list(parameters?.active_sorts) as SavedSort[];
  return sorts.every(({ visual_id: id, sort_by: sort }) => Array.isArray(sort) && plan.visuals.some(({ name, query }) => name === id && query)) ? sorts : null;
}

function bookmarkAction(plan: RenderPlan, navigation: Record<string, unknown>, pages: ReadonlySet<string>, marks = false): NavigatorBookmark['action'] | { readonly kind: 'withheld' } | null {
  const target = navigation.target_page_id;
  const targetPageId = typeof target === 'string' && pages.has(target) ? target : null;
  const parameters = record(navigation.parameters);
  const [show, hide] = [parameters?.show, parameters?.hide].map((names) => list(names).map(String));
  if (typeof target === 'string' && target && !targetPageId) {
    return { hide, kind: 'bookmark', missingPageId: target, show, targetPageId };
  }
  const filters = savedFilters(plan, parameters);
  const sorts = savedSorts(plan, parameters);
  if (navigation.withheld || !filters || !sorts) {return { kind: 'withheld' };}
  const reset = parameters?.resets_data === true
    ? parameters.reset_visuals === undefined ? true : list(parameters.reset_visuals).map(String)
    : undefined;
  return targetPageId || (!target && (marks || reset || show.length + hide.length)) ? { ...(filters.length && { filters }), ...(sorts.length && { sorts }), hide, kind: 'bookmark', reset, show, targetPageId } : null;
}

export function navigatorBookmarksFromPlan(plan: RenderPlan): Map<string, NavigatorBookmark[]> {
  const pages = new Set(plan.visuals.map((visual) => visual.page || 'Overview'));
  const bookmarks = new Map<string, NavigatorBookmark[]>(plan.visuals.filter(isBookmarkNavigator).map(({ name }) => [name, []]));
  if (bookmarks.size === 0) {return bookmarks;}
  for (const page of list(record(plan.metadata?.interaction_ir)?.pages)) {
    for (const rawNavigation of list(record(page)?.navigations)) {
      const navigation = record(rawNavigation);
      const label = record(navigation?.parameters)?.label;
      const action = navigation?.kind === 'bookmark' && bookmarkAction(plan, navigation, pages, true);
      if (action && action.kind === 'bookmark' && typeof label === 'string' && label.trim()) {
        bookmarks.get(String(navigation.trigger_source_id))?.push({ action, label: label.trim() });
      }
    }
  }
  return bookmarks;
}

export function reportActionsFromPlan(plan: RenderPlan): Map<string, ReportAction> {
  const actions = new Map<string, ReportAction>();
  const pages = new Set(plan.visuals.map((visual) => visual.page || 'Overview'));
  const triggers = new Set(plan.visuals.filter((visual) => !visual.query && !isBookmarkNavigator(visual)).map((visual) => visual.name));
  for (const interaction of plan.interactions ?? []) {
    if (interaction.kind === 'page_navigation' && !isMarkRule(interaction) && triggers.has(interaction.source)) {
      actions.set(interaction.source, { kind: 'page', targetPageId: pages.has(interaction.target) ? interaction.target : null });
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
      } else if (navigation.kind === 'clear_filters') {
        actions.set(source, { kind: 'clear' });
      } else if (navigation.kind === 'apply_filters') {
        actions.set(source, { kind: 'apply' });
      } else if (navigation.kind === 'page_nav' && known) {
        actions.set(source, { kind: 'page', targetPageId: known });
      } else if (navigation.kind === 'bookmark') {
        const action = bookmarkAction(plan, navigation, pages);
        if (action) {actions.set(source, action);}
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

const defaultLabels = (): Record<ReportAction['kind'], string> => ({
  apply: tr('Aplicar segmentaciones', 'Apply slicers'),
  back: tr('Atrás', 'Back'),
  bookmark: tr('Aplicar marcador', 'Apply bookmark'),
  clear: tr('Borrar segmentaciones', 'Clear slicers'),
  drillthrough: tr('Obtener detalles', 'Drill through'),
  page: tr('Ir a página', 'Go to page'),
  withheld: tr('Aplicar marcador', 'Apply bookmark'),
});

const ICONS: Partial<Record<ReportAction['kind'], string>> = { back: '←', drillthrough: '→' };

export interface ReportActionButtonProps {
  readonly action: ReportAction;
  readonly children?: ReactNode;
  readonly label?: string;
  readonly disabledReason?: string;
  readonly onActivate?: () => void;
}

export function reportActionLabel({ image, shape, title }: Pick<VisualSpec, 'image' | 'shape' | 'title'>) {
  if (title === 'image') {return image?.alt || undefined;}
  return shape?.text ?? (['actionButton', 'basicShape', 'shape'].includes(title ?? '') ? undefined : title);
}

export function ReportActionButton({ action, children, label, disabledReason, onActivate }: ReportActionButtonProps) {
  const text = label?.trim() || ICONS[action.kind];
  const name = label?.trim() || defaultLabels()[action.kind];
  return (
    <button
      aria-label={label?.trim() && !children ? undefined : name}
      data-blank={Boolean(children) || !text || undefined}
      className="dv-report-action-btn"
      data-action-kind={action.kind}
      inert={!onActivate}
      disabled={Boolean(disabledReason)}
      onClick={onActivate}
      style={{ height: '100%', minHeight: 0, minWidth: 0, width: '100%', padding: children ? 0 : '0 6px', overflow: 'hidden', whiteSpace: 'normal', containerType: 'inline-size' }}
      title={disabledReason ?? name}
      type="button"
    >
      {children ?? (text && <FittedText content={text}>{text}</FittedText>)}
    </button>
  );
}

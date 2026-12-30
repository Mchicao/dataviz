import type { FilterCondition } from '../../interactions/types';
import type { NavigationContract } from '../../interactions/navigation';
import { readsSource } from '../../interactions/planTargets';
import type { RenderPlan, RuntimeResults, VisualSpec } from '../../runtime/types';
import { tr } from '../../uiText';

interface HierarchyNavigatorDataBindings {
  readonly idField: string;
  readonly labelField: string;
  readonly parentField: string;
  readonly pathFields: readonly string[];
}

interface HierarchyNavigatorParameterBindings {
  readonly id?: string;
  readonly label?: string;
  readonly path: readonly string[];
  readonly depth?: string;
}

export interface HierarchyNavigatorSpec {
  readonly kind: 'hierarchy';
  readonly navigationId: string;
  readonly pageId: string;
  readonly sourceVisualId: string;
  readonly mode: 'recursive' | 'flat';
  readonly pathSeparator: string;
  readonly geometry: Record<string, number | string>;
  readonly data: HierarchyNavigatorDataBindings;
  readonly selectionParameters: HierarchyNavigatorParameterBindings;
  readonly filter?: {
    readonly targetField: string;
    readonly valueField: string;
  };
  readonly sourceSelection: {
    readonly emitField?: string;
    readonly listen: boolean;
  };
  readonly searchable: boolean;
}

export function navigatorFromContract(contract: NavigationContract): HierarchyNavigatorSpec | undefined {
  const record = contract as unknown as Record<string, unknown>;
  const {data} = record;
  const parameters = record.selection_parameters;
  const sourceSelection = record.source_selection;
  if (record.kind !== 'hierarchy' || !data || typeof data !== 'object') {return undefined;}
  if (!parameters || typeof parameters !== 'object' || !sourceSelection || typeof sourceSelection !== 'object') {return undefined;}
  const d = data as Record<string, unknown>;
  const p = parameters as Record<string, unknown>;
  const selection = sourceSelection as Record<string, unknown>;
  const filter = record.filter && typeof record.filter === 'object'
    ? record.filter as Record<string, unknown>
    : null;
  const mode = record.mode === 'flat' ? 'flat' : record.mode === 'recursive' ? 'recursive' : null;
  if (!mode || typeof record.page_id !== 'string' || typeof record.source_visual_id !== 'string') {return undefined;}
  return {
    kind: 'hierarchy',
    navigationId: typeof record.navigation_id === 'string' ? record.navigation_id : '',
    pageId: record.page_id,
    sourceVisualId: record.source_visual_id,
    mode,
    pathSeparator: typeof record.path_separator === 'string' ? record.path_separator : '|',
    geometry: record.geometry && typeof record.geometry === 'object'
      ? Object.fromEntries(Object.entries(record.geometry as Record<string, unknown>)
        .filter(([, item]) => typeof item === 'number' || typeof item === 'string')) as Record<string, number | string>
      : {},
    data: {
      idField: typeof d.id_field === 'string' ? d.id_field : '',
      labelField: typeof d.label_field === 'string' ? d.label_field : '',
      parentField: typeof d.parent_field === 'string' ? d.parent_field : '',
      pathFields: Array.isArray(d.path_fields) ? d.path_fields.filter((item): item is string => typeof item === 'string') : [],
    },
    selectionParameters: {
      ...(typeof p.id === 'string' && p.id ? { id: p.id } : {}),
      ...(typeof p.label === 'string' && p.label ? { label: p.label } : {}),
      path: Array.isArray(p.path) ? p.path.filter((item): item is string => typeof item === 'string') : [],
      ...(typeof p.depth === 'string' && p.depth ? { depth: p.depth } : {}),
    },
    ...(filter && typeof filter.target_field === 'string' && typeof filter.value_field === 'string' ? {
      filter: { targetField: filter.target_field, valueField: filter.value_field },
    } : {}),
    sourceSelection: {
      ...(typeof selection.emit_field === 'string' && selection.emit_field ? { emitField: selection.emit_field } : {}),
      listen: Boolean(selection.listen),
    },
    searchable: Boolean(record.searchable),
  };
}

export interface HierarchySelectionValue {
  readonly id: string;
  readonly label: string;
  readonly path: readonly string[];
}

export function hierarchyFilterValue(
  navigator: HierarchyNavigatorSpec,
  selection: HierarchySelectionValue,
  results: Record<string, unknown>,
): unknown {
  const filterField = navigator.filter?.valueField;
  if (!filterField) {return undefined;}
  if (filterField === navigator.data.idField) {return selection.id;}
  if (filterField === navigator.data.labelField) {return selection.label;}

  const filterValues = results[`field:${filterField}`];
  if (!Array.isArray(filterValues)) {return filterValues;}
  const ids = results[`field:${navigator.data.idField}`];
  if (!Array.isArray(ids)) {return undefined;}
  const index = ids.findIndex((value) => String(value) === selection.id);
  return index === -1 ? undefined : filterValues[index];
}

export function selectionFromRow(
  contract: NavigationContract,
  results: RuntimeResults['visuals'][string],
  fieldRef: string,
  value: string | number,
  rowIndex?: number,
): HierarchySelectionValue | undefined {
  const navigator = navigatorFromContract(contract);
  if (!navigator) {return undefined;}
  const selected = results[fieldRef];
  const index = rowIndex ?? (Array.isArray(selected) ? selected.findIndex((item) => String(item) === String(value)) : 0);
  const [id, label] = [navigator.data.idField, navigator.data.labelField].map((field) => {
    const column = results[`field:${field}`];
    return Array.isArray(column) ? column[index] : column;
  });
  if (id === null || id === undefined) {return undefined;}
  const text = String(label ?? id);
  return { id: String(id), label: text, path: [text] };
}

export interface NavigatorEffect {
  readonly filter?: FilterCondition;
  readonly mark?: { readonly fieldRef: string; readonly value: string };
  readonly parameters: Record<string, unknown>;
  readonly targets: VisualSpec[];
}

export function navigatorEffect(
  contract: NavigationContract,
  selection: HierarchySelectionValue,
  plan: RenderPlan,
  results: RuntimeResults,
): NavigatorEffect | undefined {
  const navigator = navigatorFromContract(contract);
  if (!navigator) {return undefined;}
  const { depth, id, label, path } = navigator.selectionParameters;
  const parameters: Record<string, unknown> = {};
  if (navigator.mode === 'flat') {
    path.forEach((parameter, index) => {
      if (parameter) {parameters[parameter] = selection.path[index] ?? 'Null';}
    });
    if (depth) {parameters[depth] = selection.path.length;}
  }
  if (id) {parameters[id] = selection.id;}
  if (label) {parameters[label] = selection.label;}
  const source = plan.visuals.find((visual) => visual.name === navigator.sourceVisualId);
  const datasource = String(source?.query?.from_datasource ?? '');
  const targets = plan.visuals.filter((visual) => (
    visual.query && visual.page === navigator.pageId && (!datasource || readsSource(visual, datasource))
  ));
  const { emitField } = navigator.sourceSelection;
  const value = source && hierarchyFilterValue(navigator, selection, results.visuals[source.name] ?? {});
  return {
    ...(navigator.filter && value !== undefined && value !== null && {
      filter: {
        filter_id: `hierarchy-navigator:${navigator.navigationId}`,
        is_interactive_slicer: true,
        name: tr('Navegador de jerarquía', 'Hierarchy Navigator'),
        operator: 'equals' as const,
        scope: 'page' as const,
        target_field: navigator.filter.targetField,
        target_visual_ids: targets.map((visual) => visual.name),
        values: [value],
      },
    }),
    ...(emitField && source && { mark: { fieldRef: `field:${emitField}`, value: selection.id } }),
    parameters,
    targets,
  };
}

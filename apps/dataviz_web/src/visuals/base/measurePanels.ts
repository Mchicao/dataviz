import type { InterpretedRole, InterpretedVisual, Scalar } from '../../runtime/types';
import { isRatioRef, roleColumn, roleLabel, tr } from './chartPrimitives';
import { roleFormat } from './data';

export interface HighlightedMeasure {
  label: string;
  values: Scalar[];
}

const PANEL_VARIANTS = new Set(['area', 'bar', 'column', 'line']);
const familyOf = (name: string): string => name.replace(/_\d+$/, '');

export const measuresOn = (visual: InterpretedVisual, family: string): [string, InterpretedRole][] => {
  const seen = new Set<string>();
  return Object.entries(visual.roles).filter(([name, role]) => {
    if (familyOf(name) !== family || !role.ref.startsWith('measure:') || seen.has(role.ref)) {return false;}
    seen.add(role.ref);
    return true;
  });
};

const hasSeriesField = (visual: InterpretedVisual, family: string): boolean => Object.entries(visual.roles).some(([name, role]) => (
  role.ref.startsWith('field:') && (/^(?:series|color)(?:_\d+)?$/.test(name) || familyOf(name) === family)
));

export function measurePanels(visual: InterpretedVisual, variant: string): { horizontal: boolean; panels: InterpretedVisual[] } | null {
  if (!PANEL_VARIANTS.has(variant)) {return null;}
  const vertical = measuresOn(visual, 'y_axis');
  const horizontal = variant === 'bar' && vertical.length === 0;
  const family = horizontal ? 'x_axis' : 'y_axis';
  const measures = measuresOn(visual, family);
  if (measures.length < 2) {return null;}
  const shared = hasSeriesField(visual, family) ? new Set<string>() : new Set(visual.look?.shared_axis);
  const groups: [string, InterpretedRole][][] = [];
  let sharedGroup: [string, InterpretedRole][] | undefined;
  for (const entry of measures) {
    if (shared.has(entry[0])) {
      if (!sharedGroup) {sharedGroup = []; groups.push(sharedGroup);}
      sharedGroup.push(entry);
    } else {
      groups.push([entry]);
    }
  }
  if (groups.length < 2) {return null;}
  const refs = new Set(measures.map(([, role]) => role.ref));
  const { look } = visual;
  const axes = look?.axes;
  const secondLook = axes?.second ? { ...look, axes: { ...axes, value: { ...axes.value, ...axes.second } } } : look;
  return {
    horizontal,
    panels: groups.map((group, index) => {
      const kept = new Set(group.map(([, role]) => role.ref));
      const title = group.map(([, role]) => roleLabel(visual, role.ref)).filter(Boolean).join(' · ') || tr(`Medida ${index + 1}`, `Measure ${index + 1}`);
      return {
        ...visual,
        look: index > 0 ? secondLook : look,
        name: `${visual.name}::${group.map(([, role]) => role.ref).join('::')}`,
        roles: Object.fromEntries(Object.entries(visual.roles).filter(([, role]) => kept.has(role.ref) || !refs.has(role.ref))),
        title,
      };
    }),
  };
}

export const MEASURE_NAMES_REF = 'field:__measure';
const CLUSTER_VARIANTS = new Set(['area', 'bar', 'column', 'line', 'percent_stacked_area', 'percent_stacked_bar', 'percent_stacked_column', 'ribbon', 'stacked_area', 'stacked_bar', 'stacked_column']);

export function clusterMeasures(visual: InterpretedVisual, variant: string): { formats: Record<string, string | null>; rows: number; visual: InterpretedVisual } | null {
  if (!CLUSTER_VARIANTS.has(variant)) {return null;}
  const sharedRoles = new Set(visual.look?.shared_axis);
  const families = visual.clustered_measures || sharedRoles.size > 1 ? ['value', 'y_axis', 'x_axis'] : ['value'];
  const family = families.find((name) => {
    const own = measuresOn(visual, name);
    if (own.length < 2 || hasSeriesField(visual, name)) {return false;}
    return name === 'value' || Boolean(visual.clustered_measures) || own.every(([role]) => sharedRoles.has(role));
  });
  if (!family) {return null;}
  const measures = measuresOn(visual, family);
  const own = Object.fromEntries(measures.map(([, role]) => [roleLabel(visual, role.ref), (visual.role_formats ? visual.role_formats[role.ref] : visual.format_string) ?? null]));
  const refs = new Set(measures.map(([, role]) => role.ref));
  const shared = Object.entries(visual.roles).filter(([, role]) => !refs.has(role.ref) && role.ref.startsWith('field:'));
  const columns = measures.map(([, role]) => roleColumn(role));
  const rows = columns.reduce((most, column) => Math.max(most, column.length), 0);
  const [main] = measures[0];
  return {
    formats: own,
    rows,
    visual: {
      ...visual,
      roles: {
        ...Object.fromEntries(shared.map(([name, role]) => {
          const column = roleColumn(role);
          return [name, { ...role, data: measures.flatMap(() => Array.from({ length: rows }, (_, row) => column[row] ?? null)) }];
        })),
        [main]: { data: columns.flatMap((column) => Array.from({ length: rows }, (_, row) => column[row] ?? null)), ref: measures[0][1].ref },
        series: { data: measures.flatMap(([, role]) => Array.from({ length: rows }, () => roleLabel(visual, role.ref))), ref: MEASURE_NAMES_REF },
      },
    },
  };
}

export function highlightedMeasures(visual: InterpretedVisual, variant: string): HighlightedMeasure[] {
  if (variant !== 'line' && variant !== 'area') {return [];}
  return measuresOn(visual, 'color').flatMap(([, role]) => {
    const values = roleColumn(role);
    const drawn = values.filter((value) => typeof value === 'number').length;
    return drawn > 0 && drawn < values.length ? [{ label: roleLabel(visual, role.ref), values }] : [];
  });
}

const VALUES_REF = 'measure:__values';

export function scatterMeasures(visual: InterpretedVisual, variant: string): { across: number; panels: InterpretedVisual[] } | null {
  if (variant !== 'scatter' || visual.clustered_measures) {return null;}
  const [across, down] = ['x_axis', 'y_axis'].map((family) => measuresOn(visual, family));
  if (across.length === 0 || down.length === 0 || across.length * down.length < 2) {return null;}
  const axes = new Set([...across, ...down].map(([name]) => name));
  const rest = Object.fromEntries(Object.entries(visual.roles).filter(([name]) => !axes.has(name)));
  const wide = across.length > 1;
  const several = wide ? across : down;
  const format = roleFormat(visual, several[0][1].ref) ?? '';
  const oneScale = several.every(([, { ref }]) => (roleFormat(visual, ref) ?? '') === format && (format !== '' || !isRatioRef(ref)));
  const split = Object.entries(rest).some(([name, { ref }]) => /^(?:color|series|detail|size)(?:_\d+)?$/.test(name) || ref.startsWith('field:'));
  if ((wide && down.length > 1) || !oneScale || split) {
    return {
      across: across.length,
      panels: down.flatMap(([, y]) => across.map(([, x]) => ({
        ...visual,
        name: `${visual.name}::${x.ref}::${y.ref}`,
        roles: { ...rest, x_axis: x, y_axis: y },
        title: `${roleLabel(visual, y.ref)} · ${roleLabel(visual, x.ref)}`,
      }))),
    };
  }
  const [, shared] = wide ? down[0] : across[0];
  const columns = several.map(([, role]) => roleColumn(role));
  const rows = columns.reduce((most, column) => Math.max(most, column.length), 0);
  const every = (read: (measure: number, row: number) => Scalar): Scalar[] => several.flatMap((_, measure) => Array.from({ length: rows }, (_unused, row) => read(measure, row)));
  const values = { data: every((measure, row) => columns[measure][row] ?? null), ref: VALUES_REF };
  const fixed = { ...shared, data: every((_, row) => roleColumn(shared)[row] ?? null) };
  return {
    across: 1,
    panels: [{
      ...visual,
      role_formats: format ? { ...visual.role_formats, [VALUES_REF]: format } : visual.role_formats,
      role_labels: { ...visual.role_labels, [VALUES_REF]: tr('Valor', 'Value') },
      roles: {
        ...rest,
        series: { data: every((measure) => roleLabel(visual, several[measure][1].ref)), ref: MEASURE_NAMES_REF },
        x_axis: wide ? values : fixed,
        y_axis: wide ? fixed : values,
      },
    }],
  };
}

export function fieldPanels(visual: InterpretedVisual, variant: string, isDate: (role: InterpretedRole) => boolean): InterpretedVisual | null {
  if ((variant !== 'line' && variant !== 'area') || visual.clustered_measures || visual.roles.row) {return null;}
  const { x_axis: across, x_axis_2: dates, y_axis: down, ...rest } = visual.roles;
  const isField = (role: InterpretedRole | undefined): role is InterpretedRole => Boolean(role?.ref.startsWith('field:'));
  if (isField(down) && isField(across) && measuresOn(visual, 'y_axis').length === 1) {
    return { ...visual, roles: { ...rest, row: down, x_axis: across, ...(dates && { x_axis_2: dates }) } };
  }
  const split = Object.entries(rest).some(([name, role]) => /^(?:color|series)(?:_\d+)?$/.test(name) && isField(role) && role.ref !== across?.ref);
  return isField(across) && isField(dates) && split && down && !isField(down) && !isDate(across) && isDate(dates)
    ? { ...visual, roles: { ...rest, row: across, x_axis: dates, y_axis: down } } : null;
}

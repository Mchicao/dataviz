import type { VisualSpec } from '../runtime/types';
import type { VisualLayoutSpec, VisualSort } from './types';
import { tr } from '../uiText';

export const FORMAT_KINDS: ReadonlySet<string> = new Set([
  'area', 'bar', 'card', 'column', 'combo', 'donut', 'funnel', 'gauge', 'kpi', 'line', 'lollipop', 'matrix', 'multi_row_card', 'pie',
  'radar', 'ribbon', 'sankey', 'scatter', 'stacked_area', 'stacked_bar', 'stacked_column', 'sunburst', 'table', 'treemap', 'waterfall', 'word_cloud',
]);
export const SORT_KINDS: ReadonlySet<string> = new Set([
  'bar', 'column', 'donut', 'lollipop', 'percent_stacked_bar', 'percent_stacked_column', 'pie', 'stacked_bar', 'stacked_column', 'table',
]);

const MEASURE_ROLES = ['value', 'y_axis', 'comparison_metric'];
export const IMPORTED_MEASURE_ROLES: Readonly<Record<string, readonly string[]>> = {
  bar: ['x_axis', 'category'], stacked_bar: ['x_axis', 'category'], table: ['label'],
};

const NUMBER_FORMATS = [
  ['#,##0.###', () => tr('General', 'General')],
  ['#,##0', () => tr('Miles · 1,235', 'Thousands · 1,235')],
  ['#,##0.00', () => tr('Decimales · 1,234.50', 'Decimals · 1,234.50')],
  ['$#,##0', () => tr('Moneda · $1,235', 'Currency · $1,235')],
  ['0.0%', () => tr('Porcentaje · 12.3%', 'Percent · 12.3%')],
] as const;

const nameOf = (ref: string): string => ref.slice(ref.indexOf(':') + 1);

interface VisualDataFormatProps {
  formatOf: (name: string) => string | undefined;
  isMetric: (name: string) => boolean;
  isPowerBi?: boolean;
  labelOf: (name: string) => string;
  onChange: (updates: Partial<VisualLayoutSpec>, message: string) => void;
  planned?: VisualSpec;
  selected: VisualLayoutSpec;
}

export function VisualDataFormat({ formatOf, isMetric, isPowerBi, labelOf, onChange, planned, selected }: VisualDataFormatProps) {
  const query = planned?.query as { limit?: number | null; select?: { alias?: string; expression?: { kind?: string } }[]; sort_by?: unknown[] } | null | undefined;
  const roles = Object.entries(selected.data_roles)
    .map(([role, ref]) => ({ name: nameOf(ref), role: role.replace(/_\d+$/, '') }))
    .filter(({ name }) => !/^__inline_\d+$/.test(name));
  const isMeasure = (name: string) => isMetric(name)
    || (query?.select ?? []).some(({ alias, expression }) => alias === name && expression?.kind !== 'field_ref');
  const namesIn = (accepted: readonly string[]) => [...new Set(roles.filter(({ role }) => accepted.includes(role)).map(({ name }) => name))];
  const measures = FORMAT_KINDS.has(selected.kind) ? namesIn([...MEASURE_ROLES, ...IMPORTED_MEASURE_ROLES[selected.kind] ?? []]).filter(isMeasure) : [];
  const grouped = roles.some(({ role }) => role === 'series' || role === 'color');
  const sortable = SORT_KINDS.has(selected.kind) && !planned?.forecast && (!planned || query) && (isPowerBi || typeof query?.limit !== 'number')
    ? namesIn(['category', 'x_axis', 'y_axis', 'value']).filter((name) => !grouped || !isMeasure(name)) : [];
  const { sort } = selected;
  const setFormat = (name: string, format: string) => {
    const formats = Object.entries({ ...selected.number_formats, [name]: format }).filter(([, code]) => code);
    onChange({ number_formats: Object.fromEntries(formats) }, tr(`Cambiar formato de ${labelOf(name)}`, `Change format of ${labelOf(name)}`));
  };
  const automatic = (name: string) => {
    const shown = Object.entries(planned?.role_formats ?? {}).find(([ref]) => nameOf(ref) === name)?.[1] ?? planned?.format_string ?? formatOf(name);
    return shown ? tr(`Automático · ${shown}`, `Automatic · ${shown}`) : tr('Automático', 'Automatic');
  };
  const directions = (name: string): [VisualSort['direction'], string][] => (isMeasure(name)
    ? [['desc', tr('mayor a menor', 'highest first')], ['asc', tr('menor a mayor', 'lowest first')]]
    : [['asc', tr('ascendente', 'ascending')], ['desc', tr('descendente', 'descending')]]);
  if (measures.length === 0 && sortable.length === 0) {return null;}
  return (
    <section className="dv-property-section">
      <h2>{tr('Formato y orden', 'Format and order')}</h2>
      {measures.map((name) => {
        const format = selected.number_formats?.[name] ?? '';
        return (
          <label key={name}>
            {tr(`Formato de ${labelOf(name)}`, `Format of ${labelOf(name)}`)}
            <select onChange={(e) => setFormat(name, e.target.value)} value={format}>
              <option value="">{format ? tr('Automático', 'Automatic') : automatic(name)}</option>
              {format && !NUMBER_FORMATS.some(([code]) => code === format) && <option value={format}>{format}</option>}
              {NUMBER_FORMATS.map(([code, label]) => <option key={code} value={code}>{label()}</option>)}
            </select>
          </label>
        );
      })}
      {sortable.length > 0 && (
        <label>
          {tr('Ordenar por', 'Sort by')}
          <select
            onChange={(e) => {
              const [direction, name] = JSON.parse(e.target.value) as [VisualSort['direction'] | null, string];
              onChange({ sort: direction ? { by: name, direction } : undefined }, tr('Cambiar orden', 'Change order'));
            }}
            value={JSON.stringify(sort ? [sort.direction, sort.by] : [null, ''])}
          >
            <option value={JSON.stringify([null, ''])}>{!sort && query?.sort_by?.length ? tr('Orden original', 'Original order') : tr('Sin orden', 'No order')}</option>
            {[...new Set([...sortable, ...(sort ? [sort.by] : [])])].flatMap((name) => directions(name).map(([direction, label]) => (
              <option key={direction + name} value={JSON.stringify([direction, name])}>{`${labelOf(name)}, ${label}`}</option>
            )))}
          </select>
        </label>
      )}
    </section>
  );
}

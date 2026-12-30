import React from 'react';
import type { InterpretedRole, InterpretedVisual } from '../../runtime/types';
import type { VisualProps } from './types';
import { maxOf, minOf, roleColumn, tr } from './chartPrimitives';
import { MUTED_OPACITY, activeSelectedFields, familyRoles, isBlank, isField, isNumber, textOf } from './markPrimitives';
import { useMeasuredSize } from './measuredSize';
import { settledLines } from './referenceLines';
import { displayTitle } from './title';

const ROW = /^row(?:_\d+)?$/;
const MIN_PANEL_HEIGHT = 130;
const MIN_PANEL_WIDTH = 150;

const rowsAt = (role: InterpretedRole, rows: readonly number[]): InterpretedRole => {
  const column = roleColumn(role);
  return { ...role, data: rows.map((row) => column[row] ?? null) };
};

function sharedAxes(visual: InterpretedVisual): Partial<InterpretedVisual> {
  const [across, down] = ['x_axis', 'y_axis'].map((family) => familyRoles(visual, [family]).map(roleColumn));
  if (across.length !== 1 || down.length !== 1) {return {};}
  const [xs, ys] = [across[0], down[0]].map((column) => (column.every((value) => isBlank(value) || isNumber(value)) ? column.filter(isNumber) : []));
  return {
    ...(ys.length > 0 && { value_range: [minOf(ys), maxOf(ys)] as const }),
    ...(xs.length > 0 && { x_range: [minOf(xs), maxOf(xs)] as const }),
  };
}

function reach(roles: readonly InterpretedRole[], groups: readonly number[][], stacks: ((row: number) => string) | null): [number, number] {
  let [low, high] = [Infinity, -Infinity];
  const include = (value: number) => { low = Math.min(low, value); high = Math.max(high, value); };
  const columns = roles.map(roleColumn);
  for (const rows of groups) {
    const totals = new Map<string, number>();
    for (const row of rows) {
      for (const column of columns) {
        const value = column[row];
        if (!isNumber(value)) {continue;}
        const key = stacks ? `${value < 0}${stacks(row)}` : '';
        const total = stacks ? (totals.get(key) ?? 0) + value : value;
        totals.set(key, total);
        include(total);
      }
    }
  }
  return low > high ? [0, 0] : [low, high];
}

export function SmallMultiples({ chart: Chart, ...received }: VisualProps & { chart: React.FC<VisualProps> }) {
  const { onDataSelect } = received;
  const visual = React.useMemo(() => settledLines(received.visual, false), [received.visual]);
  const props = { ...received, visual };
  const { ref, width, height } = useMeasuredSize();
  const roles = Object.fromEntries(Object.entries(visual.roles).filter(([name]) => !ROW.test(name)));
  const rowRoles = familyRoles(visual, ['row']);
  const splits = rowRoles.map(roleColumn);
  const rowChecks = activeSelectedFields(props)
    .map(({ fieldRef, value }) => ({ column: roleColumn(rowRoles.find((role) => role.ref === fieldRef)), value }))
    .filter(({ column }) => column.length > 0);
  const names = splits.length > 1 ? splits[0].map((_, row) => splits.map((column) => textOf(column[row])).join(' · ')) : splits[0] ?? [];
  const groups = new Map<string, number[]>();
  names.forEach((name, row) => {
    const key = isBlank(name) ? '' : String(name);
    const rows = groups.get(key);
    if (rows) {rows.push(row);} else {groups.set(key, [row]);}
  });
  if (groups.size === 0) {return <Chart {...props} visual={{ ...visual, roles }} />;}
  const panels = [...groups].sort(([left], [right]) => left.localeCompare(right, undefined, { numeric: true }));
  const horizontal = visual.kind.endsWith('bar');
  const fields = Object.entries(roles).filter(([, role]) => isField(role));
  const categories = familyRoles({ ...visual, roles: Object.fromEntries(fields) }, ['category', horizontal ? 'y_axis' : 'x_axis']).map(roleColumn);
  const lines = visual.kind === 'combo' ? familyRoles(visual, ['comparison_metric', 'comparison']) : [];
  const numeric = familyRoles(visual, ['value', horizontal ? 'x_axis' : 'y_axis']).filter((role) => !lines.includes(role) && roleColumn(role).some(isNumber));
  const rows = panels.map(([, own]) => own);
  const stacked = visual.stacked || /stacked|ribbon/.test(visual.kind);
  const categoryAt = (row: number) => JSON.stringify(categories.map((column) => column[row]));
  const shared: Partial<InterpretedVisual> = visual.kind === 'scatter' ? sharedAxes(visual) : visual.kind === 'waterfall' ? {} : {
    line_range: lines.length > 0 ? reach(lines, rows, null) : undefined,
    value_range: reach(numeric, rows, stacked ? categoryAt : null),
  };
  const title = displayTitle(visual.title, visual.name);
  const room = Math.max(1, Math.floor(width / MIN_PANEL_WIDTH));
  const columns = Math.min(room, Math.max(1, Math.ceil(Math.sqrt((panels.length * width) / Math.max(1, height * 1.4)))));
  const lineCount = Math.ceil(panels.length / columns);
  return (
    <section aria-label={title} ref={ref} style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0, minWidth: 0 }}>
      <h3 style={{ flex: '0 0 auto', fontSize: 14, margin: 0, padding: '6px 8px' }}>{title}</h3>
      <div
        data-small-multiples={panels.length}
        style={{ display: 'grid', flex: '1 1 0', gap: 4, gridAutoRows: `minmax(${MIN_PANEL_HEIGHT}px, 1fr)`, gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))`, minHeight: 0, overflow: 'auto' }}
        tabIndex={lineCount * MIN_PANEL_HEIGHT > height ? 0 : undefined}
        role={lineCount * MIN_PANEL_HEIGHT > height ? 'group' : undefined}
        aria-label={lineCount * MIN_PANEL_HEIGHT > height ? tr(`${panels.length} paneles`, `${panels.length} panels`) : undefined}
      >
        {panels.map(([name, own]) => {
          const panelMuted = rowChecks.some(({ column, value }) => String(column[own[0]]) !== String(value));
          const panelProps = panelMuted ? { ...props, selectedFieldRef: undefined, selectedFields: undefined, selectedValue: undefined } : props;
          return (
            <div key={name} style={{ minHeight: 0, minWidth: 0, opacity: panelMuted ? MUTED_OPACITY : undefined }}>
              <Chart
                {...panelProps}
                onDataSelect={onDataSelect && ((_, fieldRef, value, row, ...extra) => onDataSelect(visual, fieldRef, value, row === undefined ? undefined : own[row], ...extra))}
                visual={{
                  ...visual,
                  ...shared,
                  name: `${visual.name}::${name}`,
                  roles: Object.fromEntries(Object.entries(roles).map(([role, data]) => [role, rowsAt(data, own)])),
                  title: textOf(name),
                }}
              />
            </div>
          );
        })}
      </div>
    </section>
  );
}

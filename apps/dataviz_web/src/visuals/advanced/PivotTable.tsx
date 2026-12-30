import React from 'react';
import { matrixTotals } from '../../runtime/matrixTotals';
import type { InterpretedRole, InterpretedVisual, Scalar } from '../../runtime/types';
import { axisOrder } from '../base/axisOrder';
import { cellFormat, cellIcon } from '../base/cellFormat';
import { renderCellValue } from '../base/cellIcons';
import { roleColumn, roleLabel, selectAttrs, useChartMarks, visualSid } from '../base/chartPrimitives';
import { datePartText, dateText, formatScalar } from '../base/data';
import { MUTED_OPACITY, activeSelectedFields, familyRoles, isBlank, textOf } from '../base/markPrimitives';
import { SideScroll, useSideRoom } from '../base/sideScroll';
import { displayTitle } from '../base/title';
import type { VisualProps } from '../base/types';
import { NoTotals, useTotals } from '../base/totals';
import { useVisualWindow } from '../base/useVisualWindow';
import { tr } from '../../uiText';

const ROW_HEIGHT = 30;
const SHOWN_ROWS = 60;

interface Member { key: string; leads?: boolean; total?: number; values: (Scalar | undefined)[] }

function membersOf(visual: InterpretedVisual, roles: readonly InterpretedRole[], count: number, byName = false): { at: string[]; members: Member[] } {
  const columns = roles.map(roleColumn);
  const members = new Map<string, Member>();
  const at = Array.from({ length: count }, (_, row) => {
    const values = columns.map((column) => column[row] ?? null);
    const key = JSON.stringify(values);
    if (!members.has(key)) {members.set(key, { key, values });}
    return key;
  });
  const arrange = (items: Member[], level: number): Member[] => {
    if (level >= roles.length || items.length < 2) {return items;}
    const groups = new Map<Scalar | undefined, Member[]>();
    for (const item of items) {
      const group = groups.get(item.values[level]);
      if (group) {group.push(item);} else {groups.set(item.values[level], [item]);}
    }
    const names = [...groups.keys()];
    if (byName) {names.sort((left, right) => Number(isBlank(right ?? null)) - Number(isBlank(left ?? null)) || String(left).localeCompare(String(right), undefined, { numeric: true }));}
    return axisOrder(visual, roles[level].ref, names as Scalar[]).flatMap((index) => arrange(groups.get(names[index]) ?? [], level + 1));
  };
  return { at, members: arrange([...members.values()], 0) };
}

function withTotals(members: Member[], levels: readonly number[], groupsLead = false): Member[] {
  const totalOf = (member: Member, level: number): Member => ({
    key: JSON.stringify(member.values.slice(0, level)),
    leads: groupsLead && level > 0,
    total: level,
    values: member.values.map((value, depth) => (depth < level ? value : undefined)),
  });
  const before = groupsLead ? levels.filter((level) => level > 0) : [];
  const after = levels.filter((level) => !before.includes(level)).reverse();
  return members.flatMap((member, index) => [
    ...before.filter((level) => !sameUpTo(members[index - 1], member, level - 1)).map((level) => totalOf(member, level)),
    member,
    ...after.filter((level) => !sameUpTo(members[index + 1], member, level - 1)).map((level) => totalOf(member, level)),
  ]);
}

const fieldsOf = (roles: readonly InterpretedRole[], { leads, total, values }: Member) => (
  total === undefined || leads ? roles.slice(0, total).map(({ ref }, level) => ({ fieldRef: ref, value: values[level] ?? null })) : []
);

const memberText = (visual: InterpretedVisual, ref: string, { leads, total, values }: Member, level: number): string => {
  if (total === undefined || level < total) {return headerText(visual, ref, values[level] ?? null);}
  return level === total && !leads ? 'Total' : '';
};

const sameUpTo = (left: Member | undefined, right: Member, level: number): boolean => (
  left !== undefined && right.values.slice(0, level + 1).every((value, index) => value === left.values[index])
);

function headerText(visual: InterpretedVisual, ref: string, value: Scalar): string {
  if (isBlank(value)) {return textOf(value);}
  const pattern = visual.role_formats?.[ref];
  return datePartText(ref, value) ?? (pattern ? formatScalar(value, undefined, pattern) : dateText(String(value)));
}

export interface MatrixFieldValue {
  readonly fieldRef: string;
  readonly value: Scalar;
}

export function matrixSelection(props: VisualProps) {
  const { visual, onDataSelect } = props;
  const active = activeSelectedFields(props);
  const selected = new Map(active.map(({ fieldRef, value }) => [fieldRef, String(value)]));

  return (
    fields: readonly MatrixFieldValue[],
    label: string,
    rowIndex?: number,
    selectable = true,
    coords?: { readonly key?: string; readonly x?: number; readonly y?: number },
  ) => {
    const exact = selected.size > 0
      && selected.size === fields.length
      && fields.every(({ fieldRef, value }) => (typeof value === 'string' || typeof value === 'number') && selected.get(fieldRef) === String(value));
    const muted = selected.size > 0
      && fields.some(({ fieldRef, value }) => selected.has(fieldRef) && (!(typeof value === 'string' || typeof value === 'number') || selected.get(fieldRef) !== String(value)));
    const valid = selectable && onDataSelect && fields.length > 0
      && fields.every(({ fieldRef, value }) => fieldRef.startsWith('field:') && (typeof value === 'string' || typeof value === 'number'));
    if (!valid) {
      return {
        attrs: {} as Record<string, unknown>,
        exact,
        muted,
        selectable: false,
        style: muted ? { opacity: MUTED_OPACITY } as React.CSSProperties : undefined,
      };
    }
    const [first, ...rest] = fields as readonly { fieldRef: string; value: string | number }[];
    const fieldKey = JSON.stringify(fields.map(({ fieldRef, value }) => [fieldRef, value]));
    const { role: _role, style, ...restAttrs } = selectAttrs(
      () => onDataSelect(visual, first.fieldRef, first.value, rowIndex, rest),
      label,
      {
        key: coords?.key ? `${fieldKey}:${coords.key}` : fieldKey,
        selected: exact,
        x: coords?.x,
        y: coords?.y,
      },
    ) as { role?: string; style?: React.CSSProperties };
    return {
      attrs: { ...restAttrs, ...(exact ? { 'aria-selected': true } : {}) } as Record<string, unknown>,
      exact,
      muted,
      selectable: true,
      style: { ...style, ...(muted ? { opacity: MUTED_OPACITY } : {}) } as React.CSSProperties,
    };
  };
}

export const PivotTable: React.FC<VisualProps> = (props) => {
  const { visual: first, paging, totalsSource } = props;
  const { visual, footer, loadMore, onScroll } = useVisualWindow(first, paging);
  const [start, setStart] = React.useState(0);
  const frame = React.useRef<HTMLElement>(null);
  const tableRef = React.useRef<HTMLTableElement>(null);
  const room = useSideRoom(frame);
  const title = displayTitle(visual.title, visual.name);
  const rowRoles = familyRoles(visual, ['row', 'rows']);
  const columnRoles = familyRoles(visual, ['column', 'columns']);
  const levels = React.useMemo(() => matrixTotals(first.totals, rowRoles.length, columnRoles.length), [first.totals, rowRoles.length, columnRoles.length]);
  const totals = useTotals({ ...first, totals: levels }, totalsSource);
  const valueRoles = familyRoles(visual, ['value']);
  const values = valueRoles.map(roleColumn);
  const incomplete = footer || (visual.row_limited && visual === first);
  const formatsByMeasure = React.useMemo(() => incomplete || !visual.cell_formats ? [] : familyRoles(visual, ['value']).map((role) => {
    const format = visual.cell_formats?.[role.ref];
    const column = roleColumn(role);
    return { icon: cellIcon(format, column), paint: cellFormat(format, column) };
  }), [visual, incomplete]);
  const pbiMatrix = Boolean(visual.clustered_measures);
  const explicitBg = visual.properties?.background_color;
  const customBackground = typeof explicitBg === 'string' && explicitBg !== 'transparent' && !/^#fff(?:fff)?(?:ff)?$/i.test(explicitBg);
  const bandRows = pbiMatrix && !customBackground;
  const boldTotals = pbiMatrix && visual.properties?.bold !== false;
  const select = matrixSelection({ ...props, visual });
  const { cells, columns, rows } = React.useMemo(() => {
    const count = Math.max(0, ...[...rowRoles, ...columnRoles, ...valueRoles].map((role) => roleColumn(role).length));
    const sorts = Array.isArray(visual.query?.sort_by) ? visual.query.sort_by as { expression?: { kind?: string } }[] : [];
    const across = membersOf(visual, columnRoles, count, sorts.filter(({ expression }) => expression?.kind === 'field_ref').length <= rowRoles.length);
    const down = membersOf(visual, rowRoles, count);
    const found = new Map<string, Map<string, number>>();
    down.at.forEach((key, row) => {
      let line = found.get(key);
      if (!line) {
        line = new Map();
        found.set(key, line);
      }
      line.set(across.at[row], row);
    });
    const asked = totals.shown ? levels : undefined;
    return { cells: found, columns: withTotals(across.members, asked?.columns ?? []), rows: withTotals(down.members, asked?.rows ?? [], asked?.row_position === 'top') };
  }, [visual.roles, visual.query, levels, totals.shown]);
  const formats = valueRoles.map(({ ref }) => visual.role_formats?.[ref] ?? (valueRoles.length === 1 ? visual.format_string : null));
  const namesMeasures = valueRoles.length > 1 || !columnRoles.length;
  const from = Math.min(start, Math.max(0, rows.length - SHOWN_ROWS));
  const shown = rows.slice(from, from + SHOWN_ROWS);
  const scrolls = rows.length > SHOWN_ROWS || Boolean(paging);
  const width = valueRoles.length;
  const headerRows = columnRoles.length + Number(namesMeasures);
  const onEdge = (direction: 'up' | 'down' | 'home' | 'end'): boolean => {
    if (direction === 'home') {
      if (from > 0) {
        setStart(0);
        return true;
      }
      return false;
    }
    if (direction === 'end') {
      if (from + shown.length < rows.length) {
        setStart(Math.max(0, rows.length - SHOWN_ROWS));
        return true;
      }
      loadMore?.();
      return false;
    }
    if (direction === 'up') {
      if (from > 0) {
        setStart(Math.max(0, from - Math.floor(SHOWN_ROWS / 2)));
        return true;
      }
      return false;
    }
    if (from + shown.length < rows.length) {
      setStart(Math.min(rows.length - SHOWN_ROWS, from + Math.floor(SHOWN_ROWS / 2)));
      return true;
    }
    loadMore?.();
    return false;
  };
  useChartMarks(tableRef, { hintId: `${visualSid(visual.name)}-hint`, onEdge, scrollRef: frame });
  const corner = (level: number) => rowRoles.map((role, index) => (
    <th key={role.ref} scope="col" style={head}>{level === headerRows - 1 ? roleLabel(visual, role.ref) : index === rowRoles.length - 1 ? roleLabel(visual, columnRoles[level].ref) : ''}</th>
  ));
  let hasSelectable = false;
  const columnHeaderRows = columnRoles.map((role, level) => (
    <tr key={role.ref}>
      {corner(level)}
      {columns.map((column, index) => {
        if (sameUpTo(columns[index - 1], column, level)) {return null;}
        const next = columns.findIndex((other, position) => position > index && !sameUpTo(column, other, level));
        const fields = fieldsOf(columnRoles.slice(0, level + 1), column);
        const label = fields.map(({ fieldRef, value }) => headerText(visual, fieldRef, value)).join(' / ');
        const state = select(fields, label, undefined, true, { x: rowRoles.length + index * width, y: level });
        if (state.selectable) {hasSelectable = true;}
        return (
          <th
            className={state.exact ? 'dv-table-row--selected' : undefined}
            colSpan={((next === -1 ? columns.length : next) - index) * width}
            key={column.key}
            role="columnheader"
            scope="colgroup"
            style={{ ...head, ...(boldTotals && column.total !== undefined && pbiTotalWeight), textAlign: width > 1 || level < columnRoles.length - 1 ? 'left' : 'right', ...state.style }}
            {...state.attrs}
          >
            {memberText(visual, role.ref, column, level)}
          </th>
        );
      })}
    </tr>
  ));
  const bodyRows = shown.map((row, index) => {
    const rowFields = fieldsOf(rowRoles, row);
    const rowTexts = rowRoles.map(({ ref }, level) => memberText(visual, ref, row, level));
    const y = headerRows + from + index;
    const isGrandTotalRow = row.total === 0;
    const isTotalRow = row.total !== undefined;
    const banded = bandRows && !isGrandTotalRow && (from + index) % 2 === 1;
    const grandBorder = pbiMatrix && isGrandTotalRow ? grandTotalBorder : undefined;
    const headerWeight = pbiMatrix ? (isTotalRow && boldTotals ? 700 : 400) : (isTotalRow ? 600 : 500);
    return (
      <tr key={row.key} style={{ height: ROW_HEIGHT, ...(banded && rowBandStyle) }}>
        {row.values.map((_, level) => {
          const text = rowTexts[level];
          const repeated = level < row.values.length - 1 && sameUpTo(shown[index - 1], row, level);
          const state = select(rowFields.slice(0, level + 1), rowTexts.slice(0, level + 1).join(' / '), undefined, !repeated && !(row.leads && level >= (row.total ?? 0)), { x: level, y });
          if (state.selectable) {hasSelectable = true;}
          return (
            <th
              aria-label={repeated ? text : undefined}
              className={state.exact ? 'dv-table-row--selected' : undefined}
              key={rowRoles[level].ref}
              role="rowheader"
              scope="row"
              style={{ ...cell, ...grandBorder, fontWeight: headerWeight, textAlign: 'left', ...state.style }}
              {...state.attrs}
            >
              {repeated ? '' : text}
            </th>
          );
        })}
        {columns.flatMap((column, colIndex) => {
          const colFields = fieldsOf(columnRoles, column);
          const colTexts = columnRoles.map(({ ref }, level) => memberText(visual, ref, column, level));
          const isTotal = row.total !== undefined || column.total !== undefined;
          const source = isTotal ? undefined : cells.get(row.key)?.get(column.key);
          const amounts = isTotal ? totals.values?.get(row.key + column.key) : undefined;
          const cellWeight = isTotal ? (pbiMatrix ? (boldTotals ? pbiTotalWeight : undefined) : totalWeight) : undefined;
          return valueRoles.map((role, measure) => {
            const rawValue = source === undefined ? undefined : values[measure][source];
            const value = (source === undefined ? amounts?.[role.ref] : rawValue) ?? null;
            const formatted = value === null ? '' : formatScalar(value, undefined, formats[measure]);
            const state = select(
              [...rowFields, ...colFields],
              `${rowTexts.join(' / ')}, ${colTexts.join(' / ')}${formatted ? `: ${formatted}` : ''}`,
              source,
              source !== undefined && value !== null,
              { key: width > 1 ? role.ref : undefined, x: rowRoles.length + colIndex * width + measure, y },
            );
            if (state.selectable) {hasSelectable = true;}
            return (
              <td
                className={state.exact ? 'dv-table-row--selected' : undefined}
                key={`${column.key}${role.ref}`}
                style={{ ...cell, ...grandBorder, ...cellWeight, ...(source !== undefined && !state.exact && formatsByMeasure[measure]?.paint(rawValue)), textAlign: 'right', ...state.style }}
                {...state.attrs}
              >
                {renderCellValue(formatted, source === undefined ? null : formatsByMeasure[measure]?.icon(rawValue))}
              </td>
            );
          });
        })}
      </tr>
    );
  });
  return (
    <figure
      aria-label={title}
      className="dv-table"
      onScroll={({ currentTarget }) => {
        setStart(Math.min(Math.max(0, rows.length - SHOWN_ROWS), Math.max(0, Math.floor(currentTarget.scrollTop / ROW_HEIGHT) - 15)));
        onScroll(currentTarget);
      }}
      ref={frame}
      style={{ backgroundColor: 'var(--dv-card-bg, #ffffff)', border: '1px solid var(--dv-card-border, #d8e0e7)', borderRadius: 6, boxSizing: 'border-box', fontSize: 12, height: '100%', margin: 0, minHeight: 0, minWidth: 0, overflow: 'auto', padding: '0 6px', width: '100%' }}
      tabIndex={!hasSelectable && (scrolls || room) ? 0 : undefined}
    >
      <table aria-label={title} aria-rowcount={scrolls ? (footer ? -1 : rows.length + headerRows) : undefined} ref={tableRef} style={{ borderCollapse: 'collapse', fontVariantNumeric: 'tabular-nums', minWidth: '100%' }}>
        <caption style={{ fontSize: 13, fontWeight: 600, padding: '6px 4px', textAlign: 'left' }}>
          {room ? <SideScroll frame={frame} room={room}>{title}</SideScroll> : title}
        </caption>
        <thead>
          {columnHeaderRows}
          {namesMeasures && (
            <tr>
              {corner(headerRows - 1)}
              {columns.flatMap((column) => valueRoles.map((role) => <th key={`${column.key}${role.ref}`} scope="col" style={{ ...head, ...(boldTotals && column.total !== undefined && pbiTotalWeight), textAlign: 'right' }}>{roleLabel(visual, role.ref)}</th>))}
            </tr>
          )}
        </thead>
        <tbody>
          {from > 0 && <tr aria-hidden="true" style={{ height: from * ROW_HEIGHT }} />}
          {rows.length === 0 && <tr><td colSpan={Math.max(1, rowRoles.length)} style={cell}>{tr('Sin filas.', 'No rows.')}</td></tr>}
          {bodyRows}
          {rows.length > from + shown.length && <tr aria-hidden="true" style={{ height: (rows.length - from - shown.length) * ROW_HEIGHT }} />}
        </tbody>
      </table>
      {totals.failed && <NoTotals />}
      {footer}
    </figure>
  );
};

const totalWeight: React.CSSProperties = { fontWeight: 600 };
const pbiTotalWeight: React.CSSProperties = { fontWeight: 700 };
const rowBandStyle: React.CSSProperties = { backgroundColor: 'var(--dv-row-band, #f3f2f1)' };
const grandTotalBorder: React.CSSProperties = { borderTop: '1px solid var(--dv-card-border, #d8e0e7)' };
const head: React.CSSProperties = { borderBottom: '1px solid var(--dv-card-border, #d8e0e7)', fontWeight: 600, padding: '5px 8px', textAlign: 'left', verticalAlign: 'bottom', whiteSpace: 'nowrap' };
const cell: React.CSSProperties = { borderBottom: '1px solid var(--dv-grid, #eef2f6)', padding: '4px 8px', whiteSpace: 'nowrap' };

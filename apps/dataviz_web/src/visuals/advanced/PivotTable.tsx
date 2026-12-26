import React from 'react';
import type { InterpretedRole, InterpretedVisual, Scalar } from '../../runtime/types';
import { dateOrder, roleColumn, roleLabel } from '../base/chartPrimitives';
import { datePartText, dateText, formatScalar } from '../base/data';
import { familyRoles, isBlank, textOf } from '../base/markPrimitives';
import { SideScroll, useSideRoom } from '../base/sideScroll';
import { displayTitle } from '../base/title';
import type { VisualProps } from '../base/types';
import { useVisualWindow } from '../base/useVisualWindow';
import { tr } from '../../uiText';

const ROW_HEIGHT = 30;
const SHOWN_ROWS = 60;

interface Member { key: string; values: Scalar[] }

function membersOf(roles: readonly InterpretedRole[], count: number, byName = false): { at: string[]; members: Member[] } {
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
    const groups = new Map<Scalar, Member[]>();
    for (const item of items) {
      const group = groups.get(item.values[level]);
      if (group) {group.push(item);} else {groups.set(item.values[level], [item]);}
    }
    const names = [...groups.keys()];
    if (byName) {names.sort((left, right) => Number(isBlank(right)) - Number(isBlank(left)) || String(left).localeCompare(String(right), undefined, { numeric: true }));}
    return dateOrder(names).flatMap((index) => arrange(groups.get(names[index]) ?? [], level + 1));
  };
  return { at, members: arrange([...members.values()], 0) };
}

const sameUpTo = (left: Member | undefined, right: Member, level: number): boolean => (
  left !== undefined && right.values.slice(0, level + 1).every((value, index) => value === left.values[index])
);

function headerText(visual: InterpretedVisual, ref: string, value: Scalar): string {
  if (isBlank(value)) {return textOf(value);}
  const pattern = visual.role_formats?.[ref];
  return datePartText(ref, value) ?? (pattern ? formatScalar(value, undefined, pattern) : dateText(String(value)));
}

export const PivotTable: React.FC<VisualProps> = ({ visual: first, paging }) => {
  const { visual, footer, onScroll } = useVisualWindow(first, paging);
  const [start, setStart] = React.useState(0);
  const frame = React.useRef<HTMLElement>(null);
  const room = useSideRoom(frame);
  const title = displayTitle(visual.title, visual.name);
  const rowRoles = familyRoles(visual, ['row', 'rows']);
  const columnRoles = familyRoles(visual, ['column', 'columns']);
  const valueRoles = familyRoles(visual, ['value']);
  const values = valueRoles.map(roleColumn);
  const { cells, columns, rows } = React.useMemo(() => {
    const count = Math.max(0, ...[...rowRoles, ...columnRoles, ...valueRoles].map((role) => roleColumn(role).length));
    const sorts = Array.isArray(visual.query?.sort_by) ? visual.query.sort_by as { expression?: { kind?: string } }[] : [];
    const across = membersOf(columnRoles, count, sorts.filter(({ expression }) => expression?.kind === 'field_ref').length <= rowRoles.length);
    const down = membersOf(rowRoles, count);
    const found = new Map<string, Map<string, number>>();
    down.at.forEach((key, row) => {
      let line = found.get(key);
      if (!line) {
        line = new Map();
        found.set(key, line);
      }
      line.set(across.at[row], row);
    });
    return { cells: found, columns: across.members, rows: down.members };
  }, [visual.roles, visual.query]);
  const formats = valueRoles.map(({ ref }) => visual.role_formats?.[ref] ?? (valueRoles.length === 1 ? visual.format_string : null));
  const namesMeasures = valueRoles.length > 1;
  const from = Math.min(start, Math.max(0, rows.length - SHOWN_ROWS));
  const shown = rows.slice(from, from + SHOWN_ROWS);
  const scrolls = rows.length > SHOWN_ROWS || Boolean(paging);
  const width = valueRoles.length;
  const headerRows = columnRoles.length + Number(namesMeasures);
  const corner = (level: number) => rowRoles.map((role, index) => (
    <th key={role.ref} scope="col" style={head}>{level === headerRows - 1 ? roleLabel(visual, role.ref) : index === rowRoles.length - 1 ? roleLabel(visual, columnRoles[level].ref) : ''}</th>
  ));
  return (
    <figure
      aria-label={title}
      className="dv-table"
      onScroll={({ currentTarget }) => {
        setStart(Math.max(0, Math.floor(currentTarget.scrollTop / ROW_HEIGHT) - 15));
        onScroll(currentTarget);
      }}
      ref={frame}
      style={{ backgroundColor: 'var(--dv-card-bg, #ffffff)', border: '1px solid var(--dv-card-border, #d8e0e7)', borderRadius: 6, boxSizing: 'border-box', fontSize: 12, height: '100%', margin: 0, minHeight: 0, minWidth: 0, overflow: 'auto', padding: '0 6px', width: '100%' }}
      tabIndex={scrolls || room ? 0 : undefined}
    >
      <table aria-label={title} aria-rowcount={scrolls ? (footer ? -1 : rows.length + headerRows) : undefined} style={{ borderCollapse: 'collapse', fontVariantNumeric: 'tabular-nums', minWidth: '100%' }}>
        <caption style={{ fontSize: 13, fontWeight: 600, padding: '6px 4px', textAlign: 'left' }}>
          {room ? <SideScroll frame={frame} room={room}>{title}</SideScroll> : title}
        </caption>
        <thead>
          {columnRoles.map((role, level) => (
            <tr key={role.ref}>
              {corner(level)}
              {columns.map((column, index) => {
                if (sameUpTo(columns[index - 1], column, level)) {return null;}
                const next = columns.findIndex((other, position) => position > index && !sameUpTo(column, other, level));
                return (
                  <th colSpan={((next === -1 ? columns.length : next) - index) * width} key={column.key} scope="colgroup" style={{ ...head, textAlign: width > 1 || level < columnRoles.length - 1 ? 'left' : 'right' }}>
                    {headerText(visual, role.ref, column.values[level])}
                  </th>
                );
              })}
            </tr>
          ))}
          {namesMeasures && (
            <tr>
              {corner(headerRows - 1)}
              {columns.flatMap((column) => valueRoles.map((role) => <th key={`${column.key}${role.ref}`} scope="col" style={{ ...head, textAlign: 'right' }}>{roleLabel(visual, role.ref)}</th>))}
            </tr>
          )}
        </thead>
        <tbody>
          {from > 0 && <tr aria-hidden="true" style={{ height: from * ROW_HEIGHT }} />}
          {rows.length === 0 && <tr><td colSpan={Math.max(1, rowRoles.length)} style={cell}>{tr('Sin filas.', 'No rows.')}</td></tr>}
          {shown.map((row, index) => (
            <tr key={row.key} style={{ height: ROW_HEIGHT }}>
              {row.values.map((value, level) => {
                const text = headerText(visual, rowRoles[level].ref, value);
                const repeated = level < row.values.length - 1 && sameUpTo(shown[index - 1], row, level);
                return <th aria-label={repeated ? text : undefined} key={rowRoles[level].ref} scope="row" style={{ ...cell, fontWeight: 500, textAlign: 'left' }}>{repeated ? '' : text}</th>;
              })}
              {columns.flatMap((column) => valueRoles.map((role, measure) => {
                const source = cells.get(row.key)?.get(column.key);
                const value = source === undefined ? null : values[measure][source] ?? null;
                return <td key={`${column.key}${role.ref}`} style={{ ...cell, textAlign: 'right' }}>{value === null ? '' : formatScalar(value, undefined, formats[measure])}</td>;
              }))}
            </tr>
          ))}
          {rows.length > from + shown.length && <tr aria-hidden="true" style={{ height: (rows.length - from - shown.length) * ROW_HEIGHT }} />}
        </tbody>
      </table>
      {footer}
    </figure>
  );
};

const head: React.CSSProperties = { borderBottom: '1px solid var(--dv-card-border, #d8e0e7)', fontWeight: 600, padding: '5px 8px', textAlign: 'left', verticalAlign: 'bottom', whiteSpace: 'nowrap' };
const cell: React.CSSProperties = { borderBottom: '1px solid var(--dv-grid, #eef2f6)', padding: '4px 8px', whiteSpace: 'nowrap' };

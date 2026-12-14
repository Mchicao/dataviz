import React from 'react';
import type { Scalar } from '../../runtime/types';
import type { VisualProps } from './types';
import { columnForRef, formatScalar } from './data';
import { displayTitle, friendlyRoleName } from './title';
import { useVisualWindow } from './useVisualWindow';

const DISPLAY_ROW_LIMIT = 100;

export const TableVisual: React.FC<VisualProps> = ({ visual: first, paging, selectedFieldRef, selectedValue, onDataSelect }) => {
  const { visual, footer, onScroll } = useVisualWindow(first, paging);
  const [start, setStart] = React.useState(0);
  const source = Object.values(first.roles)[0]?.data;
  React.useLayoutEffect(() => setStart(0), [source]);
  const title = paging && visual.title === 'tableEx' ? '' : displayTitle(visual.title, visual.name);
  const cols = Object.entries(visual.roles).map(([roleName, role]) => {
    const values = columnForRef(role.ref, role.data);
    return {
      key: roleName,
      name: paging || visual.kind === 'matrix' || visual.kind === 'custom_visual' || visual.kind === 'map'
        ? role.ref.slice(role.ref.indexOf(':') + 1) : friendlyRoleName(roleName),
      numeric: values.some((value) => typeof value === 'number') && values.every((value) => value === null || typeof value === 'number'),
      ref: role.ref,
      values,
    };
  });
  const measureFormat = cols.filter((column) => column.numeric).length === 1 ? visual.format_string : null;
  const formatOf = (column: (typeof cols)[number]) => (column.numeric ? measureFormat : null);
  const zoneHeight = Number(visual.geometry.height ?? Number.POSITIVE_INFINITY);
  if (zoneHeight < 32) {
    return <div className="dv-table dv-table--compact" role="note" style={compactLabelStyle}>{title}</div>;
  }
  if (zoneHeight < 80) {
    const values = cols
      .map((column) => ({ format: formatOf(column), value: column.values.find((value) => value !== null && value !== undefined) }))
      .filter((entry) => entry.value !== undefined && String(entry.value) !== title)
      .slice(0, 2);
    return (
      <div
        className="dv-table dv-table--compact dv-table--metric"
        role="figure"
        aria-label={`${title}: ${values.map((entry) => formatCell(entry.value, entry.format)).join(', ')}`}
        style={compactMetricStyle}
      >
        <span style={{ minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{title}</span>
        {values.map((entry, index) => (
          <strong key={index} style={{ flexShrink: 0, fontVariantNumeric: 'tabular-nums', whiteSpace: 'nowrap' }}>
            {formatCell(entry.value, entry.format)}
          </strong>
        ))}
      </div>
    );
  }

  const selectableColumn = onDataSelect
    ? cols.find((column) => column.ref.startsWith('field:') && ['label', 'category', 'detail', 'y_axis'].includes(column.key))
      ?? cols.find((column) => column.ref.startsWith('field:'))
    : undefined;
  const rowCount = cols.reduce((m, c) => Math.max(m, c.values.length), 0);
  const rowHeight = 30;
  const scrollable = Boolean(paging) || rowCount > DISPLAY_ROW_LIMIT;
  const from = Math.min(start, Math.max(0, rowCount - DISPLAY_ROW_LIMIT));
  const displayedRowCount = Math.min(rowCount - from, DISPLAY_ROW_LIMIT);

  return (
    <figure
      className="dv-table"
      onScroll={scrollable ? ({ currentTarget }) => {
        setStart(Math.max(0, Math.floor(currentTarget.scrollTop / rowHeight) - 20));
        onScroll(currentTarget);
      } : undefined}
      tabIndex={scrollable ? 0 : undefined}
      style={scrollable ? { ...tableFrameStyle, paddingBlock: 0 } : tableFrameStyle}
    >
      <table style={tableStyle} aria-rowcount={scrollable ? (footer ? -1 : rowCount + 1) : undefined}>
        {title && <caption style={captionStyle}>{title}</caption>}
        {cols.length === 0 ? (
          <tbody>
            <tr>
              <td>No data roles bound.</td>
            </tr>
          </tbody>
        ) : (
          <>
            <thead>
              <tr>
                {cols.map((c) => (
                  <th
                    key={c.key}
                    scope="col"
                    style={align(c.numeric, scrollable ? stickyHeaderStyle : headerCellStyle)}
                  >
                    {c.name}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {from > 0 && <tr aria-hidden="true" style={{ height: from * rowHeight }} />}
              {rowCount === 0 ? (
                <tr>
                  {cols.map((c) => (
                    <td key={c.key} style={align(c.numeric, cellStyle)}>
                      {'\u2014'}
                    </td>
                  ))}
                </tr>
              ) : (
                Array.from({ length: displayedRowCount }, (_, index) => {
                  const i = from + index;
                  const selectedColumn = selectedFieldRef
                    ? cols.find((column) => column.ref === selectedFieldRef)
                    : undefined;
                  const isSelected = selectedColumn && selectedValue !== undefined
                    ? String(selectedColumn.values[i]) === String(selectedValue)
                    : false;
                  const selectableValue = selectableColumn?.values[i];
                  const activate = selectableColumn && selectableValue !== null && selectableValue !== undefined
                    ? () => onDataSelect?.(visual, selectableColumn.ref, selectableValue as string | number, i)
                    : undefined;
                  return (
                  <tr
                    aria-rowindex={scrollable ? i + 2 : undefined}
                    style={scrollable ? { height: rowHeight } : undefined}
                    aria-selected={isSelected || undefined}
                    className={isSelected ? 'dv-table-row--selected' : undefined}
                    data-selectable={activate ? 'true' : undefined}
                    key={i}
                    onClick={activate}
                    onKeyDown={activate ? (event) => {
                      if (event.key === 'Enter' || event.key === ' ') {
                        event.preventDefault();
                        activate();
                      }
                    } : undefined}
                    tabIndex={activate ? 0 : undefined}
                  >
                    {cols.map((c) => (
                      <td key={c.key} style={align(c.numeric, cellStyle)}>
                        {formatCell(c.values[i], formatOf(c))}
                      </td>
                    ))}
                  </tr>
                  );
                })
              )}
              {rowCount > from + displayedRowCount && <tr aria-hidden="true" style={{ height: (rowCount - from - displayedRowCount) * rowHeight }} />}
            </tbody>
          </>
        )}
      </table>
      {footer}
    </figure>
  );
};

const compactLabelStyle: React.CSSProperties = {
  alignItems: 'center',
  boxSizing: 'border-box',
  display: 'flex',
  fontSize: 'clamp(0.66rem, 0.62rem + 0.16vw, 0.76rem)',
  height: '100%',
  lineHeight: 1.2,
  minWidth: 0,
  overflow: 'hidden',
  padding: 'clamp(0.12rem, 0.4vw, 0.2rem) clamp(0.3rem, 0.8vw, 0.45rem)',
  textOverflow: 'ellipsis',
  whiteSpace: 'nowrap',
  width: '100%',
};

const compactMetricStyle: React.CSSProperties = {
  alignItems: 'baseline',
  boxSizing: 'border-box',
  display: 'flex',
  fontSize: 'clamp(0.68rem, 0.64rem + 0.18vw, 0.8rem)',
  gap: 'clamp(0.35rem, 1vw, 0.75rem)',
  height: '100%',
  justifyContent: 'space-between',
  lineHeight: 1.15,
  minWidth: 0,
  overflow: 'hidden',
  padding: 'clamp(0.25rem, 0.8vw, 0.5rem)',
  width: '100%',
};

const tableFrameStyle: React.CSSProperties = {
  backgroundColor: 'var(--dv-card-bg, #ffffff)',
  border: '1px solid var(--dv-card-border, #d8e0e7)',
  borderRadius: 6,
  boxSizing: 'border-box',
  fontSize: 'clamp(0.68rem, 0.63rem + 0.18vw, 0.8rem)',
  height: '100%',
  margin: 0,
  minHeight: 0,
  minWidth: 0,
  overflow: 'auto',
  overscrollBehavior: 'contain',
  padding: 'clamp(0.3rem, 0.7vw, 0.55rem)',
  width: '100%',
};

const tableStyle: React.CSSProperties = {
  borderCollapse: 'collapse',
  fontVariantNumeric: 'tabular-nums',
  minWidth: '100%',
  tableLayout: 'auto',
  width: 'max-content',
};

const captionStyle: React.CSSProperties = {
  fontSize: 'clamp(0.72rem, 0.67rem + 0.18vw, 0.84rem)',
  fontWeight: 600,
  lineHeight: 1.2,
  overflow: 'hidden',
  padding: '0 clamp(0.25rem, 0.6vw, 0.4rem) clamp(0.3rem, 0.7vw, 0.45rem)',
  textAlign: 'left',
  textOverflow: 'ellipsis',
  whiteSpace: 'nowrap',
};

const headerCellStyle: React.CSSProperties = {
  borderBottom: '1px solid var(--dv-card-border, #d8e0e7)',
  lineHeight: 1.2,
  padding: 'clamp(0.28rem, 0.65vw, 0.4rem) clamp(0.35rem, 0.8vw, 0.5rem)',
  textAlign: 'left',
  verticalAlign: 'middle',
  whiteSpace: 'nowrap',
};

const stickyHeaderStyle: React.CSSProperties = {
  ...headerCellStyle, position: 'sticky', top: 0, background: 'var(--dv-card-bg, #fff)',
};

const cellStyle: React.CSSProperties = {
  fontVariantNumeric: 'tabular-nums',
  lineHeight: 1.25,
  maxWidth: 'clamp(8rem, 24vw, 18rem)',
  overflow: 'hidden',
  padding: 'clamp(0.25rem, 0.55vw, 0.35rem) clamp(0.35rem, 0.8vw, 0.5rem)',
  textOverflow: 'ellipsis',
  whiteSpace: 'nowrap',
};

const align = (numeric: boolean, style: React.CSSProperties): React.CSSProperties => (
  numeric ? { ...style, textAlign: 'right' } : style
);

function formatCell(value: Scalar | undefined, fmt?: string | null): string {
  if (value === null || value === undefined) {return '\u2014';}
  return typeof value === 'number' ? formatScalar(value, undefined, fmt) : String(value);
}

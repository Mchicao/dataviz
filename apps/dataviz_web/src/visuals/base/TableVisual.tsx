import React from 'react';
import type { Scalar } from '../../runtime/types';
import type { VisualProps } from './types';
import { columnForRef, datePartText, dateText, formatScalar } from './data';
import { tr } from '../../uiText';
import { refNames, useChartMarks, visualSid } from './chartPrimitives';
import { inkOn } from './markPrimitives';
import { measureColor } from './measureColor';
import { cellFormat, cellIcon, EXACT_NUMBER } from './cellFormat';
import { renderCellValue } from './cellIcons';
import { linkFor } from './imageLink';
import { displayTitle } from './title';
import { useVisualWindow } from './useVisualWindow';
import { SideScroll, useSideRoom } from './sideScroll';
import { NoTotals, totalKey, useTotals } from './totals';

const roleLabels = (): Readonly<Record<string, string>> => ({
  filter_target: tr('Filtro', 'Filter'),
  x_axis: tr('Categoría', 'Category'),
  x_axis_2: tr('Desglose', 'Breakdown'),
  y_axis: tr('Valor', 'Value'),
  y_axis_2: tr('Serie', 'Series'),
  y_axis_3: tr('Detalle', 'Detail'),
});

function friendlyRoleName(roleName: string): string {
  const mapped = roleLabels()[roleName];
  if (mapped) {return mapped;}
  return roleName
    .replaceAll(/[_-]+/g, ' ')
    .replaceAll(/\s+/g, ' ')
    .trim()
    .replaceAll(/\b\w/g, (ch) => ch.toUpperCase());
}

const DISPLAY_ROW_LIMIT = 100;
const shadeStyle = (fill: string | undefined): React.CSSProperties => (fill ? { backgroundColor: fill, color: inkOn(fill) } : {});

export const TableVisual: React.FC<VisualProps> = ({ visual: first, paging, totalsSource, selectedFieldRef, selectedValue, onDataSelect }) => {
  const { visual, footer, loadMore, onScroll } = useVisualWindow(first, paging);
  const totals = useTotals(first, totalsSource);
  const [start, setStart] = React.useState(0);
  const source = Object.values(first.roles)[0]?.data;
  React.useLayoutEffect(() => setStart(0), [source]);
  const isPowerBi = Boolean(visual.clustered_measures);
  const background = visual.properties?.background_color;
  const hasBands = isPowerBi && (background === undefined || background === 'transparent' || /^#fff(?:fff)?(?:ff)?$/i.test(String(background)));
  const totalCell = isPowerBi && visual.properties?.bold !== false ? boldTotalStyle : totalStyle;
  const title = paging && visual.title === 'tableEx' ? '' : displayTitle(visual.title, visual.name);
  const entries = Object.entries(visual.roles);
  const twins = visual.kind === 'table' ? entries.filter(([name, role]) => /^color(?:_\d+)?$/.test(name) && entries.some(([other, { ref }]) => other !== name && !other.startsWith('color') && ref === role.ref)) : [];
  const tints = new Map(twins.map(([, role]) => [role.ref, measureColor(role, visual)]));
  const incomplete = footer || (visual.row_limited && visual === first);
  const cols = entries.filter((entry) => !twins.includes(entry)).map(([roleName, role]) => {
    const values = columnForRef(role.ref, role.data);
    const format = incomplete ? undefined : visual.cell_formats?.[role.ref];
    return {
      icon: cellIcon(format, values),
      paint: cellFormat(format, values),
      key: roleName,
      name: visual.role_labels?.[role.ref] ?? (paging || visual.kind === 'matrix' || visual.kind === 'custom_visual' || visual.kind === 'map'
        || ('value_2' in visual.roles && /^value(?:_\d+)?$/.test(roleName))
        ? role.ref.slice(role.ref.indexOf(':') + 1) : (visual.kind === 'table' && refNames(role.ref)) || friendlyRoleName(roleName)),
      numeric: values.some((value) => typeof value === 'number') && values.every((value) => value === null || typeof value === 'number'),
      alignRight: isNumericColumn(values),
      ref: role.ref,
      values,
    };
  });
  const measures = cols.filter((column) => column.ref.startsWith('measure:'));
  const formattedColumn = measures.length === 1 ? measures[0]
    : measures.length === 0 && cols.filter((column) => column.numeric).length === 1
      ? cols.find((column) => column.numeric) : undefined;
  const formatOf = (column: (typeof cols)[number]) => visual.role_formats?.[column.ref] ?? (column === formattedColumn ? visual.format_string : null);
  const frame = React.useRef<HTMLElement>(null);
  const tableRef = React.useRef<HTMLTableElement>(null);
  const room = useSideRoom(frame);
  useWholeRows(frame, [source, cols.length, title, room !== null, totals.shown]);
  const selectableColumn = onDataSelect
    ? cols.find((column) => column.ref.startsWith('field:') && ['label', 'category', 'detail', 'y_axis'].includes(column.key))
      ?? cols.find((column) => column.ref.startsWith('field:'))
    : undefined;
  const rowCount = cols.reduce((m, c) => Math.max(m, c.values.length), 0);
  const rowHeight = 30;
  const scrollable = Boolean(paging) || rowCount > DISPLAY_ROW_LIMIT;
  const from = Math.min(start, Math.max(0, rowCount - DISPLAY_ROW_LIMIT));
  const displayedRowCount = Math.min(rowCount - from, DISPLAY_ROW_LIMIT);
  const onEdge = (direction: 'up' | 'down' | 'home' | 'end'): boolean => {
    if (direction === 'home') {
      if (from > 0) {
        setStart(0);
        return true;
      }
      return false;
    }
    if (direction === 'end') {
      if (from + displayedRowCount < rowCount) {
        setStart(Math.max(0, rowCount - DISPLAY_ROW_LIMIT));
        return true;
      }
      loadMore?.();
      return false;
    }
    if (direction === 'up') {
      if (from > 0) {
        setStart(Math.max(0, from - Math.floor(DISPLAY_ROW_LIMIT / 2)));
        return true;
      }
      return false;
    }
    if (from + displayedRowCount < rowCount) {
      setStart(Math.min(rowCount - DISPLAY_ROW_LIMIT, from + Math.floor(DISPLAY_ROW_LIMIT / 2)));
      return true;
    }
    loadMore?.();
    return false;
  };
  useChartMarks(tableRef, {
    hint: tr('Usa las flechas para moverte entre filas.', 'Use arrow keys to move between rows.'),
    hintId: `${visualSid(visual.name)}-hint`,
    onEdge,
    scrollRef: frame,
  });
  const zoneHeight = Number(visual.geometry.height ?? Number.POSITIVE_INFINITY);
  if (zoneHeight < 32) {
    return <div className="dv-table dv-table--compact" role="note" style={compactLabelStyle} title={title}>{title}</div>;
  }
  if (zoneHeight < 80) {
    const values = cols
      .map((column) => ({ format: formatOf(column), value: column.values.find((value) => value !== null && value !== undefined) }))
      .filter((entry) => entry.value !== undefined && String(entry.value) !== title)
      .slice(0, 2);
    const sentence = visual.kind === 'table' && values.length === 1 && typeof values[0].value !== 'number' && !EXACT_NUMBER.test(String(values[0].value));
    return (
      <div
        className="dv-table dv-table--compact dv-table--metric"
        role="figure"
        aria-label={`${title}: ${values.map((entry) => formatCell(entry.value, entry.format)).join(', ')}`}
        style={compactMetricStyle}
      >
        {!sentence && <span style={{ flex: '1 1 0', minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={title}>{title}</span>}
        {values.map((entry, index) => (
          <strong key={index} style={{ fontVariantNumeric: 'tabular-nums', minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: sentence ? 'normal' : 'nowrap' }} title={formatCell(entry.value, entry.format)}>
            {formatCell(entry.value, entry.format)}
          </strong>
        ))}
      </div>
    );
  }

  const total = totals.values?.get(totalKey([], []));
  const labelled = cols.find(({ ref }) => total?.[ref] === undefined);
  let hasSelectable = false;
  const renderedRows = Array.from({ length: displayedRowCount }, (_, index) => {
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
    if (activate) {hasSelectable = true;}
    return (
      <tr
        aria-rowindex={scrollable ? i + 2 : undefined}
        style={{ ...(scrollable && { height: rowHeight }), ...(hasBands && !isSelected && i % 2 === 1 && bandStyle) }}
        aria-selected={isSelected || undefined}
        className={isSelected ? 'dv-table-row--selected' : undefined}
        data-dv-mark={activate ? `${i}:${String(selectableValue)}` : undefined}
        data-dv-selected={activate && isSelected ? 'true' : undefined}
        data-dv-y={activate ? i : undefined}
        data-selectable={activate ? 'true' : undefined}
        key={i}
        onClick={activate}
        onKeyDown={activate ? (event) => {
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            if (!event.repeat) {activate();}
          }
        } : undefined}
        tabIndex={activate ? 0 : undefined}
      >
        {cols.map((c) => {
          const text = formatCell(c.values[i], formatOf(c), c.ref);
          const tintFill = isSelected ? undefined : tints.get(c.ref)?.fillAt(i);
          const paint = isSelected ? undefined : c.paint(c.values[i], tintFill);
          const tint = isSelected || paint?.backgroundColor ? undefined : shadeStyle(tintFill);
          return (
            <td key={c.key} style={{ ...align(c.alignRight, cellStyle), ...tint, ...paint }} title={text}>
              {renderCellValue(linkFor(c.values[i]) ?? text, c.icon(c.values[i]))}
            </td>
          );
        })}
      </tr>
    );
  });

  return (
    <figure
      className="dv-table"
      ref={frame}
      onScroll={scrollable ? ({ currentTarget }) => {
        setStart(Math.min(Math.max(0, rowCount - DISPLAY_ROW_LIMIT), Math.max(0, Math.floor(currentTarget.scrollTop / rowHeight) - 20)));
        onScroll(currentTarget);
      } : undefined}
      aria-label={room && title ? title : undefined}
      tabIndex={!hasSelectable && (scrollable || room) ? 0 : undefined}
      style={scrollable || totals.shown ? { ...tableFrameStyle, paddingBlock: 0 } : tableFrameStyle}
    >
      <table ref={tableRef} style={tableStyle} aria-label={room && title ? title : undefined} aria-rowcount={scrollable ? (footer ? -1 : rowCount + 1) : undefined}>
        {room ? <caption style={{ ...captionStyle, overflow: 'visible' }}><SideScroll frame={frame} room={room}>{title}</SideScroll></caption>
          : title && <caption style={captionStyle} title={title}>{title}</caption>}
        {cols.length === 0 ? (
          <tbody>
            <tr>
              <td>{tr('Sin campos asignados.', 'No data roles bound.')}</td>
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
                    style={align(c.alignRight, scrollable ? stickyHeaderStyle : headerCellStyle)}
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
                  <td colSpan={cols.length} style={cellStyle}>{tr('Sin filas.', 'No rows.')}</td>
                </tr>
              ) : renderedRows}
              {rowCount > from + displayedRowCount && <tr aria-hidden="true" style={{ height: (rowCount - from - displayedRowCount) * rowHeight }} />}
            </tbody>
            {totals.shown && rowCount > 0 && (
              <tfoot>
                <tr>
                  {cols.map((c) => (
                    <td key={c.key} style={align(c.alignRight, totalCell)}>
                      {c === labelled ? 'Total' : formatCell(total?.[c.ref] ?? '', formatOf(c), c.ref)}
                    </td>
                  ))}
                </tr>
              </tfoot>
            )}
          </>
        )}
      </table>
      {totals.failed && <NoTotals />}
      {footer}
    </figure>
  );
};

const FRACTIONAL = /[.eE]/;

function isNumericColumn(values: readonly Scalar[]): boolean {
  const present = values.filter((value) => value !== null && value !== undefined);
  return present.length > 0
    && present.every((value) => typeof value === 'number' || (typeof value === 'string' && EXACT_NUMBER.test(value)))
    && present.some((value) => typeof value === 'number' || FRACTIONAL.test(String(value)));
}

function fitWholeRows(frame: HTMLElement) {
  const { scrollTop } = frame;
  frame.style.maxHeight = '';
  const available = frame.clientHeight;
  if (frame.scrollHeight > available) {
    let bottom = Number(getComputedStyle(frame).paddingTop.replace('px', '')) || 0;
    for (const part of frame.querySelectorAll<HTMLElement>('caption, thead, tfoot')) {bottom += part.offsetHeight;}
    let whole = 0;
    for (const row of frame.querySelectorAll<HTMLElement>('tbody tr:not([aria-hidden])')) {
      if (bottom + row.offsetHeight > available) {break;}
      bottom += row.offsetHeight;
      whole += 1;
    }
    if (whole) {frame.style.maxHeight = `${bottom + frame.offsetHeight - available}px`;}
  }
  frame.scrollTop = scrollTop;
}

function useWholeRows(frame: React.RefObject<HTMLElement | null>, changes: readonly unknown[]) {
  React.useLayoutEffect(() => {
    const element = frame.current;
    if (!element) {return;}
    fitWholeRows(element);
    const box = element.parentElement;
    if (!box || typeof ResizeObserver === 'undefined') {return;}
    const observer = new ResizeObserver(() => fitWholeRows(element));
    observer.observe(box);
    return () => observer.disconnect();
  }, changes);
}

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
  verticalAlign: 'bottom',
};

const stickyHeaderStyle: React.CSSProperties = {
  ...headerCellStyle, position: 'sticky', top: 0, background: 'var(--dv-surface, var(--dv-card-bg, #fff))',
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

const totalStyle: React.CSSProperties = {
  ...cellStyle, background: 'var(--dv-surface, var(--dv-card-bg, #fff))', borderTop: '1px solid var(--dv-card-border, #d8e0e7)', bottom: 0, fontWeight: 600, position: 'sticky',
};

const boldTotalStyle: React.CSSProperties = { ...totalStyle, fontWeight: 700 };
const bandStyle: React.CSSProperties = { backgroundColor: 'var(--dv-row-band, #f3f2f1)' };

const align = (numeric: boolean, style: React.CSSProperties): React.CSSProperties => (
  numeric ? { ...style, textAlign: 'right' } : style
);

function formatCell(value: Scalar | undefined, fmt?: string | null, ref = ''): string {
  if (value === null || value === undefined) {return '\u2014';}
  return typeof value === 'number' ? datePartText(ref, value) ?? formatScalar(value, undefined, fmt) : dateText(String(value));
}

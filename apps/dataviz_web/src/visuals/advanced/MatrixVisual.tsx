import React from 'react';
import type { InterpretedVisual, Row, Scalar } from '../../runtime/types';
import type { MatrixPivotResult, MatrixCell } from './types';
import { displayTitle } from '../base/title';
import { TableVisual } from '../base/TableVisual';
import type { VisualProps } from '../base/types';
import { PivotTable, matrixSelection } from './PivotTable';
import { SideScroll, useSideRoom } from '../base/sideScroll';
import { useVisualWindow } from '../base/useVisualWindow';
import { NotAddable, addition, rowTotals, sumNote } from '../base/RowTotals';
import { axisOrder } from '../base/axisOrder';
import { dateOrder, useChartMarks, visualSid } from '../base/chartPrimitives';
import { columnForRef, datePartText, dateText, formatScalar, roleFormat } from '../base/data';
import { inkOn, measureShade } from '../base/measureColor';
import { tr } from '../../uiText';

function fieldFromRef(ref: string | undefined, fallback: string): string {
  if (!ref) {return fallback;}
  const last = ref.split(/[:.]/).at(-1);
  return last && last.trim() ? last.trim() : fallback;
}

export function buildMatrixPivot(
  rows: Row[],
  rowField: string,
  colField: string,
  valueField: string,
  format: (value: number) => string = (value) => value.toLocaleString('en-US'),
  order: (field: string, values: readonly Scalar[]) => number[] = (_field, values) => dateOrder(values),
): MatrixPivotResult {
  if (!rows || rows.length === 0) {
    return {
      cells: [],
      colHeaders: [],
      colTotals: {},
      grandTotal: 0,
      rowHeaders: [],
      rowTotals: {},
    };
  }

  const rowSet = new Map<string, Scalar>();
  const colSet = new Map<string, Scalar>();
  const valueMap = new Map<string, Map<string, number | string | null>>();

  for (const r of rows) {
    const rVal = r[rowField] !== undefined && r[rowField] !== null ? String(r[rowField]) : tr('(En blanco)', '(Blank)');
    const cVal = r[colField] !== undefined && r[colField] !== null ? String(r[colField]) : tr('(En blanco)', '(Blank)');
    if (!rowSet.has(rVal)) {rowSet.set(rVal, (r[rowField] as Scalar) ?? null);}
    if (!colSet.has(cVal)) {colSet.set(cVal, (r[colField] as Scalar) ?? null);}
    let rowValues = valueMap.get(rVal);
    if (!rowValues) {
      rowValues = new Map();
      valueMap.set(rVal, rowValues);
    }
    rowValues.set(cVal, (r[valueField] as number | string | null) ?? null);
  }

  const [rowHeaders, colHeaders] = ([[rowField, rowSet], [colField, colSet]] as const).map(([field, headers]) => {
    const names = [...headers.keys()];
    return order(field, [...headers.values()]).map((index) => names[index]);
  });
  const cells: MatrixCell[][] = [];
  const rowTotals: Record<string, number> = {};
  const colTotals: Record<string, number> = {};
  let grandTotal = 0;

  for (const c of colHeaders) {
    colTotals[c] = 0;
  }

  for (let rIdx = 0; rIdx < rowHeaders.length; rIdx++) {
    const rHeader = rowHeaders[rIdx];
    const rowValues = valueMap.get(rHeader);
    cells[rIdx] = [];
    let rSum = 0;

    for (let cIdx = 0; cIdx < colHeaders.length; cIdx++) {
      const cHeader = colHeaders[cIdx];
      const rawVal = rowValues?.get(cHeader) ?? null;
      const numeric = typeof rawVal === 'number'
        || (typeof rawVal === 'string' && rawVal.trim() !== '' && !isNaN(Number(rawVal)));

      if (numeric) {
        const numVal = Number(rawVal);
        rSum += numVal;
        colTotals[cHeader] = (colTotals[cHeader] || 0) + numVal;
        grandTotal += numVal;
        cells[rIdx][cIdx] = { colKey: cHeader, formattedValue: format(numVal), numeric: true, rowKey: rHeader, value: rawVal };
      } else {
        cells[rIdx][cIdx] = { colKey: cHeader, formattedValue: rawVal === null ? '-' : String(rawVal), rowKey: rHeader, value: rawVal };
      }
    }
    rowTotals[rHeader] = rSum;
  }

  return {
    cells,
    colHeaders,
    colTotals,
    grandTotal,
    rowHeaders,
    rowTotals,
  };
}

export interface MatrixVisualProps extends VisualProps {
  rowField?: string;
  colField?: string;
  valueField?: string;
  showSubtotals?: boolean;
}

export const MatrixVisual: React.FC<MatrixVisualProps> = (props) => {
  const roles = props.visual.roles;
  if (!roles.entity && !roles.data) {
    const [down, across] = [roles.row ?? roles.rows, roles.column ?? roles.columns];
    if (props.visual.totals && roles.value && (across || props.visual.totals.rows.some(Boolean))) {return <PivotTable {...props} />;}
    if (down && across && roles.value && (roles.row_2 || roles.column_2 || roles.value_2 || props.visual.cell_formats?.[roles.value.ref])) {return <PivotTable {...props} />;}
    if (down ? !across || roles.row_2 || roles.column_2 || roles.value_2 : !across && roles.value?.ref) {return <TableVisual {...props} />;}
  }
  return <PivotMatrix {...props} />;
};

const pivotRoles = ({ roles }: InterpretedVisual) => ({ colRole: roles.columns ?? roles.column, rowRole: roles.rows ?? roles.row });

const PivotMatrix: React.FC<MatrixVisualProps> = (props) => {
  const {
    visual: first, paging,
    rowField = 'row',
    colField = 'col',
    valueField = 'value',
    showSubtotals: totals = true,
  } = props;
  const { visual: loaded, onScroll, footer, loadMore } = useVisualWindow(first, paging);
  const pivot = pivotRoles(loaded);
  const sums = loaded.roles.entity || loaded.roles.data ? null : rowTotals(loaded, { keys: [pivot.rowRole, pivot.colRole], values: pivot.rowRole && pivot.colRole ? [loaded.roles.value] : [] });
  const visual = sums?.visual ?? loaded;
  const frame = React.useRef<HTMLDivElement>(null);
  const tableRef = React.useRef<HTMLTableElement>(null);
  const room = useSideRoom(frame);
  useChartMarks(tableRef, {
    hintId: `${visualSid(visual.name)}-hint`,
    onEdge: (direction) => {
      if (direction === 'down' || direction === 'end') {loadMore?.();}
      return false;
    },
    scrollRef: frame,
  });
  const title = displayTitle(visual.title, visual.name);
  const { colRole, rowRole } = pivotRoles(visual);
  const resolvedRowField = fieldFromRef(rowRole?.ref, rowField);
  const resolvedColField = fieldFromRef(colRole?.ref, colField);
  const resolvedValueField = fieldFromRef(visual.roles.value?.ref, valueField);
  const headings = [[rowRole, resolvedRowField], [colRole, resolvedColField]] as const;
  const [rowHeading, columnHeading] = headings.map(([role, name]) => visual.role_labels?.[role?.ref ?? ''] ?? name);
  let rowsData: Row[] = [];

  if (Array.isArray(visual.roles.entity?.data)) {
    rowsData = visual.roles.entity.data as Row[];
  } else if (Array.isArray(visual.roles.data?.data)) {
    rowsData = visual.roles.data.data as Row[];
  } else if (rowRole && colRole && visual.roles.value) {
    const axes = [rowRole, colRole, visual.roles.value];
    const [rows, columns, values] = axes.map((role) => columnForRef(role.ref, role.data));
    rowsData = rows.map((row, i) => ({ [resolvedRowField]: row, [resolvedColField]: columns[i], [resolvedValueField]: values[i] }));
  } else {
    for (const roleKey of Object.keys(visual.roles)) {
      const d = visual.roles[roleKey]?.data;
      if (Array.isArray(d)) {
        rowsData = d as Row[];
        break;
      }
    }
  }

  const pattern = roleFormat(visual, visual.roles.value?.ref);
  const showSubtotals = totals && !footer && !visual.row_limited && !(visual.roles.value && addition(visual, visual.roles.value.ref) === 'no');
  const format = pattern
    ? (value: number) => formatScalar(value, undefined, pattern)
    : (value: number) => value.toLocaleString('en-US');
  const headerText = (ref: string | undefined, header: string) => {
    if (header.trim() === '') {return tr('(En blanco)', '(Blank)');}
    const code = visual.role_formats?.[ref ?? ''];
    return datePartText(ref ?? '', Number(header)) ?? (code ? formatScalar(header, undefined, code) : dateText(header));
  };
  if (sums?.refused) {return <NotAddable visual={visual} />;}
  const matrix = buildMatrixPivot(rowsData, resolvedRowField, resolvedColField, resolvedValueField, format, (field, values) => (
    axisOrder(visual, (field === resolvedRowField ? rowRole : colRole)?.ref ?? '', values)
  ));
  const numericColumns = matrix.colHeaders.map((_, cIdx) => matrix.cells.some((row) => row[cIdx]?.numeric));
  const { color, value: measured } = visual.roles;
  const scale = !color || color.ref === measured?.ref ? visual.look?.color_scale : undefined;
  const shown = scale ? matrix.cells.flat().map(({ value }) => value).filter((value) => typeof value === 'number') : [];
  const { shade } = measureShade(Math.min(...shown), Math.max(...shown), scale);
  const shading = (value: unknown): React.CSSProperties | undefined => {
    if (!scale || typeof value !== 'number') {return undefined;}
    const background = shade(value);
    return { background, color: inkOn(background) };
  };
  const blank = tr('(En blanco)', '(Blank)');
  const rowRaw = new Map<string, Scalar>();
  const colRaw = new Map<string, Scalar>();
  const cellRows = new Map<string, number | undefined>();
  rowsData.forEach((row, index) => {
    const rawRow = row[resolvedRowField];
    const rawCol = row[resolvedColField];
    const rKey = rawRow !== undefined && rawRow !== null ? String(rawRow) : blank;
    const cKey = rawCol !== undefined && rawCol !== null ? String(rawCol) : blank;
    if (!rowRaw.has(rKey) || rawRow === null || rawRow === undefined) {rowRaw.set(rKey, (rawRow as Scalar) ?? null);}
    if (!colRaw.has(cKey) || rawCol === null || rawCol === undefined) {colRaw.set(cKey, (rawCol as Scalar) ?? null);}
    const cellKey = JSON.stringify([rKey, cKey]);
    const sourceRow = sums ? (sums.rows[index]?.length === 1 ? sums.rows[index][0] : undefined) : index;
    cellRows.set(cellKey, cellRows.has(cellKey) ? undefined : sourceRow);
  });
  const select = matrixSelection({ ...props, visual: loaded });
  const pbiMatrix = Boolean(visual.clustered_measures);
  const explicitBg = visual.properties?.background_color;
  const customBackground = typeof explicitBg === 'string' && explicitBg !== 'transparent' && !/^#fff(?:fff)?(?:ff)?$/i.test(explicitBg);
  const bandRows = pbiMatrix && !scale && !customBackground;
  const boldTotals = pbiMatrix && visual.properties?.bold !== false;
  const totalCellStyle = boldTotals ? boldNumericStyle : numericStyle;
  const footerCellStyle = pbiMatrix ? { ...totalCellStyle, borderTop: '1px solid var(--dv-card-border, #d8e0e7)' } : numericStyle;

  if (matrix.rowHeaders.length === 0 || matrix.colHeaders.length === 0) {
    return (
      <div
        className="dataviz-matrix-empty"
        role="region"
        aria-label={tr(`${title}: matriz sin datos`, `${title} - Empty Matrix`)}
        tabIndex={0}
      >
        <h4>{title}</h4>
        <p>{tr('No hay datos para la matriz.', 'No matrix data available to render.')}</p>
      </div>
    );
  }

  let hasSelectable = false;
  const colHeaderNodes = matrix.colHeaders.map((col, cIdx) => {
    const text = headerText(colRole?.ref, col);
    const state = select(colRole ? [{ fieldRef: colRole.ref, value: colRaw.get(col) ?? null }] : [], text, undefined, true, { x: cIdx + 1, y: 0 });
    if (state.selectable) {hasSelectable = true;}
    const baseStyle = numericColumns[cIdx] ? numericStyle : undefined;
    return (
      <th
        key={col}
        role="columnheader"
        scope="col"
        className={state.exact ? 'dataviz-matrix-col-header dv-table-row--selected' : 'dataviz-matrix-col-header'}
        style={baseStyle || state.style ? { ...baseStyle, ...state.style } : undefined}
        {...state.attrs}
      >
        {text}
      </th>
    );
  });
  const bodyRowNodes = matrix.rowHeaders.map((rHeader, rIdx) => {
    const rowText = headerText(rowRole?.ref, rHeader);
    const rowVal = rowRaw.get(rHeader) ?? null;
    const rowState = select(rowRole ? [{ fieldRef: rowRole.ref, value: rowVal }] : [], rowText, undefined, true, { x: 0, y: rIdx + 1 });
    if (rowState.selectable) {hasSelectable = true;}
    return (
      <tr key={rHeader} style={bandRows && rIdx % 2 === 1 ? pbiRowBandStyle : undefined}>
        <th
          role="rowheader"
          scope="row"
          className={rowState.exact ? 'dataviz-matrix-row-header dv-table-row--selected' : 'dataviz-matrix-row-header'}
          style={rowState.style}
          {...rowState.attrs}
        >
          {rowText}
        </th>
        {matrix.colHeaders.map((cHeader, cIdx) => {
          const cell = matrix.cells[rIdx][cIdx];
          const colText = headerText(colRole?.ref, cHeader);
          const colVal = colRaw.get(cHeader) ?? null;
          const cellKey = JSON.stringify([rHeader, cHeader]);
          const label = `${rowText}, ${colText}: ${cell.formattedValue}`;
          const cellFields = rowRole && colRole
            ? [{ fieldRef: rowRole.ref, value: rowVal }, { fieldRef: colRole.ref, value: colVal }]
            : [];
          const cellState = select(cellFields, label, cellRows.get(cellKey), cellRows.has(cellKey) && cell.value !== null, { x: cIdx + 1, y: rIdx + 1 });
          if (cellState.selectable) {hasSelectable = true;}
          const tinted = shading(cell.value);
          const baseStyle = cell.numeric || tinted ? { ...(cell.numeric && numericStyle), ...tinted } : undefined;
          return (
            <td
              key={`${rHeader}-${cHeader}`}
              className={cellState.exact ? 'dataviz-matrix-cell dv-table-row--selected' : 'dataviz-matrix-cell'}
              style={baseStyle || cellState.style ? { ...baseStyle, ...cellState.style } : undefined}
              aria-label={label}
              {...cellState.attrs}
            >
              {cell.formattedValue}
            </td>
          );
        })}
        {showSubtotals && (
          <td
            className="dataviz-matrix-cell dataviz-matrix-row-total"
            style={totalCellStyle}
            aria-label={tr(`Total de ${rHeader}: ${format(matrix.rowTotals[rHeader])}`, `${rHeader} Total: ${format(matrix.rowTotals[rHeader])}`)}
          >
            {format(matrix.rowTotals[rHeader])}
          </td>
        )}
      </tr>
    );
  });

  return (
    <div className="dataviz-matrix-container" role="region" aria-label={title} tabIndex={hasSelectable ? undefined : 0} ref={frame}
      style={{ height: '100%', overflow: 'auto' }} onScroll={({ currentTarget }) => onScroll(currentTarget)}>
      <h4 className="dataviz-matrix-title">{title}</h4>
      {sums && addition(visual, visual.roles.value.ref) === 'unknown' && <p data-row-note="true" style={{ fontSize: 11, margin: '0 0 4px' }}>{sumNote(sums.merged)}</p>}
      <table
        ref={tableRef}
        className="dataviz-matrix-table"
        role="grid"
        aria-label={tr(`Matriz de ${title}`, `Pivot matrix for ${title}`)}
      >
        {room && <caption><SideScroll frame={frame} room={room} /></caption>}
        {!room && <caption className="sr-only">{tr(`Matriz de ${rowHeading} por ${columnHeading}`, `Matrix visualization displaying ${rowHeading} by ${columnHeading}`)}</caption>}
        <thead>
          <tr>
            <th role="columnheader" scope="col" className="dataviz-matrix-header-corner">
              {`${rowHeading} / ${columnHeading}`}
            </th>
            {colHeaderNodes}
            {showSubtotals && (
              <th role="columnheader" scope="col" className="dataviz-matrix-total-header" style={totalCellStyle}>
                Total
              </th>
            )}
          </tr>
        </thead>
        <tbody>
          {bodyRowNodes}
        </tbody>
        {showSubtotals && (
          <tfoot>
            <tr className="dataviz-matrix-footer-row">
              <th role="rowheader" scope="row" className="dataviz-matrix-total-header" style={footerCellStyle}>
                Total
              </th>
              {matrix.colHeaders.map((col) => (
                <td
                  key={`total-${col}`}
                  className="dataviz-matrix-cell dataviz-matrix-col-total"
                  style={footerCellStyle}
                  aria-label={tr(`Total de la columna ${col}: ${format(matrix.colTotals[col])}`, `Column Total for ${col}: ${format(matrix.colTotals[col])}`)}
                >
                  {format(matrix.colTotals[col])}
                </td>
              ))}
              <td
                className="dataviz-matrix-cell dataviz-matrix-grand-total"
                style={footerCellStyle}
                aria-label={tr(`Total general: ${format(matrix.grandTotal)}`, `Grand Total: ${format(matrix.grandTotal)}`)}
              >
                {format(matrix.grandTotal)}
              </td>
            </tr>
          </tfoot>
        )}
      </table>
      {footer}
    </div>
  );
};

const numericStyle: React.CSSProperties = { textAlign: 'right' };
const boldNumericStyle: React.CSSProperties = { fontWeight: 700, textAlign: 'right' };
const pbiRowBandStyle: React.CSSProperties = { backgroundColor: 'var(--dv-row-band, #f3f2f1)' };

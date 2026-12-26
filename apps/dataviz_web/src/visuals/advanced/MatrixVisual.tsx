import React from 'react';
import type { InterpretedVisual, Row } from '../../runtime/types';
import type { MatrixPivotResult, MatrixCell } from './types';
import { displayTitle } from '../base/title';
import { TableVisual } from '../base/TableVisual';
import type { VisualProps } from '../base/types';
import { PivotTable } from './PivotTable';
import { SideScroll, useSideRoom } from '../base/sideScroll';
import { useVisualWindow } from '../base/useVisualWindow';
import { NotAddable, addition, rowTotals, sumNote } from '../base/RowTotals';
import { dateOrder } from '../base/chartPrimitives';
import { columnForRef, datePartText, dateText, formatScalar, roleFormat } from '../base/data';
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

  const rowSet = new Set<string>();
  const colSet = new Set<string>();
  const valueMap = new Map<string, Map<string, number | string | null>>();

  for (const r of rows) {
    const rVal = r[rowField] !== undefined && r[rowField] !== null ? String(r[rowField]) : tr('(En blanco)', '(Blank)');
    const cVal = r[colField] !== undefined && r[colField] !== null ? String(r[colField]) : tr('(En blanco)', '(Blank)');
    rowSet.add(rVal);
    colSet.add(cVal);
    let rowValues = valueMap.get(rVal);
    if (!rowValues) {
      rowValues = new Map();
      valueMap.set(rVal, rowValues);
    }
    rowValues.set(cVal, (r[valueField] as number | string | null) ?? null);
  }

  const [rowHeaders, colHeaders] = [rowSet, colSet].map((headers) => {
    const names = [...headers];
    const blank = tr('(En blanco)', '(Blank)');
    return dateOrder(names.map((name) => (name === blank ? null : name))).map((index) => names[index]);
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
    if (down && across && roles.value && (roles.row_2 || roles.column_2 || roles.value_2)) {return <PivotTable {...props} />;}
    if (down ? !across || roles.row_2 || roles.column_2 || roles.value_2 : !across && roles.value?.ref) {return <TableVisual {...props} />;}
  }
  return <PivotMatrix {...props} />;
};

const pivotRoles = ({ roles }: InterpretedVisual) => ({ colRole: roles.columns ?? roles.column, rowRole: roles.rows ?? roles.row });

const PivotMatrix: React.FC<MatrixVisualProps> = ({
  visual: first, paging,
  rowField = 'row',
  colField = 'col',
  valueField = 'value',
  showSubtotals: totals = true,
}) => {
  const { visual: loaded, onScroll, footer } = useVisualWindow(first, paging);
  const pivot = pivotRoles(loaded);
  const sums = loaded.roles.entity || loaded.roles.data ? null : rowTotals(loaded, { keys: [pivot.rowRole, pivot.colRole], values: pivot.rowRole && pivot.colRole ? [loaded.roles.value] : [] });
  const visual = sums?.visual ?? loaded;
  const frame = React.useRef<HTMLDivElement>(null);
  const room = useSideRoom(frame);
  const title = displayTitle(visual.title, visual.name);
  const { colRole, rowRole } = pivotRoles(visual);
  const resolvedRowField = fieldFromRef(rowRole?.ref, rowField);
  const resolvedColField = fieldFromRef(colRole?.ref, colField);
  const resolvedValueField = fieldFromRef(visual.roles.value?.ref, valueField);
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
  const showSubtotals = totals && !footer && !(visual.roles.value && addition(visual, visual.roles.value.ref) === 'no');
  const format = pattern
    ? (value: number) => formatScalar(value, undefined, pattern)
    : (value: number) => value.toLocaleString('en-US');
  const headerText = (ref: string | undefined, header: string) => {
    if (header.trim() === '') {return tr('(En blanco)', '(Blank)');}
    const code = visual.role_formats?.[ref ?? ''];
    return datePartText(ref ?? '', Number(header)) ?? (code ? formatScalar(header, undefined, code) : dateText(header));
  };
  if (sums?.refused) {return <NotAddable visual={visual} />;}
  const matrix = buildMatrixPivot(rowsData, resolvedRowField, resolvedColField, resolvedValueField, format);
  const numericColumns = matrix.colHeaders.map((_, cIdx) => matrix.cells.some((row) => row[cIdx]?.numeric));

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

  return (
    <div className="dataviz-matrix-container" role="region" aria-label={title} tabIndex={0} ref={frame}
      style={{ height: '100%', overflow: 'auto' }} onScroll={({ currentTarget }) => onScroll(currentTarget)}>
      <h4 className="dataviz-matrix-title">{title}</h4>
      {sums && addition(visual, visual.roles.value.ref) === 'unknown' && <p data-row-note="true" style={{ fontSize: 11, margin: '0 0 4px' }}>{sumNote(sums.merged)}</p>}
      <table
        className="dataviz-matrix-table"
        role="grid"
        aria-label={tr(`Matriz de ${title}`, `Pivot matrix for ${title}`)}
      >
        {room && <caption><SideScroll frame={frame} room={room} /></caption>}
        {!room && <caption className="sr-only">{tr(`Matriz de ${resolvedRowField} por ${resolvedColField}`, `Matrix visualization displaying ${resolvedRowField} by ${resolvedColField}`)}</caption>}
        <thead>
          <tr>
            <th role="columnheader" scope="col" className="dataviz-matrix-header-corner">
              {`${resolvedRowField} / ${resolvedColField}`}
            </th>
            {matrix.colHeaders.map((col, cIdx) => (
              <th key={col} role="columnheader" scope="col" className="dataviz-matrix-col-header" style={numericColumns[cIdx] ? numericStyle : undefined}>
                {headerText(colRole?.ref, col)}
              </th>
            ))}
            {showSubtotals && (
              <th role="columnheader" scope="col" className="dataviz-matrix-total-header" style={numericStyle}>
                Total
              </th>
            )}
          </tr>
        </thead>
        <tbody>
          {matrix.rowHeaders.map((rHeader, rIdx) => (
            <tr key={rHeader}>
              <th role="rowheader" scope="row" className="dataviz-matrix-row-header">
                {headerText(rowRole?.ref, rHeader)}
              </th>
              {matrix.colHeaders.map((cHeader, cIdx) => {
                const cell = matrix.cells[rIdx][cIdx];
                return (
                  <td
                    key={`${rHeader}-${cHeader}`}
                    className="dataviz-matrix-cell"
                    style={cell.numeric ? numericStyle : undefined}
                    aria-label={`${headerText(rowRole?.ref, rHeader)}, ${headerText(colRole?.ref, cHeader)}: ${cell.formattedValue}`}
                  >
                    {cell.formattedValue}
                  </td>
                );
              })}
              {showSubtotals && (
                <td
                  className="dataviz-matrix-cell dataviz-matrix-row-total"
                  style={numericStyle}
                  aria-label={tr(`Total de ${rHeader}: ${format(matrix.rowTotals[rHeader])}`, `${rHeader} Total: ${format(matrix.rowTotals[rHeader])}`)}
                >
                  {format(matrix.rowTotals[rHeader])}
                </td>
              )}
            </tr>
          ))}
        </tbody>
        {showSubtotals && (
          <tfoot>
            <tr className="dataviz-matrix-footer-row">
              <th role="rowheader" scope="row" className="dataviz-matrix-total-header" style={numericStyle}>
                Total
              </th>
              {matrix.colHeaders.map((col) => (
                <td
                  key={`total-${col}`}
                  className="dataviz-matrix-cell dataviz-matrix-col-total"
                  style={numericStyle}
                  aria-label={tr(`Total de la columna ${col}: ${format(matrix.colTotals[col])}`, `Column Total for ${col}: ${format(matrix.colTotals[col])}`)}
                >
                  {format(matrix.colTotals[col])}
                </td>
              ))}
              <td
                className="dataviz-matrix-cell dataviz-matrix-grand-total"
                style={numericStyle}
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

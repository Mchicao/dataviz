import { useId } from 'react';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import { arithmetic, filters, types } from './preparation';
import type { Step } from './preparation';

export function stepNames(es: boolean): Record<Step['op'], string> {
  return {
    change_type: es ? 'Cambiar tipo' : 'Change type', rename: es ? 'Renombrar' : 'Rename',
    filter: es ? 'Filtrar filas' : 'Filter rows', sort: es ? 'Ordenar' : 'Sort', trim: es ? 'Recortar espacios' : 'Trim spaces',
    replace: es ? 'Reemplazar valores' : 'Replace values', select: es ? 'Conservar columnas' : 'Keep columns',
    remove: es ? 'Quitar columnas' : 'Remove columns', deduplicate: es ? 'Quitar duplicados' : 'Remove duplicates',
    skip: es ? 'Omitir primeras filas' : 'Skip first rows', split: es ? 'Dividir columna' : 'Split column',
    combine: es ? 'Combinar columnas' : 'Combine columns', calculate: es ? 'Calcular columna' : 'Calculate column',
    append: es ? 'Anexar tabla' : 'Append table', join: es ? 'Combinar tablas' : 'Join tables',
    pivot: es ? 'Dinamizar columna' : 'Pivot column', unpivot: es ? 'Anular dinamización' : 'Unpivot columns',
  };
}

export function typeNames(es: boolean) {
  return es ? { string: 'Texto', int64: 'Entero', decimal: 'Decimal', date: 'Fecha', boolean: 'Lógico' }
    : { string: 'Text', int64: 'Integer', decimal: 'Decimal', date: 'Date', boolean: 'Boolean' };
}

function newStep(op: Step['op'], column: string, table: string): Step {
  switch (op) {
    case 'change_type': { return { op, column, physical_type: 'string', nullable: true }; }
    case 'trim': { return { op, column }; }
    case 'rename': { return { op, column, to: '' }; }
    case 'filter': { return { op, column, operator: 'eq', value: '' }; }
    case 'sort': { return { op, column, descending: false }; }
    case 'replace': { return { op, column, from: '', to: '' }; }
    case 'select': case 'remove': case 'deduplicate': { return { op, columns: [column] }; }
    case 'skip': { return { op, count: 1 }; }
    case 'split': { return { op, column, delimiter: ',', into: ['', ''] }; }
    case 'combine': { return { op, columns: [column, ''], delimiter: ' ', to: '' }; }
    case 'calculate': { return { op, left: column, operator: 'add', right: '', to: '' }; }
    case 'append': { return { op, table }; }
    case 'join': { return { op, table, left_on: column, right_on: '', how: 'left' }; }
    case 'pivot': { return { op, column, values_from: '' }; }
    default: { return { op, columns: [column], attribute: '', value: '' }; }
  }
}

export function StepEditor({ step, change, locale, columns, aliases }: {
  step: Step; change: (value: Step) => void; locale: ConnectionsLocale; columns: string[]; aliases: string[];
}) {
  const id = useId();
  const es = locale === 'es';
  const copy = connectionCopy(locale);
  const names = stepNames(es);
  const text = (label: string, value: string, set: (next: string) => void, list?: string, required = true) =>
    <label>{label}<input required={required} value={value} list={list} onChange={(event) => set(event.target.value)} /></label>;
  function choice<T extends string>(label: string, value: T, options: readonly T[], labels: Record<T, string>, set: (next: T) => void) {
    return <label>{label}<select value={value} onChange={(event) => {
      const next = options.find((item) => item === event.target.value);
      if (next) { set(next); }
    }}>{options.map((item) => <option key={item} value={item}>{labels[item]}</option>)}</select></label>;
  }
  function fields(values: string[], set: (next: string[]) => void, minimum: number, output = false) {
    const label = output ? (es ? 'Nueva columna' : 'New column') : copy.column;
    return <div className="dv-prep-fields">{values.map((value, index) => <div key={index} className="dv-prep-line">
      {text(`${label} ${index + 1}`, value, (next) => set(values.map((item, i) => i === index ? next : item)), output ? undefined : id)}
      {values.length > minimum && <button type="button" className="dv-button-secondary" onClick={() => set(values.filter((_, i) => index !== i))}>
        {es ? 'Quitar' : 'Remove'}</button>}
    </div>)}<button type="button" className="dv-button-secondary" onClick={() => set([...values, ''])}>{es ? 'Otra columna' : 'Another column'}</button></div>;
  }
  return <div className="dv-prep-fields">
    <datalist id={id}>{columns.map((name) => <option key={name} value={name} />)}</datalist>
    <datalist id={`${id}-tables`}>{aliases.map((name) => <option key={name} value={name} />)}</datalist>
    {choice(es ? 'Transformación' : 'Transformation', step.op, Object.keys(names) as Step['op'][], names,
      (op) => change(newStep(op, 'column' in step ? step.column : columns[0] ?? '', aliases[0] ?? '')))}
    {'column' in step && text(copy.column, step.column, (column) => change({ ...step, column }), id)}
    {'columns' in step && fields(step.columns, (columns) => change({ ...step, columns }), step.op === 'combine' ? 2 : 1)}
    {'table' in step && text(es ? 'Alias de tabla' : 'Table alias', step.table, (table) => change({ ...step, table }), `${id}-tables`)}
    {step.op === 'join' && <>
      {text(es ? 'Clave principal' : 'Primary key column', step.left_on, (left_on) => change({ ...step, left_on }), id)}
      {text(es ? 'Clave secundaria' : 'Secondary key column', step.right_on, (right_on) => change({ ...step, right_on }))}
      {choice(es ? 'Filas' : 'Rows', step.how, ['inner', 'left'] as const, { inner: es ? 'Solo coincidencias' : 'Matches only',
        left: es ? 'Todas las principales' : 'All primary rows' }, (how) => change({ ...step, how }))}
    </>}
    {step.op === 'change_type' && <>
      {choice(copy.type, step.physical_type, types, typeNames(es), (physical_type) => change({ op: step.op, column: step.column,
        physical_type, nullable: step.nullable ?? true, ...(physical_type === 'decimal' ? { precision: 38, scale: 2 } : {}) }))}
      {step.physical_type === 'decimal' && <div className="dv-prep-line">
        <label>{copy.precision}<input required type="number" min={1} max={38} value={step.precision ?? 38}
          onChange={(event) => change({ ...step, precision: Number(event.target.value) })} /></label>
        <label>{copy.scale}<input required type="number" min={0} max={step.precision ?? 38} value={step.scale ?? 2}
          onChange={(event) => change({ ...step, scale: Number(event.target.value) })} /></label>
      </div>}
      <label><input type="checkbox" checked={step.nullable ?? true} onChange={(event) => change({ ...step, nullable: event.target.checked })} /> {copy.nullable}</label>
    </>}
    {step.op === 'sort' && <label><input type="checkbox" checked={step.descending ?? false}
      onChange={(event) => change({ ...step, descending: event.target.checked })} /> {es ? 'Descendente' : 'Descending'}</label>}
    {step.op === 'skip' && <label>{es ? 'Número de filas' : 'Row count'}<input type="number" min={0} required value={step.count}
      onChange={(event) => change({ ...step, count: Number(event.target.value) })} /></label>}
    {step.op === 'filter' && <>
      {choice(es ? 'Condición' : 'Condition', step.operator, filters, { eq: '=', ne: '≠', gt: '>', gte: '≥', lt: '<', lte: '≤',
        contains: es ? 'Contiene' : 'Contains', is_null: es ? 'Es nulo' : 'Is null', not_null: es ? 'No es nulo' : 'Is not null' },
      (operator) => change({ op: step.op, column: step.column, operator, ...(operator === 'is_null' || operator === 'not_null' ? {} : { value: step.value ?? '' }) }))}
      {step.operator !== 'is_null' && step.operator !== 'not_null' && text(es ? 'Valor' : 'Value', step.value ?? '', (value) => change({ ...step, value }), undefined, false)}
    </>}
    {step.op === 'calculate' && <>
      {text(es ? 'Primera columna' : 'First column', step.left, (left) => change({ ...step, left }), id)}
      {choice(es ? 'Operación' : 'Operation', step.operator, arithmetic, { add: '+', subtract: '−', multiply: '×', divide: '÷' }, (operator) => change({ ...step, operator }))}
      {text(es ? 'Segunda columna' : 'Second column', step.right, (right) => change({ ...step, right }), id)}
    </>}
    {step.op === 'pivot' && text(es ? 'Columna de valores' : 'Values column', step.values_from, (values_from) => change({ ...step, values_from }), id)}
    {step.op === 'unpivot' && <>
      {text(es ? 'Nombre del atributo' : 'Attribute name', step.attribute, (attribute) => change({ ...step, attribute }))}
      {text(es ? 'Nombre del valor' : 'Value name', step.value, (value) => change({ ...step, value }))}
    </>}
    {'delimiter' in step && text(es ? 'Separador' : 'Delimiter', step.delimiter, (delimiter) => change({ ...step, delimiter }), undefined, step.op === 'split')}
    {step.op === 'split' && fields(step.into, (into) => change({ ...step, into }), 2, true)}
    {step.op === 'replace' && text(es ? 'Buscar' : 'Find', step.from, (from) => change({ ...step, from }))}
    {'to' in step && text(step.op === 'replace' ? (es ? 'Sustituir por' : 'Replace with') : (es ? 'Nuevo nombre' : 'New name'),
      step.to, (to) => change({ ...step, to }), undefined, step.op !== 'replace')}
  </div>;
}

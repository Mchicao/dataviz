import { CANONICAL_CONTRACT, validateCanonicalExpression } from '../types';
import type { DataType, Entity, Expression, Field, Metric, Operation, SemanticModel } from '../types';
import { materialize } from '../operations';
import { tr } from '../../uiText';


const EXPRESSION_CONTRACT = CANONICAL_CONTRACT.semantic.expression;
export const AGG_FUNCS: readonly string[] = EXPRESSION_CONTRACT.agg_funcs.filter((name) => name !== 'percentile');
const NUMERIC_AGG_FUNCS = new Set(['sum', 'avg', 'median', 'stddev_samp', 'stddev_pop', 'var_samp', 'var_pop', 'percentile']);
const SCALAR_FUNCS: readonly string[] = EXPRESSION_CONTRACT.scalar_funcs;

const KEYWORDS = new Set(['AND', 'OR', 'NOT', 'IF', 'NULL', 'TRUE', 'FALSE', 'DISTINCT', 'FILTER']);

function formulaError(message: string): Error {
  const error = new Error(message);
  error.name = 'FormulaError';
  return error;
}


type TokenType = 'number' | 'string' | 'field' | 'measure' | 'parameter' | 'ident' | 'op';

interface Token {
  type: TokenType;
  value: string;
  pos: number;
}

const IDENT_START = /[A-Za-z_]/;
const IDENT_PART = /[A-Za-z0-9_]/;
const DIGIT = /[0-9]/;
const OPERATORS = ['<=', '>=', '<>', '||', '+', '-', '*', '/', '<', '>', '=', '(', ')', ','];

function readQuotedName(text: string, open: number, close: string): { value: string; end: number } {
  const index = text.indexOf(close, open);
  if (index === -1) {
    throw formulaError(tr(`Falta cerrar "${close}" iniciado en la posición ${open}.`, `Missing closing "${close}" opened at position ${open}.`));
  }
  const value = text.slice(open, index).trim();
  if (!value) {
    throw formulaError(tr(`Referencia vacía en la posición ${open}.`, `Empty reference at position ${open}.`));
  }
  return { value, end: index + close.length };
}

function tokenize(text: string): Token[] {
  const tokens: Token[] = [];
  let pos = 0;
  while (pos < text.length) {
    const char = text[pos]!;
    if (/\s/.test(char)) {
      pos += 1;
      continue;
    }
    const at = pos;
    if (DIGIT.test(char)) {
      let value = '';
      while (pos < text.length && DIGIT.test(text[pos]!)) {
        value += text[pos];
        pos += 1;
      }
      if (text[pos] === '.' && DIGIT.test(text[pos + 1] ?? '')) {
        value += '.';
        pos += 1;
        while (pos < text.length && DIGIT.test(text[pos]!)) {
          value += text[pos];
          pos += 1;
        }
      }
      tokens.push({ pos: at, type: 'number', value });
      continue;
    }
    if (char === "'") {
      pos += 1;
      let value = '';
      for (;;) {
        if (pos >= text.length) {
          throw formulaError(tr(`Texto sin cerrar iniciado en la posición ${at}; cierra con '.`, `Unclosed text starting at position ${at}; close it with '.`));
        }
        if (text[pos] === "'") {
          if (text[pos + 1] === "'") {
            value += "'";
            pos += 2;
            continue;
          }
          pos += 1;
          break;
        }
        value += text[pos];
        pos += 1;
      }
      tokens.push({ pos: at, type: 'string', value });
      continue;
    }
    if (char === '[') {
      const name = readQuotedName(text, pos + 1, ']');
      pos = name.end;
      tokens.push({ pos: at, type: 'field', value: name.value });
      continue;
    }
    if (char === '{') {
      const name = readQuotedName(text, pos + 1, '}');
      pos = name.end;
      tokens.push({ pos: at, type: 'measure', value: name.value });
      continue;
    }
    if (char === '@') {
      pos += 1;
      let value = '';
      while (pos < text.length && IDENT_PART.test(text[pos]!)) {
        value += text[pos];
        pos += 1;
      }
      if (!value) {
        throw formulaError(tr(`Falta el nombre del parámetro después de "@" (posición ${at}).`, `Missing parameter name after "@" (position ${at}).`));
      }
      for (;;) {
        let cursor = pos;
        while (cursor < text.length && /\s/.test(text[cursor]!)) {
          cursor += 1;
        }
        const word = /^[A-Za-z_][A-Za-z0-9_]*/.exec(text.slice(cursor))?.[0];
        if (cursor > pos && word && !KEYWORDS.has(word.toUpperCase())) {
          value += ' ';
          pos = cursor;
          while (pos < text.length && IDENT_PART.test(text[pos]!)) {
            value += text[pos];
            pos += 1;
          }
          continue;
        }
        break;
      }
      tokens.push({ pos: at, type: 'parameter', value });
      continue;
    }
    if (IDENT_START.test(char)) {
      let value = '';
      while (pos < text.length && IDENT_PART.test(text[pos]!)) {
        value += text[pos];
        pos += 1;
      }
      tokens.push({ pos: at, type: 'ident', value });
      continue;
    }
    let operator: string | undefined;
    for (const candidate of OPERATORS) {
      if (text.startsWith(candidate, pos)) {
        operator = candidate;
        break;
      }
    }
    if (operator) {
      pos += operator.length;
      tokens.push({ pos: at, type: 'op', value: operator });
      continue;
    }
    throw formulaError(tr(`Carácter no válido "${char}" en la posición ${at}.`, `Invalid character "${char}" at position ${at}.`));
  }
  return tokens;
}


const COMPARISON_OPS = new Set(['=', '<>', '<', '<=', '>', '>=']);

const BINARY_TOKEN_TO_OP = (token: Token): string | undefined => (
  token.type === 'ident'
    ? { AND: 'and', OR: 'or' }[token.value.toUpperCase()]
    : { '||': 'concat', '*': 'mul', '+': 'add', '-': 'sub', '/': 'div' }[token.value]
);

class Parser {
  private index = 0;
  private readonly tokens: Token[];

  constructor(tokens: Token[]) {
    this.tokens = tokens;
  }

  parse(): Expression {
    const expression = this.parseOr();
    this.expectEnd();
    return expression;
  }

  private peek(): Token | undefined {
    return this.tokens[this.index];
  }

  private next(): Token {
    const token = this.tokens[this.index];
    if (!token) {
      throw formulaError(tr('La fórmula termina de forma inesperada.', 'The formula ends unexpectedly.'));
    }
    this.index += 1;
    return token;
  }

  private matchOp(...values: string[]): Token | undefined {
    const token = this.peek();
    if (token?.type === 'op' && values.includes(token.value)) {
      this.index += 1;
      return token;
    }
    return undefined;
  }

  private matchKeyword(word: string): boolean {
    const token = this.peek();
    if (token?.type === 'ident' && token.value.toUpperCase() === word) {
      this.index += 1;
      return true;
    }
    return false;
  }

  private expectOp(value: string): void {
    const token = this.next();
    if (token.type !== 'op' || token.value !== value) {
      throw formulaError(tr(`Se esperaba "${value}" en la posición ${token.pos}.`, `Expected "${value}" at position ${token.pos}.`));
    }
  }

  private expectEnd(): void {
    const token = this.peek();
    if (token) {
      throw formulaError(tr(`Hay texto adicional a partir de la posición ${token.pos}.`, `There is extra text from position ${token.pos}.`));
    }
  }

  private binaryLoop(operands: () => Expression, ops: readonly string[]): Expression {
    let left = operands.call(this);
    for (;;) {
      const token = this.peek();
      const matches = token
        && ((token.type === 'ident' && ops.includes(token.value.toUpperCase()))
          || (token.type === 'op' && ops.includes(token.value)));
      if (!token || !matches) {
        return left;
      }
      const op = BINARY_TOKEN_TO_OP(token);
      if (!op) {
        throw formulaError(tr(`Operador no admitido "${token.value}" en la posición ${token.pos}.`, `Unsupported operator "${token.value}" at position ${token.pos}.`));
      }
      this.index += 1;
      left = { children: [left, operands.call(this)], kind: 'binary', op };
    }
  }

  private parseOr(): Expression {
    return this.binaryLoop(this.parseAnd, ['or']);
  }

  private parseAnd(): Expression {
    return this.binaryLoop(this.parseComparison, ['and']);
  }

  private parseComparison(): Expression {
    if (this.matchKeyword('NOT')) {
      return { children: [this.parseComparison()], kind: 'unary', op: 'not' };
    }
    const left = this.parseConcat();
    const token = this.peek();
    if (token?.type === 'op' && COMPARISON_OPS.has(token.value)) {
      this.index += 1;
      const right = this.parseConcat();
      const chained = this.peek();
      if (chained?.type === 'op' && COMPARISON_OPS.has(chained.value)) {
        throw formulaError(
          tr('Las comparaciones no se pueden encadenar; agrupa con paréntesis y usa AND/OR.', 'Comparisons cannot be chained; group with parentheses and use AND/OR.'),
        );
      }
      const op = token.value === '=' ? 'eq' : token.value === '<>'
        ? 'ne'
        : token.value === '<' ? 'lt' : token.value === '<=' ? 'le'
        : token.value === '>' ? 'gt' : 'ge';
      return { children: [left, right], kind: 'binary', op };
    }
    return left;
  }

  private parseConcat(): Expression {
    return this.binaryLoop(this.parseAdditive, ['||']);
  }

  private parseAdditive(): Expression {
    return this.binaryLoop(this.parseMultiplicative, ['+', '-']);
  }

  private parseMultiplicative(): Expression {
    return this.binaryLoop(this.parseUnary, ['*', '/']);
  }

  private parseUnary(): Expression {
    if (this.matchOp('-')) {
      return { children: [this.parseUnary()], kind: 'unary', op: 'neg' };
    }
    return this.parsePrimary();
  }

  private parsePrimary(): Expression {
    const token = this.next();
    if (token.type === 'number') {
      return { kind: 'literal', value: Number(token.value) };
    }
    if (token.type === 'string') {
      return { kind: 'literal', value: token.value };
    }
    if (token.type === 'field') {
      return parseFieldRef(token.value, token.pos);
    }
    if (token.type === 'measure') {
      return { kind: 'measure_ref', name: token.value };
    }
    if (token.type === 'parameter') {
      return { kind: 'parameter_ref', name: token.value };
    }
    if (token.type === 'op' && token.value === '(') {
      const inner = this.parseOr();
      this.expectOp(')');
      return inner;
    }
    if (token.type === 'ident') {
      const upper = token.value.toUpperCase();
      if (upper === 'TRUE' || upper === 'FALSE') {
        return { kind: 'literal', value: upper === 'TRUE' };
      }
      if (upper === 'NULL') {
        return { kind: 'literal', value: null };
      }
      if (upper === 'IF') {
        return this.parseConditional();
      }
      const agg = AGG_FUNCS.find((candidate) => candidate === token.value.toLowerCase());
      if (agg) {
        return this.parseAggCall(agg);
      }
      const scalar = SCALAR_FUNCS.find((candidate) => candidate === token.value.toLowerCase());
      if (scalar) {
        return this.parseFuncCall(scalar);
      }
      throw formulaError(
        tr(`Nombre o función no admitida "${token.value}". Usa [tabla.campo] para campos, `, `Unsupported name or function "${token.value}". Use [table.field] for fields,`)
          + tr('{Nombre} para métricas, @Nombre para parámetros o una función del contrato canónico.', '{Name} for metrics, @Name for parameters or a supported function.'),
      );
    }
    if (token.type === 'op' && COMPARISON_OPS.has(token.value)) {
      throw formulaError(
        tr(`Comparación incompleta en la posición ${token.pos}: la igualdad usa un solo "=", lo distinto es "<>" y no se encadenan.`, `Incomplete comparison at position ${token.pos}: equality uses a single "=", inequality is "<>" and they cannot be chained.`),
      );
    }
    throw formulaError(tr(`Token inesperado "${token.value}" en la posición ${token.pos}.`, `Unexpected token "${token.value}" at position ${token.pos}.`));
  }

  private parseArgs(): Expression[] {
    this.expectOp('(');
    if (this.matchOp(')')) {
      return [];
    }
    const args: Expression[] = [this.parseOr()];
    while (this.matchOp(',')) {
      args.push(this.parseOr());
    }
    this.expectOp(')');
    return args;
  }

  private parseConditional(): Expression {
    const args = this.parseArgs();
    if (args.length !== 3) {
      throw formulaError(tr('IF requiere exactamente tres argumentos: IF(condición, si_verdadero, si_falso).', 'IF requires exactly three arguments: IF(condition, if_true, if_false).'));
    }
    return { children: args, kind: 'conditional' };
  }

  private parseAggCall(name: string): Expression {
    this.expectOp('(');
    const distinct = this.matchKeyword('DISTINCT');
    const args: Expression[] = [];
    if (!this.matchOp(')')) {
      args.push(this.parseOr());
      while (this.matchOp(',')) {
        args.push(this.parseOr());
      }
      this.expectOp(')');
    }
    if (args.length !== 1) {
      throw formulaError(
        tr(`${name.toUpperCase()} admite un argumento; un segundo valor solo es válido vía FILTER (...).`, `${name.toUpperCase()} takes one argument; a second value is only valid with FILTER (...).`),
      );
    }
    const node: Expression = distinct && name === 'count'
      ? { children: args, kind: 'agg', name: 'count_distinct' }
      : distinct
        ? { children: args, distinct: true, kind: 'agg', name }
        : { children: args, kind: 'agg', name };
    if (this.matchKeyword('FILTER')) {
      this.expectOp('(');
      const filter = this.parseOr();
      this.expectOp(')');
      node.children = [...args, filter];
    }
    return node;
  }

  private parseFuncCall(name: string): Expression {
    const args = this.parseArgs();
    return { children: args, kind: 'func', name };
  }
}

function parseFieldRef(value: string, pos: number): Expression {
  const dot = value.indexOf('.');
  if (dot === -1) {
    return { kind: 'field_ref', name: value };
  }
  const entity = value.slice(0, dot);
  const name = value.slice(dot + 1);
  if (!entity || !name || name.includes('.')) {
    throw formulaError(tr(`Ruta de campo no válida "[${value}]" (posición ${pos}); usa [tabla.campo].`, `Invalid field path "[${value}]" (position ${pos}); use [table.field].`));
  }
  return { entity, kind: 'field_ref', name };
}


export interface FormulaScope {
  fieldsByEntity: Map<string, Set<string>>;
  metricNames: ReadonlySet<string>;
  parameterNames: ReadonlySet<string>;
  selfMetricName?: string;
}

export function scopeFromModel(model: SemanticModel, selfMetricName?: string): FormulaScope {
  return {
    fieldsByEntity: new Map(model.entities.map((entity) => [
      entity.name,
      new Set(entity.fields.map((field) => field.name)),
    ])),
    metricNames: new Set(model.metrics.map((metric) => metric.name)),
    parameterNames: new Set(model.parameters.map((parameter) => parameter.name)),
    selfMetricName,
  };
}

function resolveReferences(expression: Expression, scope: FormulaScope): void {
  if (expression.kind === 'field_ref') {
    if (expression.entity) {
      const fields = scope.fieldsByEntity.get(expression.entity);
      if (!fields) {
        throw formulaError(tr(`Tabla desconocida "${expression.entity}"; revisa [tabla.campo].`, `Unknown table "${expression.entity}"; check [table.field].`));
      }
      if (!expression.name || !fields.has(expression.name)) {
        throw formulaError(tr(`Campo desconocido "${expression.entity}.${expression.name ?? ''}".`, `Unknown field "${expression.entity}.${expression.name ?? ''}".`));
      }
    } else {
      const owners = [...scope.fieldsByEntity]
        .filter(([, fields]) => fields.has(expression.name!))
        .map(([entity]) => entity);
      if (owners.length === 0) {
        throw formulaError(tr(`Campo desconocido "[${expression.name}]"; usa [tabla.campo].`, `Unknown field "[${expression.name}]"; use [table.field].`));
      }
      if (owners.length > 1) {
        throw formulaError(
          tr(`Campo ambiguo "[${expression.name}]" (existe en ${owners.join(', ')}); usa [tabla.campo].`, `Ambiguous field "[${expression.name}]" (exists in ${owners.join(', ')}); use [table.field].`),
        );
      }
      expression.entity = owners[0];
    }
  } else if (expression.kind === 'measure_ref') {
    if (!scope.metricNames.has(expression.name!)) {
      throw formulaError(tr(`Métrica desconocida "{${expression.name}}".`, `Unknown metric "{${expression.name}}".`));
    }
    if (expression.name === scope.selfMetricName) {
      throw formulaError(tr('Una métrica no puede referirse a sí misma.', 'A metric cannot refer to itself.'));
    }
  } else if (expression.kind === 'parameter_ref') {
    if (!scope.parameterNames.has(expression.name!)) {
      throw formulaError(tr(`Parámetro desconocido "@${expression.name}".`, `Unknown parameter "@${expression.name}".`));
    }
  }
  expression.children?.forEach((child) => resolveReferences(child, scope));
}

export function parseFormula(text: string, scope: FormulaScope): Expression {
  const expression = parseSyntax(text);
  resolveReferences(expression, scope);
  return validateCanonicalExpression(expression);
}

function parseSyntax(text: string): Expression {
  if (!text.trim()) {
    throw formulaError(tr('Escribe una fórmula.', 'Enter a formula.'));
  }
  try {
    return new Parser(tokenize(text)).parse();
  } catch (error) {
    if (error instanceof Error && error.name === 'FormulaError') {throw error;}
    throw formulaError(error instanceof Error ? error.message : String(error));
  }
}


const BINARY_SYMBOLS: Readonly<Record<string, string>> = {
  add: '+',
  and: 'AND',
  concat: '||',
  div: '/',
  eq: '=',
  ge: '>=',
  gt: '>',
  le: '<=',
  lt: '<',
  mul: '*',
  ne: '<>',
  or: 'OR',
  sub: '-',
};

const EDITABLE_KINDS = new Set([
  'literal', 'field_ref', 'measure_ref', 'parameter_ref', 'unary', 'binary', 'conditional', 'func', 'agg',
]);

function render(node: Expression): string | null {
  if (!EDITABLE_KINDS.has(node.kind) || node.data_type === 'timestamp'
    || (node.op && node.kind !== 'unary' && node.kind !== 'binary')) {return null;}
  switch (node.kind) {
    case 'literal': {
      if (node.value === null || node.value === undefined) {return 'NULL';}
      if (typeof node.value === 'boolean') {return node.value ? 'TRUE' : 'FALSE';}
      if (typeof node.value === 'number') {return String(node.value);}
      return `'${String(node.value).replaceAll("'", "''")}'`;
    }
    case 'field_ref': {
      return node.entity ? `[${node.entity}.${node.name}]` : `[${node.name}]`;
    }
    case 'measure_ref': {
      return `{${node.name}}`;
    }
    case 'parameter_ref': {
      return `@${node.name}`;
    }
    case 'unary': {
      const child = node.children?.[0];
      if (!child) {return null;}
      const text = render(child);
      return text === null ? null : `(${node.op === 'not' ? 'NOT' : '-'} ${text})`;
    }
    case 'binary': {
      const [leftNode, rightNode] = node.children ?? [];
      if (!leftNode || !rightNode) {return null;}
      const left = render(leftNode);
      const right = render(rightNode);
      const symbol = BINARY_SYMBOLS[node.op ?? ''];
      return left === null || right === null || !symbol
        ? null
        : `(${left} ${symbol} ${right})`;
    }
    case 'conditional': {
      const parts = (node.children ?? []).map(render);
      return parts.length === 3 && parts.every((part) => part !== null)
        ? `IF(${parts[0]}, ${parts[1]}, ${parts[2]})`
        : null;
    }
    case 'func': {
      if (!node.name) {return null;}
      const parts = (node.children ?? []).map(render);
      return parts.every((part) => part !== null)
        ? `${node.name.toUpperCase()}(${parts.join(', ')})`
        : null;
    }
    case 'agg': {
      const args = node.children ?? [];
      if (args.length === 0 || args.length > 2 || !node.name) {return null;}
      const first = render(args[0]);
      if (first === null) {return null;}
      const head = node.name === 'count_distinct' ? 'COUNT' : node.name.toUpperCase();
      const distinct = node.distinct === true || node.name === 'count_distinct';
      let text = `${head}(${distinct ? `DISTINCT ${first}` : first})`;
      if (args.length === 2) {
        const filter = render(args[1]);
        if (filter === null) {return null;}
        text += ` FILTER (${filter})`;
      }
      return text;
    }
    default: {
      return null;
    }
  }
}

export function formulaText(expression: Expression): { editable: boolean; text: string } {
  const text = render(expression);
  return text === null
    ? { editable: false, text: tr('Expresión no compatible con el editor de fórmulas', 'Expression not supported by the formula editor') }
    : { editable: true, text };
}


const ROW_FORMULA_KINDS = new Set(['literal', 'field_ref', 'parameter_ref', 'unary', 'binary', 'conditional', 'func']);
const NON_DETERMINISTIC_FUNCS = new Set(['now', 'today']);

function assertRowExpression(node: Expression, entityName: string, selfFieldName?: string): void {
  if (!ROW_FORMULA_KINDS.has(node.kind)) {
    const what = node.kind === 'agg' ? tr(`la agregación ${String(node.name).toUpperCase()}`, `the aggregation ${String(node.name).toUpperCase()}`)
      : node.kind === 'measure_ref' ? tr(`la métrica {${node.name}}`, `the metric {${node.name}}`) : `"${node.kind}"`;
    throw formulaError(
      tr(`Una columna calculada se evalúa fila a fila y no admite ${what}; crea una métrica para agregar.`, `A calculated column is evaluated row by row and does not support ${what}; create a metric to aggregate.`),
    );
  }
  if (node.kind === 'func' && NON_DETERMINISTIC_FUNCS.has(node.name ?? '')) {
    throw formulaError(tr(`${String(node.name).toUpperCase()}() no es determinista y no se admite en columnas calculadas.`, `${String(node.name).toUpperCase()}() is not deterministic and is not supported in calculated columns.`));
  }
  if (node.kind === 'field_ref') {
    if (node.entity && node.entity !== entityName) {
      throw formulaError(
        tr(`Una columna calculada solo usa campos de su tabla "${entityName}"; [${node.entity}.${node.name}] es de otra tabla.`, `A calculated column only uses fields of its table "${entityName}"; [${node.entity}.${node.name}] belongs to another table.`),
      );
    }
    if (selfFieldName !== undefined && node.name === selfFieldName) {
      throw formulaError(tr('Una columna calculada no puede referirse a sí misma.', 'A calculated column cannot refer to itself.'));
    }
  }
  node.children?.forEach((child) => assertRowExpression(child, entityName, selfFieldName));
}

export function parseRowFormula(
  text: string,
  model: SemanticModel,
  entityName: string,
  selfFieldName?: string,
): Expression {
  const entity = model.entities.find((candidate) => candidate.name === entityName);
  if (!entity) {throw formulaError(tr(`Tabla desconocida "${entityName}".`, `Unknown table "${entityName}".`));}
  const expression = parseSyntax(text);
  assertRowExpression(expression, entityName, selfFieldName);
  resolveReferences(expression, {
    fieldsByEntity: new Map([[entityName, new Set(entity.fields.map((field) => field.name))]]),
    metricNames: new Set(),
    parameterNames: new Set(model.parameters.map((parameter) => parameter.name)),
  });
  return validateCanonicalExpression(expression);
}

export function isEditableRowFormula(expression: Expression, entityName: string): boolean {
  if (!formulaText(expression).editable) {return false;}
  try {
    assertRowExpression(expression, entityName);
    return true;
  } catch {
    return false;
  }
}

type TypeFamily = 'number' | 'text' | 'boolean' | 'temporal' | 'unknown';

interface RowType {
  family: TypeFamily;
  dataType: DataType;
}

const UNKNOWN_TYPE: RowType = { dataType: 'unknown', family: 'unknown' };
const BOOLEAN_TYPE: RowType = { dataType: 'boolean', family: 'boolean' };
const TEXT_TYPE: RowType = { dataType: 'string', family: 'text' };
const INTEGER_TYPE: RowType = { dataType: 'integer', family: 'number' };
const DECIMAL_TYPE: RowType = { dataType: 'decimal', family: 'number' };

const KNOWN_DATA_TYPES: Partial<Record<DataType, RowType>> = {
  boolean: BOOLEAN_TYPE,
  date: { dataType: 'date', family: 'temporal' },
  datetime: { dataType: 'datetime', family: 'temporal' },
  decimal: DECIMAL_TYPE,
  integer: INTEGER_TYPE,
  string: TEXT_TYPE,
  time: { dataType: 'time', family: 'temporal' },
};

function typeOfDataType(dataType: DataType | undefined): RowType {
  return (dataType && KNOWN_DATA_TYPES[dataType]) || UNKNOWN_TYPE;
}

function typeOfScalar(value: unknown): RowType {
  if (typeof value === 'boolean') {return BOOLEAN_TYPE;}
  if (typeof value === 'number') {return Number.isInteger(value) ? INTEGER_TYPE : DECIMAL_TYPE;}
  if (typeof value === 'string') {return TEXT_TYPE;}
  return UNKNOWN_TYPE;
}

const numericLike = (type: RowType): boolean => type.family === 'number' || type.family === 'boolean' || type.family === 'unknown';

function commonType(types: RowType[], nullLiteral: boolean[]): RowType {
  const known = types.filter((_, index) => !nullLiteral[index]);
  if (known.length === 0) {return UNKNOWN_TYPE;}
  return known.every((type) => type.dataType === known[0]!.dataType) ? known[0]! : UNKNOWN_TYPE;
}

const isNullLiteral = (node: Expression): boolean => node.kind === 'literal' && (node.value ?? null) === null;

const TEXT_RESULT_FUNCS = new Set(['lower', 'upper', 'trim', 'to_string', 'substring', 'split', 'regexp_extract', 'regexp_replace']);
const NUMERIC_ARG_FUNCS = new Set(['abs', 'floor', 'ceil', 'round']);
const DATE_PART_FUNCS = new Set(['year', 'month', 'day', 'quarter']);

function inferRowFormulaType(expression: Expression, model: SemanticModel, entityName: string, fieldTypes?: ReadonlyMap<string, Field>): DataType {
  const fields = fieldTypes ?? new Map(
    (model.entities.find((entity) => entity.name === entityName)?.fields ?? []).map((field) => [field.name, field]),
  );
  const parameters = new Map(model.parameters.map((parameter) => [parameter.name, parameter]));
  const mismatch = (what: string, left: RowType, right?: RowType): never => {
    throw formulaError(
      tr(`Tipos incompatibles en ${what}: ${left.dataType}${right ? ` y ${right.dataType}` : ''}.`, `Incompatible types in ${what}: ${left.dataType}${right ? ` and ${right.dataType}` : ''}.`),
    );
  };

  const infer = (node: Expression): RowType => {
    const children = node.children ?? [];
    switch (node.kind) {
      case 'literal': {
        return typeOfScalar(node.value);
      }
      case 'field_ref': {
        return typeOfDataType(fields.get(node.name ?? '')?.data_type);
      }
      case 'parameter_ref': {
        const parameter = parameters.get(node.name ?? '');
        const declared = typeOfDataType(parameter?.data_type);
        return declared.family === 'unknown' ? typeOfScalar(parameter?.default_value) : declared;
      }
      case 'unary': {
        const operand = infer(children[0]!);
        if (node.op === 'not') {return BOOLEAN_TYPE;}
        if (!numericLike(operand)) {mismatch(tr('el signo negativo', 'the negative sign'), operand);}
        return operand.family === 'number' ? operand : operand.family === 'boolean' ? INTEGER_TYPE : UNKNOWN_TYPE;
      }
      case 'binary': {
        return inferBinary(node.op ?? '', infer(children[0]!), infer(children[1]!));
      }
      case 'conditional': {
        infer(children[0]!);
        return commonType([infer(children[1]!), infer(children[2]!)], [isNullLiteral(children[1]!), isNullLiteral(children[2]!)]);
      }
      case 'func': {
        return inferFunc(node.name ?? '', children.map(infer), children);
      }
      default: {
        return UNKNOWN_TYPE;
      }
    }
  };

  const inferBinary = (op: string, left: RowType, right: RowType): RowType => {
    const symbol = BINARY_SYMBOLS[op] ?? op;
    if (op === 'and' || op === 'or' || op === 'eq' || op === 'ne') {return BOOLEAN_TYPE;}
    if (op === 'concat') {return TEXT_TYPE;}
    if (op === 'lt' || op === 'le' || op === 'gt' || op === 'ge') {
      const families = new Set([left.family, right.family]);
      families.delete('unknown');
      if (families.has('boolean')) {families.delete('boolean'); families.add('number');}
      if (families.size > 1) {mismatch(`"${symbol}"`, left, right);}
      return BOOLEAN_TYPE;
    }
    if (left.family === 'temporal' || right.family === 'temporal') {mismatch(`"${symbol}"`, left, right);}
    if (op === 'add') {
      if (left.family === 'text' || right.family === 'text') {
        if (left.family === right.family) {return TEXT_TYPE;}
        if (left.family === 'unknown' || right.family === 'unknown') {return UNKNOWN_TYPE;}
        mismatch('"+"', left, right);
      }
    }
    if (op === 'mul' && left.family === 'text') {
      if (right.dataType === 'integer' || right.family === 'unknown') {return TEXT_TYPE;}
      mismatch('"*"', left, right);
    }
    if (!numericLike(left) || !numericLike(right)) {mismatch(`"${symbol}"`, left, right);}
    if (left.family === 'unknown' || right.family === 'unknown') {return UNKNOWN_TYPE;}
    const integral = (type: RowType) => type.dataType === 'integer' || type.family === 'boolean';
    return op !== 'div' && integral(left) && integral(right) ? INTEGER_TYPE : DECIMAL_TYPE;
  };

  const inferFunc = (name: string, args: RowType[], nodes: Expression[]): RowType => {
    const first = args[0] ?? UNKNOWN_TYPE;
    if (NUMERIC_ARG_FUNCS.has(name)) {
      if (!numericLike(first)) {mismatch(`${name.toUpperCase()}()`, first);}
      if (first.family === 'unknown') {return UNKNOWN_TYPE;}
      if (name === 'floor' || name === 'ceil' || (name === 'round' && args.length < 2)) {return INTEGER_TYPE;}
      return first.family === 'boolean' ? INTEGER_TYPE : first;
    }
    if (DATE_PART_FUNCS.has(name) || name === 'date_diff') {
      if (first.family === 'number' || first.family === 'boolean') {mismatch(`${name.toUpperCase()}()`, first);}
      return INTEGER_TYPE;
    }
    if (name === 'length') {
      if (first.family === 'number' || first.family === 'boolean') {mismatch('LENGTH()', first);}
      return INTEGER_TYPE;
    }
    if (name === 'date_add') {
      if (first.family === 'number' || first.family === 'boolean') {mismatch('DATE_ADD()', first);}
      return first.family === 'temporal' ? first : UNKNOWN_TYPE;
    }
    if (name === 'date_trunc' || name === 'parse_date' || name === 'parse_datetime') {
      if (first.family === 'number' || first.family === 'boolean') {mismatch(`${name.toUpperCase()}()`, first);}
      return { dataType: name === 'parse_datetime' ? 'datetime' : 'date', family: 'temporal' };
    }
    if (TEXT_RESULT_FUNCS.has(name)) {return TEXT_TYPE;}
    if (name === 'is_blank' || name === 'contains') {return BOOLEAN_TYPE;}
    if (name === 'coalesce') {return commonType(args, nodes.map(isNullLiteral));}
    return UNKNOWN_TYPE;
  };

  return infer(expression).dataType;
}

export function retypeCalculatedColumns(model: SemanticModel, entity: Entity, name: string, expression: Expression): Entity {
  const fields = new Map(entity.fields.map((field) => [field.name, field]));
  fields.set(name, { ...fields.get(name), expression, name });
  const dependencies = new Map<string, Set<string>>();
  const dependents = new Map<string, Set<string>>();
  for (const field of fields.values()) {
    if (!field.expression) {continue;}
    const refs = new Set<string>();
    const walk = (node: Expression): void => {
      const ref = node.kind === 'field_ref' && (!node.entity || node.entity === entity.name) ? node.name
        : node.kind === 'lookup_map' ? node.name : node.kind === 'set_membership' ? node.entity : undefined;
      if (ref && fields.get(ref)?.expression) {refs.add(ref);}
      node.children?.forEach(walk);
    };
    walk(field.expression);
    dependencies.set(field.name, refs);
    for (const ref of refs) {
      const consumers = dependents.get(ref) ?? new Set<string>();
      consumers.add(field.name);
      dependents.set(ref, consumers);
    }
  }
  const affected = new Set([name]);
  for (const current of affected) {
    for (const dependent of dependents.get(current) ?? []) {affected.add(dependent);}
  }
  const pending = new Map([...affected].map((current) => [current,
    [...dependencies.get(current) ?? []].filter((ref) => affected.has(ref)).length]));
  const ready = [...affected].filter((current) => pending.get(current) === 0);
  for (const current of ready) {
    const field = fields.get(current)!;
    if (!field.expression || !isEditableRowFormula(field.expression, entity.name)) {
      throw formulaError(tr(`No se puede recalcular el tipo de la columna dependiente "${entity.name}.${current}": expresión importada fuera del subconjunto fila a fila.`, `The type of the dependent column "${entity.name}.${current}" cannot be recalculated: imported expression outside the row-by-row subset.`));
    }
    try {
      const dataType = inferRowFormulaType(field.expression, model, entity.name, fields);
      fields.set(current, { ...field, data_type: dataType });
    } catch (error) {
      throw formulaError(tr(`Columna dependiente "${entity.name}.${current}": ${error instanceof Error ? error.message : String(error)}`, `Dependent column "${entity.name}.${current}": ${error instanceof Error ? error.message : String(error)}`));
    }
    for (const dependent of dependents.get(current) ?? []) {
      if (!affected.has(dependent)) {continue;}
      const count = pending.get(dependent)! - 1;
      pending.set(dependent, count);
      if (count === 0) {ready.push(dependent);}
    }
  }
  if (ready.length !== affected.size) {
    const candidate = { ...model, entities: model.entities.map((owner) => owner.name === entity.name ? { ...entity, fields: [...fields.values()] } : owner) };
    throw formulaError(findCalculatedFieldCycle(candidate, new Set([fieldNode(entity.name, name)])) ?? tr('ciclo de columnas calculadas', 'calculated column cycle'));
  }
  for (const owner of model.entities) {
    if (owner.name === entity.name) {continue;}
    for (const field of owner.fields) {
      const referencesAffected = (node: Expression): boolean => (node.kind === 'field_ref'
        && node.entity === entity.name && Boolean(node.name && affected.has(node.name)))
        || Boolean(node.children?.some(referencesAffected));
      if (field.expression && referencesAffected(field.expression)) {
        throw formulaError(tr(`No se puede recalcular el tipo de la columna dependiente "${owner.name}.${field.name}": expresión importada que referencia otra tabla.`, `The type of the dependent column "${owner.name}.${field.name}" cannot be recalculated: imported expression that references another table.`));
      }
    }
  }
  for (const metric of model.metrics) {
    const check = (node: Expression): boolean => {
      const referencesAffected = node.kind === 'field_ref' && Boolean(node.name && affected.has(node.name))
        && (node.entity ?? metric.entity ?? entity.name) === entity.name;
      const childrenAffected = (node.children ?? []).map(check).some(Boolean);
      if (node.kind === 'agg' && childrenAffected && NUMERIC_AGG_FUNCS.has(node.name ?? '')) {
        const input = node.children?.[0];
        if (input && isEditableRowFormula(input, entity.name)) {
          const dataType = inferRowFormulaType(input, model, entity.name, fields);
          if (!numericLike(typeOfDataType(dataType))) {
            throw formulaError(tr(`Métrica dependiente "${metric.name}": ${node.name?.toUpperCase()}() requiere una entrada numérica, recibió ${dataType}.`, `Dependent metric "${metric.name}": ${node.name?.toUpperCase()}() requires a numeric input, received ${dataType}.`));
          }
        }
      }
      return referencesAffected || childrenAffected;
    };
    check(metric.expression);
  }
  return { ...entity, fields: [...fields.values()] };
}


function referencedMeasures(expression: Expression): string[] {
  const names: string[] = [];
  if (expression.kind === 'measure_ref' && expression.name) {names.push(expression.name);}
  for (const child of expression.children ?? []) {
    names.push(...referencedMeasures(child));
  }
  return names;
}

function findMetricCycle(metrics: Metric[]): string | null {
  const dependencies = new Map(metrics.map((metric) => [metric.name, referencedMeasures(metric.expression)]));
  const state = new Map<string, 'done' | 'visiting'>();
  const stack: string[] = [];
  const visit = (name: string): string | null => {
    const status = state.get(name);
    if (status === 'done') {return null;}
    if (status === 'visiting') {
      return tr(`ciclo de métricas: ${[...stack.slice(stack.indexOf(name)), name].join(' → ')}`, `metric cycle: ${[...stack.slice(stack.indexOf(name)), name].join(' → ')}`);
    }
    state.set(name, 'visiting');
    stack.push(name);
    for (const dependency of dependencies.get(name) ?? []) {
      const cycle = visit(dependency);
      if (cycle) {return cycle;}
    }
    stack.pop();
    state.set(name, 'done');
    return null;
  };
  for (const metric of metrics) {
    const cycle = visit(metric.name);
    if (cycle) {return cycle;}
  }
  return null;
}

export function preflightModelOperations(model: SemanticModel, ops: Operation[]): string | null {
  try {
    const next = materialize(model, ops);
    return findMetricCycle(next.metrics) ?? findCalculatedFieldCycle(next, touchedReferenceNodes(model, next, ops));
  } catch (error) {
    return error instanceof Error ? error.message : String(error);
  }
}

function touchedReferenceNodes(before: SemanticModel, after: SemanticModel, ops: Operation[]): Set<string> {
  const touched = new Set<string>();
  for (const op of ops) {
    if (op.target === 'metric') {touched.add(metricNode(op.name));}
    if (op.target !== 'entity') {continue;}
    const previous = new Map(
      (before.entities.find((entity) => entity.name === op.name)?.fields ?? [])
        .map((field) => [field.name, JSON.stringify(field.expression ?? null)]),
    );
    for (const field of after.entities.find((entity) => entity.name === op.name)?.fields ?? []) {
      if (field.expression && previous.get(field.name) !== JSON.stringify(field.expression)) {
        touched.add(fieldNode(op.name, field.name));
      }
    }
  }
  return touched;
}

const fieldNode = (entity: string, name: string): string => `field:${entity}.${name}`;
const metricNode = (name: string): string => `metric:${name}`;

function findCalculatedFieldCycle(model: SemanticModel, touched: ReadonlySet<string>): string | null {
  if (touched.size === 0) {return null;}
  const calculated = new Map<string, Expression>();
  const owners = new Map<string, string[]>();
  for (const entity of model.entities) {
    for (const field of entity.fields) {
      owners.set(field.name, [...(owners.get(field.name) ?? []), entity.name]);
      if (field.expression) {calculated.set(fieldNode(entity.name, field.name), field.expression);}
    }
  }
  const metrics = new Map(model.metrics.map((metric) => [metric.name, metric]));
  const resolveField = (name: string, entity: string | undefined, context: string | undefined): string | null => {
    const candidates = owners.get(name) ?? [];
    const owner = entity ?? (context && candidates.includes(context) ? context : candidates.length === 1 ? candidates[0] : undefined);
    const node = owner ? fieldNode(owner, name) : null;
    return node && calculated.has(node) ? node : null;
  };
  const dependencies = (node: string): string[] => {
    const isMetric = node.startsWith('metric:');
    const metric = isMetric ? metrics.get(node.slice('metric:'.length)) : undefined;
    const expression = isMetric ? metric?.expression : calculated.get(node);
    if (!expression) {return [];}
    const context = isMetric ? metric?.entity : node.slice('field:'.length).split('.')[0];
    const found: string[] = [];
    const walk = (current: Expression): void => {
      if (current.kind === 'measure_ref' && current.name && metrics.has(current.name)) {
        found.push(metricNode(current.name));
      }
      const fieldName = current.kind === 'field_ref' || current.kind === 'lookup_map' ? current.name
        : current.kind === 'set_membership' ? current.entity : undefined;
      const entity = current.kind === 'field_ref' ? current.entity : undefined;
      const resolved = fieldName ? resolveField(fieldName, entity, context) : null;
      if (resolved) {found.push(resolved);}
      current.children?.forEach(walk);
    };
    walk(expression);
    return found;
  };
  const label = (node: string): string => node.slice(node.indexOf(':') + 1);
  for (const start of touched) {
    const path: string[] = [start];
    const seen = new Set<string>([start]);
    const search = (node: string): string[] | null => {
      for (const next of dependencies(node)) {
        if (next === start) {return [...path, start];}
        if (seen.has(next)) {continue;}
        seen.add(next);
        path.push(next);
        const cycle = search(next);
        if (cycle) {return cycle;}
        path.pop();
      }
      return null;
    };
    const cycle = search(start);
    if (cycle) {return tr(`ciclo de columnas calculadas: ${cycle.map(label).join(' → ')}`, `calculated column cycle: ${cycle.map(label).join(' → ')}`);}
  }
  return null;
}

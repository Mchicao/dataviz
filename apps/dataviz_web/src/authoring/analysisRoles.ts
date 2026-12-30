export const ANALYSIS_PBIR_TYPES: Readonly<Record<string, string>> = {
  decomposition_tree: 'decompositionTreeVisual',
  key_influencers: 'keyDriversVisual',
  qna: 'qnaVisual',
};

const MAX_EXPLAIN_BY = 3;

const EXPLAINER_SOURCES = /^(?:category|series|row|column)(?:_(\d+))?$/;

export function isAnalysisKind(kind: string): boolean {
  return Object.hasOwn(ANALYSIS_PBIR_TYPES, kind);
}

export function analysisKindForPbirType(pbirType: unknown): string | undefined {
  return Object.keys(ANALYSIS_PBIR_TYPES).find((kind) => ANALYSIS_PBIR_TYPES[kind] === pbirType);
}

function explainRole(index: number): string {
  return index === 0 ? 'category' : `category_${index + 1}`;
}

function explainers(roles: Readonly<Record<string, string>>): string[] {
  const ranked = Object.entries(roles).flatMap(([role, ref]) => {
    const match = EXPLAINER_SOURCES.exec(role);
    if (!match || !ref.startsWith('field:')) {return [];}
    const family = role.startsWith('category') ? 0 : 1;
    return [{ family, order: match[1] ? Number(match[1]) : 1, ref }];
  });
  ranked.sort((left, right) => left.family - right.family || left.order - right.order);
  return ranked.map((item) => item.ref);
}

export function normalizeAnalysisRoles(
  kind: string,
  roles: Readonly<Record<string, string>>,
  categoricalFields: readonly string[] = [],
): Record<string, string> {
  if (!isAnalysisKind(kind)) {return { ...roles };}
  if (kind === 'qna') {return {};}
  let factors = explainers(roles);
  const current = roles.value;
  const categoricalTarget = current?.startsWith('field:')
    && (categoricalFields.length === 0 || categoricalFields.includes(current));
  const target = kind === 'key_influencers'
    ? categoricalTarget
      ? current
      : categoricalFields.find((ref) => !factors.includes(ref)) ?? factors.at(-1) ?? categoricalFields[0]
    : current;
  factors = [...new Set(factors.filter((ref) => ref !== target))];
  if (factors.length === 0) {
    const fallback = categoricalFields.find((ref) => ref !== target);
    if (fallback) {factors.push(fallback);}
  }
  const normalized: Record<string, string> = target ? { value: target } : {};
  factors.slice(0, MAX_EXPLAIN_BY).forEach((ref, index) => {normalized[explainRole(index)] = ref;});
  return normalized;
}

function levelRoles(kind: string, roles: Readonly<Record<string, string>>, fields: readonly string[]): Record<string, string> {
  const second = kind === 'sankey' ? 'column' : 'row_2';
  const first = roles.row ?? roles.category ?? fields[0];
  const next = roles[second] ?? roles.column ?? roles.series ?? fields.find((ref) => ref !== first);
  return {
    ...(first ? { row: first } : {}),
    ...(next ? { [second]: next } : {}),
    ...(roles.value ? { value: roles.value } : {}),
  };
}

function pointRoles(
  kind: string, roles: Readonly<Record<string, string>>, fields: readonly string[], numericRefs: readonly string[],
): Record<string, string> {
  const numbers = numericRefs.filter((ref) => ref.startsWith('field:'));
  const x = roles.x_axis && numericRefs.includes(roles.x_axis) ? roles.x_axis : numbers[0] ?? numericRefs[0];
  const y = roles.y_axis && numericRefs.includes(roles.y_axis) ? roles.y_axis : numbers.find((ref) => ref !== x) ?? numericRefs.find((ref) => ref !== x);
  const group = roles.series ?? roles.category ?? fields[0];
  return {
    ...(x ? { x_axis: x } : {}),
    ...(y ? { y_axis: y } : {}),
    ...(kind === 'polygon' && group ? { series: group } : {}),
  };
}

const BAR_KINDS = new Set(['bar', 'stacked_bar', 'percent_stacked_bar']);

function uprightRoles(roles: Readonly<Record<string, string>>, numericRefs: readonly string[]): Record<string, string> {
  const nameOf = (ref: string) => ref.slice(ref.indexOf(':') + 1);
  const numbers = new Set(numericRefs.map(nameOf));
  const isNumeric = (ref: string) => ref.startsWith('measure:') || numbers.has(nameOf(ref));
  const { category, x_axis: across = category, y_axis: down, ...rest } = roles;
  return across && down && !rest.value && isNumeric(across) && !isNumeric(down) ? { ...rest, category: down, value: across } : { ...roles };
}

export function rolesForKindChange(
  fromKind: string,
  toKind: string,
  rawRoles: Readonly<Record<string, string>>,
  categoricalFields: readonly string[] = [],
  numericRefs: readonly string[] = [],
): Record<string, string> {
  const roles = Object.fromEntries(Object.entries(rawRoles).filter(([, ref]) => !/^field:__inline_\d+$/.test(ref)));
  if (BAR_KINDS.has(fromKind) && !BAR_KINDS.has(toKind)) {
    return rolesForKindChange('column', toKind, uprightRoles(roles, numericRefs), categoricalFields, numericRefs);
  }
  if (isAnalysisKind(toKind)) {return normalizeAnalysisRoles(toKind, roles, categoricalFields);}
  if (toKind === 'shape') {return {};}
  if (fromKind === 'shape') {
    return rolesForKindChange('bar', toKind, {
      ...(categoricalFields[0] ? { category: categoricalFields[0] } : {}),
      ...(numericRefs[0] ? { value: numericRefs[0] } : {}),
    }, categoricalFields, numericRefs);
  }
  if (toKind === 'sankey' || toKind === 'sunburst') {return levelRoles(toKind, roles, categoricalFields);}
  if (toKind === 'density' || toKind === 'polygon') {return pointRoles(toKind, roles, categoricalFields, numericRefs);}
  if (!isAnalysisKind(fromKind)) {return { ...roles };}
  const next = Object.fromEntries(Object.entries(roles).filter(([role]) => !/^category_\d+$/.test(role)));
  if (next.value === undefined || next.value.startsWith('measure:') || numericRefs.includes(next.value)) {return next;}
  const replacement = numericRefs[0];
  if (replacement) {next.value = replacement;} else {delete next.value;}
  return next;
}

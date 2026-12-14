export const ANALYSIS_PBIR_TYPES: Readonly<Record<string, string>> = {
  decomposition_tree: 'decompositionTreeVisual',
  key_influencers: 'keyDriversVisual',
  qna: 'qnaVisual',
};

export const MAX_EXPLAIN_BY = 3;

const EXPLAINER_SOURCES = /^(?:category|series|row|column)(?:_(\d+))?$/;

export function isAnalysisKind(kind: string): boolean {
  return Object.hasOwn(ANALYSIS_PBIR_TYPES, kind);
}

export function analysisKindForPbirType(pbirType: unknown): string | undefined {
  return Object.keys(ANALYSIS_PBIR_TYPES).find((kind) => ANALYSIS_PBIR_TYPES[kind] === pbirType);
}

export function explainRole(index: number): string {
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

export function rolesForKindChange(
  fromKind: string,
  toKind: string,
  roles: Readonly<Record<string, string>>,
  categoricalFields: readonly string[] = [],
  numericRefs: readonly string[] = [],
): Record<string, string> {
  if (isAnalysisKind(toKind)) {return normalizeAnalysisRoles(toKind, roles, categoricalFields);}
  if (!isAnalysisKind(fromKind)) {return { ...roles };}
  const next = Object.fromEntries(Object.entries(roles).filter(([role]) => !/^category_\d+$/.test(role)));
  if (next.value === undefined || next.value.startsWith('measure:') || numericRefs.includes(next.value)) {return next;}
  const replacement = numericRefs[0];
  if (replacement) {next.value = replacement;} else {delete next.value;}
  return next;
}

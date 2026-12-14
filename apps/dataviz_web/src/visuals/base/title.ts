
const QUALIFIED_EXPR = /\[([^\][]+)\]\.\[([^\][]+)\]/g;
const FIELD_EXPR = /\[([^\][]+)\]/g;

const ANGLE_WRAPPED = /^<(.*)>$/s;
const TECHNICAL_TITLE_ONLY = /^\s*<\s*\[[^\]]+\]\.\[[^\]]+\]\s*>\s*$/s;
const BARE_FIELD = /^(none|yr|mn|wk|dy|sum|avg|min|max|attr|count|cntd):(.+):(nk|ok|qk)$/i;

function lastMeaningfulSegment(title: string): string {
  const parts = title.split('::').map((part) => part.trim()).filter(Boolean);
  const meaningful = [...parts].reverse().find((part) => !/^\d+$/.test(part));
  return meaningful ?? title;
}

function fieldNameFromSegments(segments: string): string {
  const parts = segments.split(':').map((part) => part.trim()).filter(Boolean);
  if (parts.length >= 3) {return parts.slice(1, -1).join(':');}
  return parts.length === 2 ? parts[1] : parts[0] ?? '';
}

export function displayTitle(raw: string, fallbackName = ''): string {
  const rawText = String(raw ?? '').trim();
  const source = fallbackName.includes('::') && TECHNICAL_TITLE_ONLY.test(rawText)
    ? lastMeaningfulSegment(fallbackName)
    : rawText;
  const base = lastMeaningfulSegment(source);
  if (!base) {return '';}

  const unwrapped = base.replace(ANGLE_WRAPPED, (_, inner: string) => inner.trim());
  const bareField = unwrapped.match(BARE_FIELD);
  if (bareField) {return bareField[2].trim();}
  const resolved = unwrapped.replace(
    QUALIFIED_EXPR,
    (_match, _source: string, segments: string) => 
      fieldNameFromSegments(segments)
    ,
  );

  const cleaned = resolved
    .replace(FIELD_EXPR, (_match, segments: string) => fieldNameFromSegments(segments))
    .replaceAll(/[<>]/g, ' ')
    .replaceAll(/\s+/g, ' ')
    .replaceAll(/^[\s>+,;/|-]+|[\s<+,;/|-]+$/g, '')
    .trim();
  return cleaned || base;
}

const ROLE_LABELS: Readonly<Record<string, string>> = {
  filter_target: 'Filter',
  x_axis: 'Category',
  x_axis_2: 'Breakdown',
  y_axis: 'Value',
  y_axis_2: 'Series',
  y_axis_3: 'Detail',
};

export function friendlyRoleName(roleName: string): string {
  const mapped = ROLE_LABELS[roleName];
  if (mapped) {return mapped;}
  return roleName
    .replaceAll(/[_-]+/g, ' ')
    .replaceAll(/\s+/g, ' ')
    .trim()
    .replaceAll(/\b\w/g, (ch) => ch.toUpperCase());
}

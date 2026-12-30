import type { RenderPlan, VisualSpec } from '../../runtime/types';
import { CARD_VALUE_ROLES } from './data';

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

const POWER_BI_TYPE = /^(?:[a-z][A-Za-z]*(?:Card|Chart|Ex|Map|Slicer|Table|Visual)|card|funnel|gauge|kpi|map|matrix|slicer|treemap)$/;

export const DECORATION_TYPES = new Set(['actionButton', 'basicShape', 'image', 'shape', 'textbox', 'visualGroup']);
const TYPE_SUFFIX = /_?(?:PBI_CV_)?(?:[0-9A-F]{8}(?:_?[0-9A-F]{4}){3}_?[0-9A-F]{12}|\d{10,})$/;

export function visualTypeName(title: string): string {
  const name = title.replace(TYPE_SUFFIX, '');
  return name === title ? title : name.charAt(0).toUpperCase() + name.slice(1);
}

export function fieldLabel(ref: string): string {
  return ref.slice(ref.indexOf(':') + 1).replace(/^[^.]{2,}\.(?=\S)/, '');
}

export function labelOf(spec: { role_labels?: Readonly<Record<string, string>> }, ref: string): string {
  return spec.role_labels?.[ref] ?? fieldLabel(ref);
}

function readableType(title: string): string {
  const words = visualTypeName(title).replace(/(?:Visual|Ex)$/, '').replaceAll(/([a-z])([A-Z])/g, (_match, end: string, start: string) => `${end} ${start.toLowerCase()}`);
  return words.charAt(0).toUpperCase() + words.slice(1);
}

export function undrawnDecoration(spec: VisualSpec): 'label' | 'unnamed' | undefined {
  if (spec.kind !== 'custom_visual' || spec.query || spec.custom_spec || Object.keys(spec.data_roles ?? {}).length > 0) {return undefined;}
  const title = spec.title ?? '';
  if (!title || DECORATION_TYPES.has(title)) {return 'unnamed';}
  return visualTypeName(title) === title ? 'label' : undefined;
}

export function importedVisualTitle(
  spec: VisualSpec,
  origin: NonNullable<RenderPlan['metadata']>['origin'],
): string | undefined {
  const title = spec.title;
  if (origin !== 'power_bi' || spec.kind === 'text_box' || spec.kind === 'custom_visual' || !title
    || !(POWER_BI_TYPE.test(title) || TYPE_SUFFIX.test(title))) {
    return title;
  }
  const roles = spec.data_roles ?? {};
  if (spec.kind === 'card' || spec.kind === 'kpi') {
    const primary = CARD_VALUE_ROLES.map((role) => roles[role]).find(Boolean) ?? Object.values(roles)[0];
    return primary ? labelOf(spec, primary) : readableType(title);
  }
  const refs = [...new Set(Object.entries(roles)
    .filter(([role]) => !/^tooltip(?:_\d+)?$/.test(role))
    .map(([, ref]) => ref))];
  const measures = refs.filter((ref) => ref.startsWith('measure:'));
  const fields = refs.filter((ref) => ref.startsWith('field:'));
  return [...measures.slice(0, 2), ...fields.slice(0, measures.length ? 1 : 2)]
    .map((ref) => labelOf(spec, ref))
    .join(' · ') || readableType(title);
}

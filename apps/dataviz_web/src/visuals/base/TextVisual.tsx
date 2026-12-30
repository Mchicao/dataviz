import React from 'react';
import type { InterpretedRole, InterpretedVisual, TextParagraph, TextRun } from '../../runtime/types';
import type { VisualProps } from './types';
import { FittedText } from './FittedText';
import { useMeasuredSize } from './measuredSize';
import { columnForRef, formatScalar, roleFormat, scalarForRef } from './data';
import { isOpaqueHex } from './surfaceContrast';

const LINE = 1.15;
const MAX_FONT = 16;
const MIN_FONT = 9;
const MEASURE_PREFIX = 'measure:';

function isMeasureRef(ref: string | undefined): ref is string {
  return typeof ref === 'string' && ref.startsWith(MEASURE_PREFIX) && ref.length > MEASURE_PREFIX.length;
}

export function textFontSize(text: string, width: number, height: number): number {
  for (let font = MAX_FONT; font > MIN_FONT; font -= 1) {
    const perLine = Math.max(1, Math.floor((width - 12) / (font * 0.52)));
    const lines = text.split('\n').reduce((total, line) => total + Math.max(1, Math.ceil(line.length / perLine)), 0);
    if (lines * font * LINE <= height) {return font;}
  }
  return MIN_FONT;
}

const LINK = /((?:https?:\/\/|www\.)[^\s<>"']*[^\s<>"'.,;:!?)\]])/i;

function withLinks(text: string): React.ReactNode {
  return text.split(LINK).map((part, index) => (index % 2
    ? <a href={/^www/i.test(part) ? `https://${part}` : part} key={index} rel="noopener noreferrer" target="_blank">{part}</a>
    : part));
}

const DEFAULT_SIZE = 10;

function withRuns(paragraphs: readonly TextParagraph[]): React.ReactNode {
  const lead = paragraphs.flatMap(({ runs }) => runs).find(({ text }) => text.trim() !== '');
  return paragraphs.map(({ align, runs }, line) => (
    <span key={line} style={{ display: 'block', minHeight: '1em', textAlign: align }}>
      {runs.map((run, index) => {
        const { color, font_size_pt: size = DEFAULT_SIZE } = run;
        return (
          <span key={index} style={{
            color: color === lead?.color ? undefined : isOpaqueHex(color) ? color : 'var(--dv-ink, #172536)',
            fontFamily: run.font_family && `"${run.font_family}", "Segoe UI", sans-serif`,
            fontSize: lead?.font_size_pt ? size === lead.font_size_pt ? undefined : `${size / lead.font_size_pt}em` : run.font_size_pt && `${size}pt`,
            fontStyle: run.italic ? 'italic' : 'normal',
            fontWeight: run.bold ? 700 : 400,
            textDecoration: run.underline ? 'underline' : undefined,
          }}>{run.measure_ref === undefined ? withLinks(run.text) : run.text}</span>
        );
      })}
    </span>
  ));
}

function resolveParagraphs(
  visual: InterpretedVisual,
  source: readonly TextParagraph[] | undefined,
  slots: readonly TextRun[],
  roles: readonly InterpretedRole[],
): readonly TextParagraph[] | undefined {
  if (!source || !slots.length || slots.length > 8 || roles.length !== slots.length) {return source;}
  const pending = new Set(slots.map((slot) => slot.measure_ref));
  if (pending.size !== slots.length || slots.some((slot) => slot.text !== '…')) {return source;}
  const formatted = new Map<string, string>();
  for (const { ref, data } of roles) {
    if (!isMeasureRef(ref) || !pending.delete(ref) || data === undefined) {return source;}
    if (Array.isArray(data) && data.length !== 1) {return source;}
    const row = Array.isArray(data) ? data[0] : undefined;
    if (row && typeof row === 'object' && !Object.hasOwn(row, ref)) {return source;}
    const scalar = row && typeof row === 'object' ? row[ref] : columnForRef(ref, data)[0];
    if (scalar === null || scalar === undefined || scalar === '' || (typeof scalar === 'number' && !Number.isFinite(scalar))) {continue;}
    const format = slots.length === 1 ? roleFormat(visual, ref) : visual.role_formats?.[ref];
    formatted.set(ref, formatScalar(scalar, ref, format));
  }
  if (formatted.size === 0) {return source;}
  return source.map((paragraph) => ({
    ...paragraph,
    runs: paragraph.runs.map((run) => {
      const text = run.measure_ref === undefined ? undefined : formatted.get(run.measure_ref);
      return text === undefined ? run : { ...run, text };
    }),
  }));
}

export const TextVisual: React.FC<VisualProps> = ({ visual }) => {
  const { ref: frame, width, height, measured } = useMeasuredSize();
  const source = visual.look?.paragraphs;
  const slots = source?.flatMap(({ runs }) => runs.filter((run) => run.measure_ref !== undefined)) ?? [];
  const roles = Object.values(visual.roles);
  const paragraphs = resolveParagraphs(visual, source, slots, roles);
  const values = slots.length ? [] : roles
    .filter((role) => role.data !== undefined)
    .map((role) => ({ ref: role.ref, value: scalarForRef(role.ref, role.data) }))
    .filter(({ value }) => value !== null && value !== undefined && String(value).trim() !== '' && !visual.title.includes(String(value)))
    .map(({ ref, value }) => (typeof value === 'number' ? formatScalar(value, ref, roleFormat(visual, ref) ?? undefined) : String(value)));
  const covers = slots.length === 0 && values.length === 0 && visual.title.trim().replace(LINK, '') === '' && visual.title.trim() !== '';
  const title = paragraphs?.map(({ runs }) => runs.map((run) => run.text).join('')).join('\n') ?? visual.title;
  const fontSize = measured ? textFontSize([title, ...values].join('\n'), width, height) : MAX_FONT;
  return (
    <section className="dv-text-box" data-link-only={covers || undefined} ref={frame} role="note" style={{
      containIntrinsicHeight: 120, containerType: 'size', height: '100%', overflow: 'auto', overflowWrap: 'anywhere', whiteSpace: 'pre-wrap',
    }}>
      <div style={{ fontSize, lineHeight: LINE }}>
        <FittedText content={[fontSize, title, ...values].join('\n')}>
          {paragraphs ? withRuns(paragraphs) : withLinks(visual.title)}
          {values.length > 0 && <strong style={{ display: 'block', marginTop: 4 }}>{[...new Set(values)].join(', ')}</strong>}
        </FittedText>
      </div>
    </section>
  );
};

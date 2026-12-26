import React from 'react';
import type { VisualProps } from './types';
import { useMeasuredSize } from './measuredSize';
import { formatScalar, roleFormat, scalarForRef } from './data';

const LINE = 1.15;
const MAX_FONT = 16;
const MIN_FONT = 9;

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

export const TextVisual: React.FC<VisualProps> = ({ visual }) => {
  const { ref: frame, width, height, measured } = useMeasuredSize();
  const values = Object.values(visual.roles)
    .filter((role) => role.data !== undefined)
    .map((role) => ({ ref: role.ref, value: scalarForRef(role.ref, role.data) }))
    .filter(({ value }) => value !== null && value !== undefined && String(value).trim() !== '' && !visual.title.includes(String(value)))
    .map(({ ref, value }) => (typeof value === 'number' ? formatScalar(value, ref, roleFormat(visual, ref) ?? undefined) : String(value)));
  const covers = values.length === 0 && visual.title.trim().replace(LINK, '') === '' && visual.title.trim() !== '';
  return (
    <section className="dv-text-box" data-link-only={covers || undefined} ref={frame} role="note" style={{
      containIntrinsicHeight: 120, containerType: 'size', height: '100%', overflow: 'auto', overflowWrap: 'anywhere', whiteSpace: 'pre-wrap',
    }}>
      <div style={{ fontSize: measured ? textFontSize([visual.title, ...values].join('\n'), width, height) : MAX_FONT, lineHeight: LINE }}>
        {withLinks(visual.title)}
        {values.length > 0 && <strong style={{ display: 'block', marginTop: 4 }}>{[...new Set(values)].join(', ')}</strong>}
      </div>
    </section>
  );
};

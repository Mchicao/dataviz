import React from 'react';
import type { InterpretedVisual, Scalar } from '../../runtime/types';
import type { VisualProps } from './types';
import { cardBodyStyle, cardStyle, cardTitleStyle, cardValueStyle } from './CardVisual';
import { columnForRef, datePartText, dateText, formatScalar, roleFormat } from './data';
import { dateRanks } from './lineRoles';
import { useMeasuredSize } from './measuredSize';
import { displayTitle } from './title';
import { tr } from '../../uiText';

const NOTE_HEIGHT = 72;
const ROOMY_HEIGHT = 130;

interface SortItem { direction?: string; expression?: { kind?: string } }

export interface Period { goal: Scalar; label: Scalar; value: Scalar }

export function lastPeriod(visual: InterpretedVisual): Period | null | undefined {
  const { target_metric: target, value, x_axis: axis } = visual.roles;
  const labels = columnForRef(axis.ref, axis.data);
  const values = columnForRef(value.ref, value.data);
  const goals = target ? columnForRef(target.ref, target.data) : [];
  const at = (row: number): Period => ({ goal: goals[row] ?? null, label: labels[row] ?? null, value: values[row] ?? null });
  if (values.length < 2) {return at(0);}
  const rows = labels.flatMap((label, row) => (
    label !== null && ((values[row] ?? null) !== null || (goals[row] ?? null) !== null) ? [row] : []
  ));
  if (rows.length < 2) {return rows.length === 0 ? null : at(rows[0]);}
  const sorts = visual.query?.sort_by;
  const sort = (Array.isArray(sorts) ? sorts[0] : undefined) as SortItem | undefined;
  if (sort?.expression?.kind === 'field_ref') {return at(sort.direction === 'desc' ? rows[0] : rows[rows.length - 1]);}
  const ranks = labels.every((label) => label === null || typeof label === 'number') ? labels as (number | null)[] : dateRanks(axis.ref, labels);
  return ranks ? at(rows.reduce((last, row) => (Number(ranks[row]) > Number(ranks[last]) ? row : last))) : undefined;
}

export const PeriodCard: React.FC<Pick<VisualProps, 'visual'>> = ({ visual }) => {
  const { height, ref } = useMeasuredSize();
  const { target_metric: target, value, x_axis: axis } = visual.roles;
  const title = displayTitle(visual.title, visual.name);
  const period = lastPeriod(visual);
  const format = roleFormat(visual, value.ref);
  const textOf = (amount: Scalar, role: string, pattern = roleFormat(visual, role)) => (
    formatScalar(typeof amount === 'number' && Math.abs(amount) >= 1e6 ? Math.round(amount) : amount, role, pattern)
  );
  const display = period === undefined ? '' : !period || period.value === null ? tr('(En blanco)', '(Blank)') : textOf(period.value, value.ref);
  const notes: string[] = [];
  let when = '';
  if (period === undefined) {
    notes.push(tr('No se muestra un valor: los datos no indican cuál es el último período.', 'No value is shown: the data does not say which period is the last one.'));
  } else if (period) {
    if (period.label !== null) {
      when = datePartText(axis.ref, period.label) ?? dateText(String(period.label));
    }
    if (target && period.goal !== null) {
      const gap = typeof period.value === 'number' && typeof period.goal === 'number' && period.goal !== 0
        ? ` (${new Intl.NumberFormat('en-US', { maximumFractionDigits: 2, signDisplay: 'exceptZero', style: 'percent' }).format((period.value - period.goal) / Math.abs(period.goal))})` : '';
      notes.push(`${tr('Objetivo', 'Goal')}: ${textOf(period.goal, target.ref, visual.role_formats?.[target.ref] ?? format)}${gap}`);
    }
  }
  const note = notes.join(' · ');
  const summary = [display, when, note].filter(Boolean).join(' · ');
  const short = height < NOTE_HEIGHT;

  return (
    <section aria-label={`${title}: ${summary}`} className="dv-card" ref={ref} role="figure" style={cardStyle} title={`${title}: ${summary}`}>
      <div style={{ ...cardBodyStyle, ...(height < ROOMY_HEIGHT && { gap: 1, padding: short ? '0 8px' : '4px 10px' }) }}>
        <div className="dv-card-title" style={{ ...cardTitleStyle, flexShrink: 0 }}>{title}</div>
        {display && (
          <div className="dv-card-value" style={{ ...cardValueStyle, flexShrink: 0, fontSize: short ? Math.max(10, height * 0.36) : `clamp(0.75rem, ${140 / Math.max(1, display.length)}cqi, ${height < ROOMY_HEIGHT ? 1.4 : 1.9}rem)` }}>
            {display}
          </div>
        )}
        {note && (!short || !display) && (
          <div className="dv-card-note" style={{ color: 'var(--dv-card-title, #56687a)', fontSize: 12, fontVariantNumeric: 'tabular-nums', lineHeight: 1.25, overflow: 'hidden' }}>{note}</div>
        )}
      </div>
    </section>
  );
};

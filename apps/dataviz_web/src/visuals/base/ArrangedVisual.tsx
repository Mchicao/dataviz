import React from 'react';
import type { VisualProps } from './types';
import { AnimatedVisual } from '../extended/AnimatedVisual';
import { PeriodCard } from './PeriodCard';
import { RowCards } from './RowCards';
import { SmallMultiples } from './SmallMultiples';

const CARDS = new Set(['card', 'kpi']);
const PANELED = new Set([
  'area', 'bar', 'column', 'combo', 'line', 'percent_stacked_area', 'percent_stacked_bar', 'percent_stacked_column',
  'ribbon', 'scatter', 'stacked_area', 'stacked_bar', 'stacked_column', 'waterfall',
]);

export function ArrangedVisual({ chart: Chart, ...props }: VisualProps & { chart: React.FC<VisualProps> }) {
  const { visual } = props;
  if (visual.roles.play) {return <AnimatedVisual {...props} chart={Chart} />;}
  if (CARDS.has(visual.kind)) {
    return visual.roles.row ? <RowCards {...props} /> : <PeriodCard visual={visual} />;
  }
  return PANELED.has(visual.kind) && visual.roles.row ? <SmallMultiples {...props} chart={Chart} /> : <Chart {...props} />;
}

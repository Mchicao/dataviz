import React from 'react';
import type { InterpretedVisual, QueryResult, Row, Scalar } from '../../runtime/types';
import { tr } from '../../uiText';
import { dateOrder } from '../base/chartPrimitives';
import { columnForRef, dateText, datePartText, formatScalar, roleFormat } from '../base/data';
import type { VisualProps } from '../base/types';

const FRAME_MS = 1000;

function framesOf(column: readonly Scalar[]): Scalar[] {
  const frames = [...new Set(column.filter((value) => value !== null && value !== ''))];
  if (frames.every((value) => typeof value === 'number')) {return frames.sort((a, b) => Number(a) - Number(b));}
  return dateOrder(frames).map((index) => frames[index]);
}

function rowsAt(data: QueryResult | undefined, total: number, kept: readonly number[]): QueryResult | undefined {
  return Array.isArray(data) && data.length === total ? kept.map((row) => data[row]) as Scalar[] | Row[] : data;
}

export function AnimatedVisual({ chart: Chart, ...props }: VisualProps & { chart: React.FC<VisualProps> }) {
  const { visual, onDataSelect } = props;
  const { play, ...roles } = visual.roles;
  const column = React.useMemo(() => columnForRef(play.ref, play.data), [play.ref, play.data]);
  const frames = React.useMemo(() => framesOf(column), [column]);
  const last = frames.length - 1;
  const [chosen, setChosen] = React.useState<number>();
  const [playing, setPlaying] = React.useState(false);
  const current = Math.min(chosen ?? last, last);
  const running = playing && current < last;

  React.useEffect(() => {
    const timer = running ? setTimeout(() => setChosen(current + 1), FRAME_MS) : undefined;
    return () => clearTimeout(timer);
  }, [current, running]);

  if (last < 1) {return <Chart {...props} />;}
  const kept = column.flatMap((value, row) => (value === frames[current] ? [row] : []));
  const shown: InterpretedVisual = {
    ...visual,
    roles: Object.fromEntries(Object.entries(roles).map(([name, role]) => [name, { ...role, data: rowsAt(role.data, column.length, kept) }])),
  };
  const format = roleFormat(visual, play.ref);
  const label = datePartText(play.ref, frames[current])
    ?? dateText(format ? formatScalar(frames[current], play.ref, format) : String(frames[current]));
  const toggle = () => {
    if (!running && current === last) {setChosen(0);}
    setPlaying(!running);
  };
  return (
    <div style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0, minWidth: 0 }}>
      <div style={{ flex: '1 1 0', minHeight: 0 }}>
        <Chart
          {...props}
          onDataSelect={onDataSelect && ((_, ref, value, row, ...extra) => onDataSelect(visual, ref, value, row === undefined ? undefined : kept[row], ...extra))}
          visual={shown}
        />
      </div>
      <div style={{ alignItems: 'center', display: 'flex', fontSize: 12, gap: 8, padding: '2px 6px' }}>
        <button className="dv-visual-context-btn" onClick={toggle} type="button">{running ? tr('Pausar', 'Pause') : tr('Reproducir', 'Play')}</button>
        <input
          aria-label={tr('Momento mostrado', 'Shown moment')}
          aria-valuetext={label}
          max={last}
          min={0}
          onChange={(event) => { setPlaying(false); setChosen(Number(event.target.value)); }}
          style={{ flex: '1 1 0', minWidth: 0 }}
          type="range"
          value={current}
        />
        <output>{label}</output>
      </div>
    </div>
  );
}

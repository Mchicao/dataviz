import type { InterpretedRole, Scalar } from '../../runtime/types';
import { ACCENT_COLOR, AXIS_TEXT, tr } from './chartPrimitives';
import { stepped } from './visualLook';

const FORECAST_REF = 'field:Forecast Indicator';
const BAND_OPACITY = 0.16;
const DASH = '5 4';

export interface ForecastBounds {
  confidence?: number;
  lower: Scalar[];
  upper: Scalar[];
}

export interface EstimatedMark {
  key: number;
  lower: Scalar;
  text: string;
  upper: Scalar;
  x: number;
  y: number;
}

export const isForecastRole = (role: InterpretedRole | undefined): boolean => role?.ref === FORECAST_REF;
export const isEstimate = (point: { series: Scalar }): boolean => point.series === 'Estimate';

const isBound = (value: Scalar | undefined): value is number => typeof value === 'number' && Number.isFinite(value);

export const forecastExtent = (forecast: ForecastBounds, rows: number[]): number[] => (
  rows.flatMap((row) => [forecast.lower[row], forecast.upper[row]]).filter(isBound)
);

const rangeName = (forecast: ForecastBounds): string => (
  `${tr('intervalo', 'interval')}${forecast.confidence ? ` ${forecast.confidence} %` : ''}`
);

export function ForecastLayer({ forecast, formatValue, joint, marks, shape, yAt }: {
  forecast: ForecastBounds;
  formatValue: (value: number) => string;
  joint?: { x: number; y: number };
  marks: EstimatedMark[];
  shape?: string;
  yAt: (value: number) => number;
}) {
  const start = joint ? [[joint.x, joint.y] as const] : [];
  const banded = marks.flatMap(({ lower, upper, x }) => (isBound(lower) && isBound(upper) ? [{ lower, upper, x }] : []));
  const [ceiling, base] = (['upper', 'lower'] as const).map((edge) => stepped([...start, ...banded.map((mark) => [mark.x, yAt(mark[edge])] as const)], shape));
  const band = [...ceiling, ...base.slice(start.length).reverse()];
  return (
    <g data-forecast="true">
      {banded.length > 0 && <polygon data-forecast-band="true" fill={ACCENT_COLOR} fillOpacity={BAND_OPACITY} points={band.join(' ')} />}
      <polyline
        data-forecast-line="true"
        fill="none"
        points={stepped([...start, ...marks.map(({ x, y }) => [x, y] as const)], shape).join(' ')}
        stroke={ACCENT_COLOR}
        strokeDasharray={DASH}
        strokeLinejoin="round"
        strokeWidth="2"
      />
      {marks.map(({ key, lower, text, upper, x, y }) => (
        <circle cx={x} cy={y} fill={ACCENT_COLOR} key={key} r="2.5">
          <title>
            {`${text} (${tr('previsto', 'forecast')})${isBound(lower) && isBound(upper)
              ? `; ${rangeName(forecast)}: ${formatValue(lower)} – ${formatValue(upper)}` : ''}`}
          </title>
        </circle>
      ))}
    </g>
  );
}

export function ForecastLegend({ banded, fontSize, forecast, left, y }: {
  banded: boolean;
  fontSize: number;
  forecast: ForecastBounds;
  left: number;
  y: number;
}) {
  const names = [tr('Real', 'Actual'), tr('Previsto', 'Forecast'), ...(banded ? [rangeName(forecast)] : [])];
  const starts = names.map((_, index) => names.slice(0, index).reduce((x, name) => x + 32 + name.length * fontSize * 0.58, left));
  return (
    <g aria-label={tr('Leyenda de series', 'Series legend')}>
      {names.map((name, index) => (
        <g key={name}>
          {index === 2
            ? <rect fill={ACCENT_COLOR} fillOpacity={BAND_OPACITY} height="9" width="16" x={starts[index]} y={y - 4.5} />
            : <line stroke={ACCENT_COLOR} strokeDasharray={index === 1 ? DASH : undefined} strokeWidth="2" x1={starts[index]} x2={starts[index] + 16} y1={y} y2={y} />}
          <text fill={AXIS_TEXT} fontSize={fontSize} x={starts[index] + 20} y={y + fontSize * 0.35}>{name}</text>
        </g>
      ))}
    </g>
  );
}

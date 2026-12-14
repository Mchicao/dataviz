import React, { useState } from 'react';
import type { Scalar } from '../../runtime/types';
import type { VisualProps } from '../base/types';
import { columnForRef } from '../base/data';
import { AXIS_TEXT, GRID_COLOR, typeScaleFor, useMeasuredSize } from '../base/chartPrimitives';
import { displayTitle } from '../base/title';
import { CUSTOM_RENDER_BUDGET_UNITS, estimateActualCost, uniqueRolesForSpec } from './spec';
import type { CanonicalLayerRole, CustomAxis, CustomVisualLayer, CustomVisualSpec, Side } from './spec';

const palettes = {
  categorical: ['#4e79a7', '#f28e2b', '#e15759', '#76b7b2', '#59a14f', '#edc949'],
  sequential: ['#164b83', '#2069a5', '#3087be', '#51a2ca', '#79bacc', '#a4d5da'],
  diverging: ['#b84428', '#2067a1', '#e3874c', '#55a0bf', '#bd9b55', '#728399'],
};

type Columns = Partial<Record<CanonicalLayerRole, Scalar[]>>;
type BoundLayer = Extract<CustomVisualLayer, { y_role: CanonicalLayerRole }>;
interface Domain { low: number; high: number }
interface Datum {
  row: number;
  band: number;
  start: number;
  end: number;
  color: string;
}

function truncateLabel(label: string, maxChars: number): string {
  return label.length <= maxChars ? label : `${label.slice(0, Math.max(1, maxChars - 1))}…`;
}

const axisFormats: Record<NonNullable<CustomAxis['format']>, Intl.NumberFormatOptions> = {
  currency: { style: 'currency', currency: 'USD', minimumFractionDigits: 0, maximumFractionDigits: 2 },
  percent: { style: 'percent', maximumFractionDigits: 2 },
  compact: { notation: 'compact', maximumFractionDigits: 1 },
  number: {},
};

function include(domain: Domain, start: number, end: number) {
  domain.low = Math.min(domain.low, start, end);
  domain.high = Math.max(domain.high, start, end);
}

function prepareChart(spec: CustomVisualSpec, columns: Columns, count: number, roles: VisualProps['visual']['roles']) {
  const domains = { left: { low: 0, high: 0 }, right: { low: 0, high: 0 } };
  const palette = palettes[spec.palette ?? 'categorical'];
  const labels: Scalar[] = [];
  const categories = new Map<Scalar, number>();
  const colors = new Map<Scalar, string>();
  const legend = new Map<string, string>();
  const layers = spec.layers.map((layer, index) => {
    const domain = domains[layer.axis ?? 'left'];
    const color = layer.color ?? palette[index % palette.length];
    if (!('y_role' in layer)) {
      const start = layer.mark === 'rule' ? layer.value : layer.y_min;
      const end = layer.mark === 'rule' ? layer.value : layer.y_max;
      include(domain, start, end);
      return { constant: layer, start, end, color };
    }

    const groups = new Map<Scalar, number[]>();
    const bands: number[] = [];
    const xs = layer.x_role && columns[layer.x_role];
    const ys = columns[layer.y_role] ?? [];
    const measure = roles[layer.y_role]?.ref.replace(/^(field|measure):/, '') ?? layer.y_role;
    const series = 'series_role' in layer && layer.series_role ? columns[layer.series_role] : undefined;
    const colorBy = layer.color ? undefined : 'color_role' in layer && layer.color_role ? columns[layer.color_role] : series;
    const sizes = 'size_role' in layer && layer.size_role ? columns[layer.size_role] : undefined;
    let maxSize = 0;
    for (let row = 0; row < count; row++) {
      if (layer.x_role) {
        const x = xs?.[row] ?? null;
        if (spec.schema_version === '1.0.0') {
          labels[row] ??= x;
          bands.push(row);
        } else {
          if (!categories.has(x)) {
            categories.set(x, labels.length);
            labels.push(x);
          }
          bands.push(categories.get(x)!);
        }
      }
      const size = sizes?.[row];
      if (typeof size === 'number' && Number.isFinite(size)) {maxSize = Math.max(maxSize, size);}
      const key = series?.[row] ?? null;
      const rows = groups.get(key);
      if (rows) {rows.push(row);} else {groups.set(key, [row]);}
    }

    const positive: number[] = [];
    const negative: number[] = [];
    const stacked = 'position' in layer && layer.position === 'stack';
    const tracks = [...groups.values()].map((rows) => {
      const runs: Datum[][] = [];
      let run: Datum[] | undefined;
      for (const row of rows) {
        const band = bands[row] ?? 0;
        const y = ys[row];
        const base = layer.mark === 'rect' ? columns[layer.y2_role]?.[row] : 0;
        if (typeof y !== 'number' || !Number.isFinite(y) || typeof base !== 'number' || !Number.isFinite(base)) {
          run = undefined;
          continue;
        }
        const totals = y < 0 ? negative : positive;
        const start = stacked ? totals[band] ?? 0 : base;
        const end = stacked ? start + y : y;
        if (stacked) {totals[band] = end;}
        include(domain, start, end);
        const category = colorBy?.[row] ?? null;
        if (colorBy && !colors.has(category)) {colors.set(category, palette[colors.size % palette.length]);}
        const fill = (colorBy && colors.get(category)) ?? color;
        const name = category ?? measure;
        legend.set(String(name), fill);
        if (!run) {
          run = [];
          runs.push(run);
        }
        run.push({ band, row, start, end, color: fill });
      }
      return runs;
    });
    return { layer, tracks, maxSize, color };
  });
  return { layers, labels, domains, legend };
}

interface Plot {
  left: number;
  right: number;
  bandWidth: number;
  y: (value: number) => number;
  font: number;
  format: (value: number) => string;
}

function selectionProps(props: VisualProps, columns: Columns, row: number, tip: string) {
  const { visual, onDataSelect, selectedFieldRef, selectedValue } = props;
  const role = visual.custom_spec?.selection?.role;
  if (!role || !onDataSelect) {return;}
  const ref = visual.roles[role]?.ref;
  const value = columns[role]?.[row];
  if (!ref || (typeof value !== 'string' && typeof value !== 'number')) {return;}
  const select = () => onDataSelect(visual, ref, value, row);
  return {
    'aria-label': tip,
    'aria-pressed': selectedFieldRef === ref && selectedValue === value,
    cursor: 'pointer',
    onClick: select,
    onKeyDown: (event: React.KeyboardEvent<SVGElement>) => {
      if (event.key === 'Enter' || event.key === ' ') {
        event.preventDefault();
        select();
      }
    },
    role: 'button',
    tabIndex: 0,
  };
}

function rule(plot: Plot, start: number, end: number, y: number, color: string, label?: string,
  actions?: ReturnType<typeof selectionProps>, tip?: string) {
  return (
    <>
      <line x1={start} x2={end} y1={y} y2={y} stroke={color} strokeWidth="2" strokeDasharray="5 3" {...actions}>
        {tip && <title>{tip}</title>}
      </line>
      {label && <text x={end - 3} y={y - 5} fontSize={plot.font} textAnchor="end" fill={color} pointerEvents="none">{label}</text>}
    </>
  );
}

function drawTrack(
  layer: BoundLayer, runs: Datum[][], plot: Plot, columns: Columns, props: VisualProps,
  group: number, groups: number, maxSize: number,
) {
  const { left, right, y, bandWidth, font, format } = plot;
  const width = bandWidth * 0.76 / groups;
  const x = (d: Datum) => left + (d.band + 0.5) * bandWidth + (group + 0.5 - groups / 2) * width;
  const path = layer.mark === 'line' || layer.mark === 'area';
  const points = (path && layer.show_points) || layer.mark === 'point';
  const labelRole = 'label_role' in layer && layer.label_role;
  const tooltipRole = 'tooltip_role' in layer && layer.tooltip_role;
  const sizeRole = 'size_role' in layer && layer.size_role;
  const interactive = props.visual.custom_spec?.selection && props.onDataSelect;
  const marks: React.ReactElement[] = [];
  let count = 0;
  for (const run of runs) {
    if (path && run.length > 1) {
      const top = run.map((d) => `${x(d)},${y(d.end)}`).join(' ');
      const color = run[0].color;
      if (layer.mark === 'area') {
        const bottom = run.map((d) => `${x(d)},${y(d.start)}`).reverse().join(' ');
        marks.push(<polygon key={`fill-${run[0].row}`} fill={color} fillOpacity="0.26" points={`${top} ${bottom}`} />);
      }
      marks.push(<polyline key={`line-${run[0].row}`} fill="none" points={top} stroke={color}
        strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" />);
      count++;
    }
    if (path && !points && !interactive && !labelRole && !tooltipRole && run.length > 1) {continue;}
    for (const d of run) {
      const { row, color } = d;
      const cx = x(d);
      const cy = y(d.end);
      const base = y(d.start);
      const value = format(Number(columns[layer.y_role]?.[row]));
      const category = layer.x_role ? columns[layer.x_role]?.[row] : null;
      const extra = tooltipRole ? columns[tooltipRole]?.[row] : null;
      const series = 'series_role' in layer && layer.series_role ? columns[layer.series_role]?.[row] : null;
      const interval = layer.mark === 'rect' ? `${value} – ${format(d.start)}` : value;
      const tip = [category, series, interval, extra].filter((part) => part !== null && part !== undefined).join(' · ');
      const actions = selectionProps(props, columns, row, tip);
      const label = labelRole ? columns[labelRole]?.[row] ?? null : null;
      let mark: React.ReactNode;
      let visible = true;
      if (layer.mark === 'rule') {
        const start = layer.x_role ? left + d.band * bandWidth : left;
        mark = rule(plot, start, layer.x_role ? start + bandWidth : right, cy, color, layer.label, actions, tip);
      } else if (layer.mark === 'bar' || layer.mark === 'rect') {
        mark = <rect className={layer.mark === 'bar' ? 'dv-bar' : 'dv-interval'} x={cx - width * 0.46}
          y={Math.min(base, cy)} width={width * 0.92} height={Math.max(0.5, Math.abs(base - cy))}
          fill={color} fillOpacity={layer.mark === 'bar' ? 0.85 : 0.35} {...actions}><title>{tip}</title></rect>;
      } else if (layer.mark === 'text') {
        if (labelRole && label === null) {continue;}
        mark = <text x={cx} y={cy} textAnchor="middle" dominantBaseline="central" fontSize={font} fill={color}
          {...actions}>{String(label ?? value)}<title>{tip}</title></text>;
      } else {
        const size = sizeRole ? columns[sizeRole]?.[row] : null;
        const radius = typeof size === 'number' && size > 0 && maxSize ? 2 + 6 * Math.sqrt(size / maxSize) : 3.5;
        visible = points || run.length === 1;
        mark = <circle cx={cx} cy={cy} r={visible ? radius : 7} fill={visible ? color : 'transparent'}
          {...actions}><title>{tip}</title></circle>;
      }
      if (visible) {count++;}
      const showLabel = label !== null && layer.mark !== 'text';
      if (showLabel) {count++;}
      marks.push(
        <React.Fragment key={row}>
          {mark}
          {showLabel && <text x={cx} y={cy - 6} textAnchor="middle" fill={color} fontSize={font}
            pointerEvents="none">{String(label)}</text>}
        </React.Fragment>,
      );
    }
  }
  return { marks, count };
}

function chartContent(spec: CustomVisualSpec, columns: Columns, count: number, props: VisualProps, width: number, height: number) {
  const { domains, labels, layers, legend } = prepareChart(spec, columns, count, props.visual.roles);
  const dual = spec.layers.some((layer) => layer.axis === 'right');
  const sides: Side[] = dual ? ['left', 'right'] : ['left'];
  const font = Math.min(12, Math.max(8, Math.min(width / 40, height / 26)));
  const top = spec.axes?.left?.title || spec.axes?.right?.title ? font * 2.8 : font * 1.6;
  const baseline = height - font * 4;
  const tickCount = Math.max(1, Math.min(5, Math.floor((baseline - top) / 42)));
  const axis = (side: Side) => {
    const { low, high } = domains[side];
    const span = high - low || 1;
    const { format } = new Intl.NumberFormat('en-US', axisFormats[spec.axes?.[side]?.format ?? 'number']);
    const y = (value: number) => baseline - (value - low) / span * (baseline - top);
    const values = Array.from({ length: tickCount + 1 }, (_, i) => low + span * (i / tickCount));
    if (low < 0 && high > 0 && tickCount > 1) {
      values[Math.round(-low / span * tickCount)] = 0;
    }
    const ticks = values.map((value) => ({ value, text: format(value) }));
    const margin = Math.min(width * 0.27, font * (1 + 0.62 * Math.max(...ticks.map((tick) => tick.text.length))));
    return { y, ticks, margin, format };
  };
  const axes = { left: axis('left'), right: axis('right') };
  const left = axes.left.margin;
  const right = width - (dual ? axes.right.margin : font * 1.5);
  const bandWidth = (right - left) / Math.max(1, labels.length);
  const stride = Math.max(1, Math.ceil(5 * font / bandWidth));
  let markCount = 0;
  const rendered = layers.map((item, index) => {
    const layer = item.constant ?? item.layer;
    const plot = { ...axes[layer.axis ?? 'left'], font, bandWidth, left, right };
    const { color } = item;
    let elements: React.ReactNode;
    if (item.constant) {
      const y = plot.y(item.end);
      const { label } = item.constant;
      markCount++;
      elements = item.constant.mark === 'rule' ? rule(plot, left, right, y, color, label) : (
        <>
          <rect x={left} width={right - left} y={y} height={plot.y(item.start) - y} fill={color} fillOpacity="0.16" />
          {label && <text x={left + 4} y={y + font} fill={color} fontSize={font}>{label}</text>}
        </>
      );
    } else {
      const { layer: bound, tracks, maxSize } = item;
      const grouped = 'position' in bound && bound.position === 'group';
      elements = tracks.map((runs, i) => {
        const track = drawTrack(bound, runs, plot, columns, props, grouped ? i : 0, grouped ? tracks.length : 1, maxSize);
        markCount += track.count;
        return <g key={i}>{track.marks}</g>;
      });
    }
    return <g key={index} data-layer-mark={layer.mark}>{elements}</g>;
  });
  const entries = [...legend].slice(0, Math.max(1, Math.floor(width / 65)));
  const slot = Math.min(150, width / Math.max(1, entries.length));
  const content = (
    <>
      {sides.map((side) => {
        const { ticks, y, margin } = axes[side];
        const isLeft = side === 'left';
        const title = spec.axes?.[side]?.title;
        return (
          <g key={side} data-axis={side} fontSize={font} fill={AXIS_TEXT}>
            {title && <text x={isLeft ? left : right} y={font} textAnchor={isLeft ? 'start' : 'end'}>
              {truncateLabel(title, Math.floor((right - left) / (dual ? 2 : 1) / (font * 0.62)))}
            </text>}
            {ticks.map(({ value, text }, i) => (
              <g key={i}>
                {isLeft && <line x1={left} x2={right} y1={y(value)} y2={y(value)}
                  stroke={GRID_COLOR} strokeDasharray={value === 0 ? undefined : '3 3'} />}
                <text x={isLeft ? left - 5 : right + 5} y={y(value)} textAnchor={isLeft ? 'end' : 'start'}
                  dominantBaseline="central" fontSize={Math.min(font, (margin - 6) / (text.length * 0.6))}>{text}</text>
              </g>
            ))}
          </g>
        );
      })}
      {labels.map((label, index) => index % stride === 0 && label !== null && (
        <text key={index} x={left + (index + 0.5) * bandWidth} y={baseline + font * 1.6}
          textAnchor="middle" fill={AXIS_TEXT} fontSize={font}>
          {truncateLabel(String(label), Math.min(18, Math.floor(bandWidth * stride / (font * 0.67))))}
        </text>
      ))}
      {rendered}
      <g aria-label="Capas" transform={`translate(0 ${baseline + font * 3.4})`}>
        {entries.map(([name, color], index) => (
          <g key={name} transform={`translate(${index * slot + 4} 0)`}>
            <rect fill={color} height="8" rx="2" width="8" y="-7" />
            <text fill={AXIS_TEXT} fontSize={font} x="12">
              {truncateLabel(name, Math.floor((slot - 18) / (font * 0.62)))}
            </text>
          </g>
        ))}
      </g>
    </>
  );
  return { content, markCount };
}

export const CustomVisual: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const frame = useMeasuredSize();
  const [approvedCostSignature, setApprovedCostSignature] = useState<string | null>(null);
  const spec: CustomVisualSpec | undefined = visual.custom_spec;
  const title = displayTitle(visual.title, visual.name);
  const sid = `dvc-${visual.name.replaceAll(/[^a-zA-Z0-9_-]/g, '_')}`;

  if (!spec) {
    return (
      <section
        ref={frame.ref}
        className="dv-custom dv-custom--invalid"
        role="alert"
        style={frameStyle()}
      >
        <h3 style={headingStyle()}>{title}</h3>
        <p>El visual combinado requiere una spec válida en <code>custom_visual_spec</code>.</p>
      </section>
    );
  }

  const roles = uniqueRolesForSpec(spec);
  const sourceCount = Math.max(0, ...roles.map((role) => {
    const data = visual.roles[role]?.data;
    return data === null || data === undefined ? 0 : Array.isArray(data) ? data.length : 1;
  }));
  const dataPoints = Math.min(sourceCount, spec.max_data_points);
  const cost = estimateActualCost(spec, dataPoints, sourceCount);
  const { truncated } = cost;
  const costSignature = JSON.stringify([spec, dataPoints, cost.render_units, cost.query_cells, truncated]);
  const override = approvedCostSignature === costSignature;
  const hasData = dataPoints > 0 || spec.layers.some((layer) => !('y_role' in layer));

  if ((!cost.within_render_budget || !cost.within_query_budget) && !override) {
    return (
      <section
        ref={frame.ref}
        className="dv-custom dv-custom--blocked"
        role="alert"
        data-cost-render-units={cost.render_units}
        data-cost-query-cells={cost.query_cells}
        data-render-budget={CUSTOM_RENDER_BUDGET_UNITS}
        style={{ ...frameStyle(), overflow: 'auto' }}
      >
        <h3 style={headingStyle()}>{title}</h3>
        <p>
          {`Visual combinado de alto costo: ${cost.render_units} unidades de render y ${cost.query_cells} celdas de consulta. ${cost.warnings.join(' ')}`}
        </p>
        <button onClick={() => setApprovedCostSignature(costSignature)} type="button">Renderizar de todas formas</button>
      </section>
    );
  }

  if (!hasData) {
    return (
      <section
        ref={frame.ref}
        className="dv-custom dv-custom--empty"
        role="img"
        aria-labelledby={`${sid}-title ${sid}-desc`}
        style={frameStyle()}
      >
        <span id={`${sid}-title`} style={{ color: '#94a3b8' }}>{title}: no data</span>
        <span id={`${sid}-desc`} style={{ display: 'none' }}>0 points</span>
      </section>
    );
  }

  const typeScale = typeScaleFor(frame.width, frame.height);

  const columns: Columns = {};
  for (const role of roles) {
    const binding = visual.roles[role];
    if (binding) {
      const { data, ref } = binding;
      columns[role] = columnForRef(ref, Array.isArray(data) && truncated ? data.slice(0, dataPoints) : data);
    }
  }
  const width = Math.max(frame.width, 220);
  const height = Math.max(frame.height - 20, 140);
  const { content, markCount } = chartContent(spec, columns, dataPoints, props, width, height);

  return (
    <section
      ref={frame.ref}
      className="dv-custom"
      data-custom-layers={spec.layers.length}
      data-rendered-mark-count={markCount}
      data-source-mark-count={sourceCount}
      data-cost-render-units={cost.render_units}
      data-cost-query-cells={cost.query_cells}
      data-truncated={truncated ? 'true' : 'false'}
      style={frameStyle()}
    >
      <h3 style={headingStyle(typeScale)}>
        <span style={{ minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis' }}>{title}</span>
        {truncated && (
          <span className="dv-custom-limit">{`Límite · ${dataPoints} de ${sourceCount} filas`}</span>
        )}
      </h3>
      <svg
        width="100%"
        height="100%"
        viewBox={`0 0 ${width} ${height}`}
        role={spec.selection && props.onDataSelect ? 'group' : 'img'}
        style={{ display: 'block', flex: '1 1 auto', minHeight: 0, minWidth: 0 }}
        aria-labelledby={`${sid}-title ${sid}-desc`}
      >
        <title id={`${sid}-title`}>{`${title} (custom)`}</title>
        <desc id={`${sid}-desc`}>
          {`${spec.layers.length} capa(s) (${spec.layers.map((layer) => layer.mark).join(', ')}) sobre ${roles.join(' / ')}; ${dataPoints} puntos${truncated ? `, truncados de ${sourceCount} filas` : ''}, costo ${cost.render_units} unidades de render.`}
        </desc>
        {content}
      </svg>
    </section>
  );
};

const frameStyle = (): React.CSSProperties => ({
  backgroundColor: 'var(--dv-card-bg, #ffffff)',
  border: '1px solid var(--dv-card-border, #d8e0e7)',
  borderRadius: 6,
  boxSizing: 'border-box',
  display: 'flex',
  flexDirection: 'column',
  gap: '3px',
  height: '100%',
  minHeight: 0,
  minWidth: 0,
  overflow: 'hidden',
  padding: '6px',
  width: '100%',
});

const headingStyle = (typeScale = 1): React.CSSProperties => ({
  alignItems: 'center',
  display: 'flex',
  flex: '0 0 auto',
  fontSize: `${Math.max(9, 13 * typeScale)}px`,
  fontWeight: 600,
  gap: '0.5rem',
  justifyContent: 'space-between',
  lineHeight: 1.2,
  margin: 0,
  minWidth: 0,
  overflow: 'hidden',
  whiteSpace: 'nowrap',
});

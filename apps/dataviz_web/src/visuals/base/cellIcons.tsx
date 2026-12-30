import React from 'react';
import type { CellIconMatch } from './cellFormat';

const HIGH = '#2e9e5b';
const MID = '#e6a100';
const LOW = '#d64550';
const ORANGE = '#d97706';
const DARK = '#3b3a39';
const GREY = '#6b7280';
const EMPTY = '#c8c6c4';

const SIGNAL_LEVEL: Readonly<Record<string, number>> = {
  '0': 0, '1': 1, '2': 2, '3': 3, '4': 4,
  Empty: 0, Full: 4, High: 3, Low: 1, Medium: 2, Medium1: 2, Medium2: 3,
};
const SIGNAL_COLORS = [EMPTY, LOW, MID, HIGH, HIGH] as const;

const QUARTERS: Readonly<Record<string, number>> = {
  '25': 1, '50': 2, '75': 3, Empty: 0, Filled: 4, Full: 4, Half: 2,
};
const QUARTER_PATHS = [
  '',
  'M8 2A6 6 0 0 1 14 8H8Z',
  'M8 2A6 6 0 0 1 8 14Z',
  'M8 2A6 6 0 1 1 2 8H8Z',
] as const;
const QUARTER_COLORS = [DARK, LOW, MID, HIGH, HIGH] as const;

const TIER_COLORS: Readonly<Record<string, string>> = {
  Black: DARK, BlackRimmed: DARK, High: HIGH, Low: LOW, Medium: MID, Medium1: MID, Medium2: ORANGE,
};

const TRIANGLES: Readonly<Record<string, readonly [string, number]>> = {
  Down: [LOW, 180], High: [HIGH, 0], Left: [MID, 270], Low: [LOW, 180], Medium: [MID, 90], Right: [MID, 90], Up: [HIGH, 0],
};

const ARROW_ANGLES: Readonly<Record<string, number>> = {
  Down: 180, DownLeft: 225, DownRight: 135, Left: 270, Right: 90, Up: 0, UpLeft: 315, UpRight: 45,
};

const SYMBOLS: Readonly<Record<string, readonly [string, string]>> = {
  High: [HIGH, 'M4 8.5 6.8 11.4 12.2 5'],
  Low: [LOW, 'M4.8 4.8 11.2 11.2M11.2 4.8 4.8 11.2'],
  Medium: [MID, 'M8 4v4.8M8 11.2v.8'],
};

const STAR_PATH = 'M8 1.5l1.9 4 4.4.6-3.2 3.1.8 4.4L8 11.5l-3.9 2.1.8-4.4-3.2-3.1 4.4-.6Z';
const STAR_HALF = 'M8 1.5 6.1 5.5 1.7 6.1 4.9 9.2 4.1 13.6 8 11.5Z';

export function iconLabel(name: string): string {
  return name.replaceAll(/([a-z])([A-Z0-9])|([A-Z])([A-Z][a-z])|(\d)([A-Z])/g, '$1$3$5 $2$4$6');
}

function iconShapes(name: string): React.ReactNode {
  const signal = /^SignalBar(Empty|Low|Medium1?|Medium2|High|Full|[0-4])(Colored)?$/.exec(name);
  if (signal) {
    const level = SIGNAL_LEVEL[signal[1]];
    const active = signal[2] ? SIGNAL_COLORS[level] : DARK;
    return [0, 1, 2, 3].map((i) => {
      const h = 3.5 + i * 3;
      return <rect fill={i < level ? active : EMPTY} height={h} key={i} rx={0.5} width={2.8} x={1 + i * 3.7} y={14.5 - h} />;
    });
  }
  const quarter = /^(?:Circle|Quadrant)(Empty|25|50|Half|75|Filled|Full)(Colored)?$/.exec(name);
  if (quarter) {
    const q = QUARTERS[quarter[1]];
    const fill = quarter[2] ? QUARTER_COLORS[q] : DARK;
    return q === 4
      ? <circle cx={8} cy={8} fill={fill} r={6} />
      : <><circle cx={8} cy={8} fill="none" r={6} stroke={fill} strokeWidth={1.5} />{q > 0 && <path d={QUARTER_PATHS[q]} fill={fill} />}</>;
  }
  const dot = /^(Circle|Traffic)(High|Medium[12]?|Low|BlackRimmed)(Light)?$/.exec(name);
  if (dot) {
    const fill = TIER_COLORS[dot[2]];
    const rim = dot[1] === 'Traffic' || dot[2] === 'BlackRimmed' || Boolean(dot[3]);
    return <circle cx={8} cy={8} fill={fill} r={rim ? 5.5 : 6} stroke={rim ? (dot[3] ? '#9ca3af' : '#1f2937') : undefined} strokeWidth={rim ? 1.5 : undefined} />;
  }
  const sign = /^Sign(High|Medium|Low)$/.exec(name);
  if (sign) {
    if (sign[1] === 'Low') {return <path d="M8 1.5 14.5 8 8 14.5 1.5 8Z" fill={LOW} />;}
    if (sign[1] === 'Medium') {return <path d="M8 2 14.5 13.5H1.5Z" fill={MID} />;}
    return <circle cx={8} cy={8} fill={HIGH} r={6} />;
  }
  const tri = /^Triangle(High|Medium|Low|Up|Right|Down|Left)$/.exec(name);
  if (tri) {
    const [fill, angle] = TRIANGLES[tri[1]];
    return <path d="M8 2 14.5 13.5H1.5Z" fill={fill} transform={angle ? `rotate(${angle} 8 8)` : undefined} />;
  }
  const flag = /^Flag(High|Medium|Low|Black)$/.exec(name);
  if (flag) {
    return <path d="M3 1.5h1.5v13H3ZM4.5 2h9l-2 3.25 2 3.25h-9Z" fill={TIER_COLORS[flag[1]]} />;
  }
  const arrow = /^(Colored|Grey|Gray)?Arrow(Up|UpRight|Right|DownRight|Down|DownLeft|Left|UpLeft)$/.exec(name);
  if (arrow) {
    const dir = arrow[2];
    const angle = ARROW_ANGLES[dir];
    const fill = arrow[1] === 'Grey' || arrow[1] === 'Gray' ? GREY
      : dir === 'Up' ? HIGH : dir === 'Down' ? LOW : dir.startsWith('Down') ? ORANGE : MID;
    return <path d="M8 1.5 13.5 7.5H10V14.5H6V7.5H2.5Z" fill={fill} transform={angle ? `rotate(${angle} 8 8)` : undefined} />;
  }
  const sym = /^(Circle)?Symbol(High|Medium|Low)$/.exec(name);
  if (sym) {
    const [color, path] = SYMBOLS[sym[2]];
    return sym[1]
      ? <><circle cx={8} cy={8} fill={color} r={6.5} /><path d={path} fill="none" stroke="#ffffff" strokeLinecap="round" strokeLinejoin="round" strokeWidth={1.8} /></>
      : <path d={path} fill="none" stroke={color} strokeLinecap="round" strokeLinejoin="round" strokeWidth={2.2} />;
  }
  const star = /^Star(High|Medium|Low)(Light)?$/.exec(name);
  if (star) {
    const fill = star[2] ? '#f5b82e' : MID;
    if (star[1] === 'High') {return <path d={STAR_PATH} fill={fill} />;}
    if (star[1] === 'Medium') {return <><path d={STAR_PATH} fill="none" stroke={fill} strokeWidth={1.2} /><path d={STAR_HALF} fill={fill} /></>;}
    return <path d={STAR_PATH} fill="none" stroke={DARK} strokeWidth={1.2} />;
  }
  return null;
}

export function renderCellIcon(name: string): React.ReactElement<React.SVGProps<SVGSVGElement>> | null {
  const shapes = iconShapes(name);
  if (!shapes) {return null;}
  return (
    <svg
      aria-label={iconLabel(name)}
      data-cell-icon={name}
      height={14}
      role="img"
      style={iconSvgStyle}
      viewBox="0 0 16 16"
      width={14}
    >
      {shapes}
    </svg>
  );
}

export function renderCellValue(content: React.ReactNode, match: CellIconMatch | null | undefined): React.ReactNode {
  if (!match) {return content;}
  const icon = renderCellIcon(match.icon);
  if (!icon) {return content;}
  if (match.layout === 'only') {
    return (
      <span style={iconWrapStyle}>
        {icon}
        <span className="sr-only" style={srOnlyStyle}>{content}</span>
      </span>
    );
  }
  return (
    <span style={iconWrapStyle}>
      {match.layout === 'before' ? icon : null}
      <span>{content}</span>
      {match.layout === 'after' ? icon : null}
    </span>
  );
}

const iconSvgStyle: React.CSSProperties = {
  display: 'inline-block',
  flex: 'none',
  verticalAlign: 'middle',
};

const iconWrapStyle: React.CSSProperties = {
  alignItems: 'center',
  display: 'inline-flex',
  gap: 4,
  position: 'relative',
  verticalAlign: 'middle',
};

const srOnlyStyle: React.CSSProperties = {
  border: 0,
  clipPath: 'inset(50%)',
  height: 1,
  margin: -1,
  overflow: 'hidden',
  padding: 0,
  position: 'absolute',
  whiteSpace: 'nowrap',
  width: 1,
};

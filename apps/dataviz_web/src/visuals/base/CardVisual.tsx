import React from 'react';
import type { VisualProps } from './types';
import { CARD_VALUE_ROLES, formatScalar, getRole, roleFormat, scalarForRef } from './data';
import { displayTitle } from './title';
import { useMeasuredSize } from './measuredSize';

const SHORT_CARD_HEIGHT = 84;
const STACKED_CARD_HEIGHT = 30;
const ROW_CARD_WIDTH = 180;

export const cardStyle: React.CSSProperties = {
  backgroundColor: 'var(--dv-card-bg, #ffffff)',
  border: '1px solid var(--dv-card-border, #d8e0e7)',
  borderRadius: '6px',
  boxShadow: 'var(--dv-card-shadow, 0 1px 3px rgba(0,0,0,0.05))',
  boxSizing: 'border-box',
  containerType: 'inline-size',
  height: '100%',
  width: '100%',
  minHeight: 0,
  minWidth: 0,
  overflow: 'hidden',
};

export const cardBodyStyle: React.CSSProperties = {
  boxSizing: 'border-box',
  display: 'flex',
  flexDirection: 'column',
  gap: 'clamp(0.15rem, 0.5vw, 0.3rem)',
  height: '100%',
  justifyContent: 'center',
  minHeight: 0,
  minWidth: 0,
  padding: 'clamp(0.5rem, 1.2vw, 0.9rem) clamp(0.6rem, 1.6vw, 1rem)',
};

export const cardTitleStyle: React.CSSProperties = {
  color: 'var(--dv-card-title, #64748b)',
  fontSize: 'clamp(0.68rem, 0.64rem + 0.16vw, 0.8rem)',
  fontWeight: 500,
  letterSpacing: '0.025em',
  lineHeight: 1.25,
  minWidth: 0,
  overflow: 'hidden',
  textOverflow: 'ellipsis',
  textTransform: 'uppercase',
  whiteSpace: 'nowrap',
};

export const cardValueStyle: React.CSSProperties = {
  color: 'var(--dv-accent, #0f172a)',
  fontVariantNumeric: 'tabular-nums',
  fontWeight: 700,
  lineHeight: 1.2,
  minWidth: 0,
  overflow: 'hidden',
  textOverflow: 'ellipsis',
  whiteSpace: 'nowrap',
};

function shortCardLayout(width: number, height: number, characters: number) {
  if (height >= SHORT_CARD_HEIGHT) {return null;}
  const row = width >= ROW_CARD_WIDTH || height < STACKED_CARD_HEIGHT;
  const valueRoom = (width - 16) * (row ? 0.55 : 1);
  const value = Math.max(9, Math.min(row ? 24 : height * 0.44, height * 0.6, valueRoom / (Math.max(1, characters) * 0.6)));
  return {
    body: {
      alignItems: row ? 'center' : undefined,
      flexDirection: row ? 'row' : 'column',
      gap: row ? 8 : 1,
      justifyContent: row ? 'space-between' : 'center',
      padding: '0 8px',
    } satisfies React.CSSProperties,
    title: { fontSize: Math.max(8, Math.min(12, height * (row ? 0.4 : 0.26))) },
    value: { flexShrink: 0, fontSize: value },
  };
}

export const CardVisual: React.FC<VisualProps> = ({ visual }) => {
  const { ref, width, height } = useMeasuredSize();
  const role = getRole(visual, CARD_VALUE_ROLES);
  const found = role ? scalarForRef(role.ref, role.data) : null;
  const value = typeof found === 'number' && Math.abs(found) >= 1e6 ? Math.round(found) : found;
  const display = formatScalar(value, role?.ref, roleFormat(visual, role?.ref) ?? undefined);
  const title = displayTitle(visual.title, visual.name);
  const short = shortCardLayout(width, height, display.length);

  return (
    <section
      ref={ref}
      className="dv-card"
      role="figure"
      aria-label={`${title}: ${display}`}
      style={cardStyle}
    >
      <div style={{ ...cardBodyStyle, ...short?.body }}>
        <div
          className="dv-card-title"
          title={title}
          style={{ ...cardTitleStyle, ...short?.title }}
        >
          {title}
        </div>
        <div
          className="dv-card-value"
          title={display}
          style={{
            ...cardValueStyle,
            fontSize: `clamp(0.75rem, ${140 / Math.max(1, display.length)}cqi, min(1.9rem, 0.88rem + 1.15vw))`,
            ...short?.value,
          }}
        >
          {display}
        </div>
      </div>
    </section>
  );
};

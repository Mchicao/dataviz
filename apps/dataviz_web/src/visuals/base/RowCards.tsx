import React from 'react';
import type { VisualProps } from './types';
import { cardStyle, cardTitleStyle, cardValueStyle } from './CardVisual';
import { roleColumn, roleLabel, tr, useChartMarks, visualSid } from './chartPrimitives';
import { formatScalar, roleFormat } from './data';
import { MUTED_OPACITY, familyRoles, isField, markSelection, textOf } from './markPrimitives';
import { displayTitle } from './title';

const MAX_CARDS = 200;

export const RowCards: React.FC<VisualProps> = (props) => {
  const { visual } = props;
  const title = displayTitle(visual.title, visual.name);
  const nameRoles = familyRoles(visual, ['row'], isField);
  const names = nameRoles.map(roleColumn);
  const values = familyRoles(visual, ['value']).map((role) => ({ column: roleColumn(role), role }));
  const count = Math.max(0, ...names.map((column) => column.length));
  const selection = markSelection(props);
  const gridRef = React.useRef<HTMLDivElement>(null);
  const sid = visualSid(visual.name);
  const interactive = Boolean(props.onDataSelect && nameRoles[0]?.ref.startsWith('field:') && count > 0);
  useChartMarks(gridRef, { hintId: `${sid}-hint`, label: title });
  return (
    <section aria-label={title} className="dv-row-cards" style={{ ...cardStyle, display: 'flex', flexDirection: 'column', gap: 4, overflow: 'auto', padding: 8 }} tabIndex={count > 1 && !interactive ? 0 : undefined}>
      {title && <h3 style={{ ...cardTitleStyle, flex: '0 0 auto', margin: 0 }} title={title}>{title}</h3>}
      <div ref={gridRef} style={{ display: 'grid', flex: '1 0 auto', gap: '6px 12px', gridTemplateColumns: 'repeat(auto-fit, minmax(96px, 1fr))' }}>
        {Array.from({ length: Math.min(count, MAX_CARDS) }, (_, row) => {
          const name = names.map((column) => textOf(column[row])).join(' · ');
          const { style, ...attrs } = selection.attrs(nameRoles[0], row, name) as { style?: React.CSSProperties };
          return (
            <div data-card-row={row} key={row} style={{ ...style, minWidth: 0, opacity: selection.muted(row) ? MUTED_OPACITY : undefined }} {...attrs}>
              <div style={{ color: 'var(--dv-card-title, #56687a)', fontSize: 12, overflowWrap: 'anywhere' }}>{name}</div>
              {values.map(({ column, role }) => {
                const text = formatScalar(column[row] ?? null, role.ref, roleFormat(visual, role.ref));
                return (
                  <div key={role.ref} style={{ ...cardValueStyle, fontSize: 18 }} title={`${roleLabel(visual, role.ref)}: ${text}`}>
                    {text}{values.length > 1 && <small style={{ fontSize: 11, fontWeight: 400 }}> {roleLabel(visual, role.ref)}</small>}
                  </div>
                );
              })}
            </div>
          );
        })}
      </div>
      {count > MAX_CARDS && <small role="note">{tr(`Mostrando ${MAX_CARDS} de ${count} tarjetas`, `Showing ${MAX_CARDS} of ${count} cards`)}</small>}
    </section>
  );
};

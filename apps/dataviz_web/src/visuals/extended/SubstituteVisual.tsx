import React from 'react';
import './summary.css';
import { TableVisual } from '../base/additionalVisuals';
import { columnForRef, formatScalar } from '../base/data';
import { displayTitle, labelOf, visualTypeName } from '../base/title';
import type { VisualProps } from '../base/types';
import { tr } from '../../uiText';

export const SubstituteVisual: React.FC<VisualProps> = ({ visual, ...props }) => {
  const columns = new Map(Object.values(visual.roles).map((role) => [role.ref, role]));
  if (columns.size > 1 && Object.entries(visual.roles).every(([key, role]) => /^value(?:_\d+)?$/.test(key) && columnForRef(role.ref, role.data).length === 1)) {
    return (
      <section aria-label={visual.title} className="dv-summary-values">
        {visual.title && visual.title !== 'multiRowCard' && <strong>{visual.title}</strong>}
        <dl>{[...columns].map(([ref, role]) => (
          <div key={ref}>
            <dt>{labelOf(visual, ref)}</dt>
            <dd>{formatScalar(columnForRef(ref, role.data)[0], ref)}</dd>
          </div>
        ))}</dl>
      </section>
    );
  }
  const name = visual.title?.startsWith('PowerApps_') ? 'Power Apps'
    : visualTypeName(displayTitle(visual.title, visual.name)) || tr('Visual personalizado', 'Custom visual');
  return [...columns.values()].some((role) => Array.isArray(role.data) && role.data.length > 0)
    ? <TableVisual {...props} visual={{ ...visual, kind: 'custom_visual', roles: Object.fromEntries(columns), title: tr(`${name} · Datos`, `${name} · Data`) }} />
    : <p className="dv-visual-data-unavailable" role="note" style={{ margin: 0, textAlign: 'center' }}>{name}{tr(': visual no disponible. Es un visual personalizado sin equivalente.', ': visual not available. It is a custom visual with no equivalent.')}</p>;
};

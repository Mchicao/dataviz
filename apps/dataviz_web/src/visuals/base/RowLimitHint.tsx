import React from 'react';
import { tr, uiLang } from '../../uiText';

export function RowLimitHint({ rows, children }: { rows: number; children: React.ReactNode }) {
  const count = rows.toLocaleString(uiLang() === 'en' ? 'en-US' : 'es');
  const hint = tr(`Mostrando las primeras ${count} filas`, `Showing the first ${count} rows`);
  return (
    <div className="dv-row-limited" style={{ display: 'flex', flexDirection: 'column', height: '100%', minHeight: 0, minWidth: 0 }}>
      <div style={{ flex: '1 1 0', minHeight: 0 }}>{children}</div>
      <small role="note" style={{ color: '#607184', fontSize: 11, lineHeight: 1.3, overflow: 'hidden', padding: '1px 6px', textAlign: 'right', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={hint}>
        {hint}
      </small>
    </div>
  );
}

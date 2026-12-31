import React from 'react';
import './base.css';

export function PaneSkeleton({
  label,
  rows = 4,
  className = 'dv-right-pane-body',
}: {
  label: string;
  rows?: number;
  className?: string;
}): React.JSX.Element {
  return (
    <div aria-busy="true" className={`${className} dv-skel-stack`} data-skeleton="pane" style={{ padding: 12 }}>
      <p className="dv-skel-sr" role="status">{label}</p>
      <span aria-hidden="true" className="dv-skel dv-skel-text dv-skel-w-md" />
      {Array.from({ length: rows }, (_, idx) => (
        <span
          aria-hidden="true"
          className={idx % 2 === 0 ? 'dv-skel dv-skel--soft' : 'dv-skel dv-skel--soft dv-skel-text dv-skel-w-lg'}
          key={idx}
          style={idx % 2 === 0 ? { height: 32 } : undefined}
        />
      ))}
    </div>
  );
}

export function UploadFormSkeleton({ label }: { label: string }): React.JSX.Element {
  return (
    <div aria-busy="true" className="dv-skel-stack" data-skeleton="upload-form" style={{ marginTop: 12 }}>
      <p className="dv-skel-sr" role="status">{label}</p>
      <span aria-hidden="true" className="dv-skel dv-skel-text dv-skel-w-lg" />
      <span aria-hidden="true" className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-md" />
      <span aria-hidden="true" className="dv-skel dv-skel-text dv-skel-sub-bar" />
      <span aria-hidden="true" className="dv-skel dv-skel--soft" style={{ height: 44 }} />
      <span aria-hidden="true" className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-md" />
      <span aria-hidden="true" className="dv-skel dv-skel-btn--lg" />
    </div>
  );
}

export function AuthCardSkeleton({ label }: { label: string }): React.JSX.Element {
  return (
    <section aria-busy="true" className="dv-auth" data-skeleton="auth-card">
      <p className="dv-auth-status" role="status">{label}</p>
      <div aria-hidden="true" className="dv-skel-stack" style={{ marginTop: 12 }}>
        <span className="dv-skel dv-skel-heading dv-skel-w-md" />
        <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-xl" />
        <span className="dv-skel" style={{ height: 44 }} />
      </div>
    </section>
  );
}

export function AnalysisResultSkeleton({ kind }: { kind: 'query' | 'agent' | 'knowledge' | 'open' }): React.JSX.Element {
  if (kind === 'knowledge') {
    return (
      <section aria-hidden="true" className="dv-skel-card" data-skeleton="analysis-knowledge">
        <span className="dv-skel dv-skel-heading dv-skel-page-title" style={{ marginBottom: 0 }} />
        {[0, 1, 2].map((item) => (
          <div className="dv-skel-card" key={item}>
            <span className="dv-skel dv-skel-text dv-skel-w-md" />
            <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-xl" />
            <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-lg" />
          </div>
        ))}
      </section>
    );
  }
  return (
    <section aria-hidden="true" className="dv-skel-card" data-skeleton={`analysis-${kind}`}>
      {kind === 'agent' && (
        <>
          <span className="dv-skel dv-skel-heading dv-skel-sub-bar" />
          <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-xl" />
          <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-lg" />
        </>
      )}
      <span className="dv-skel dv-skel-title-bar" />
      <div className="dv-skel-stack">
        {[0, 1, 2, 3, 4].map((row) => (
          <div className="dv-skel-table-row" key={row}>
            <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-lg" />
            <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-md" />
            <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-md" />
          </div>
        ))}
      </div>
    </section>
  );
}

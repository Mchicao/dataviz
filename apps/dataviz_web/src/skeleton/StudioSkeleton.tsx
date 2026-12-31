import React from 'react';
import { VisualKindSkeleton } from './ViewerSkeleton';
import './base.css';
import './studio.css';

export function StudioSkeleton({
  label,
  projectName,
  collapsedPanes = ['filters', 'agent'],
  embeddedNav = false,
  remoteTestId,
}: {
  label: string;
  projectName?: string;
  collapsedPanes?: readonly string[];
  embeddedNav?: boolean;
  remoteTestId?: string;
}): React.JSX.Element {
  const collapsed = new Set(collapsedPanes);
  const panes = ['visual', 'filters', 'data', 'agent'] as const;
  return (
    <main aria-busy="true" className="dv-authoring-shell dv-runtime-loading dv-skel-studio" data-skeleton="studio" role="status" tabIndex={-1}>
      <span className="dv-skel-sr" data-testid={remoteTestId}>{label}</span>
      <header className="dv-skel-studio-header">
        <div className="dv-skel-studio-brand">DataVIZ</div>
        <div aria-hidden="true" className="dv-skel-row">
          <span className="dv-skel dv-skel-btn--sm" />
          <span className="dv-skel dv-skel--soft dv-skel-btn--sm" />
          <span className="dv-skel dv-skel--soft dv-skel-btn--sm" />
        </div>
        <div aria-hidden="true" className="dv-skel-row">
          <span className="dv-skel dv-skel--soft dv-skel-btn--sm" style={{ width: 58 }} />
          <span className="dv-skel dv-skel--soft dv-skel-btn--sm" style={{ width: 58 }} />
        </div>
        <div className="dv-skel-row">
          {projectName ? <strong>{projectName}</strong> : <span aria-hidden="true" className="dv-skel dv-skel-title-bar" />}
        </div>
        <div aria-hidden="true" className="dv-skel-row" style={{ marginLeft: 'auto' }}>
          {!embeddedNav && <span className="dv-skel dv-skel--soft dv-skel-btn" />}
          <span className="dv-skel dv-skel-btn" />
          <span className="dv-skel dv-skel--soft dv-skel-btn--sm" />
        </div>
      </header>
      <div aria-hidden="true" className="dv-skel-studio-body">
        <div className="dv-skel-studio-canvas-wrap">
          <div className="dv-skel-studio-canvas">
            <div className="dv-skel-kpi-row">
              {[0, 1, 2, 3].map((item) => <div className="dv-skel-card" key={item}><VisualKindSkeleton kind="kpi" /></div>)}
            </div>
            <div className="dv-skel-chart-row">
              <div className="dv-skel-card"><VisualKindSkeleton kind="bar" /></div>
              <div className="dv-skel-card"><VisualKindSkeleton kind="table" /></div>
            </div>
          </div>
        </div>
        <div className="dv-skel-studio-panes">
          {panes.map((pane) => (
            collapsed.has(pane) ? (
              <div className="dv-skel-studio-strip" key={pane}>
                <span className="dv-skel dv-skel--soft" style={{ height: 14, width: 14 }} />
                <span className="dv-skel dv-skel--soft" style={{ height: 64, width: 10 }} />
              </div>
            ) : (
              <div className={pane === 'visual' ? 'dv-skel-studio-pane dv-skel-studio-pane--inspector' : 'dv-skel-studio-pane'} key={pane}>
                <span className="dv-skel dv-skel-text dv-skel-w-md" />
                <span className="dv-skel dv-skel--soft" style={{ height: 32 }} />
                <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-lg" />
                <span className="dv-skel dv-skel--soft" style={{ height: 32 }} />
                <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-md" />
                <span className="dv-skel dv-skel--soft" style={{ height: 32 }} />
              </div>
            )
          ))}
        </div>
      </div>
      <div aria-hidden="true" className="dv-skel-studio-footer">
        <div className="dv-skel-row">
          <span className="dv-skel dv-skel-text dv-skel-tab" />
          <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-tab" />
        </div>
        <div className="dv-skel-row">
          <span className="dv-skel dv-skel--soft" style={{ height: 22, width: 22 }} />
          <span className="dv-skel dv-skel--soft" style={{ height: 6, width: 84 }} />
          <span className="dv-skel dv-skel--soft" style={{ height: 22, width: 32 }} />
        </div>
      </div>
    </main>
  );
}

export function PublicationSkeleton({ label }: { label: string }): React.JSX.Element {
  return (
    <section aria-busy="true" className="dv-ws" data-skeleton="publication">
      <p className="dv-ws-visually-hidden" role="status">{label}</p>
      <header aria-hidden="true" className="dv-ws-row dv-ws-between">
        <span className="dv-skel dv-skel-heading dv-skel-page-title" style={{ marginBottom: 0 }} />
        <span className="dv-skel dv-skel--soft dv-skel-btn" />
      </header>
      <div aria-hidden="true" className="dv-skel-stack" style={{ marginTop: 12 }}>
        <div className="dv-skel-card">
          <span className="dv-skel dv-skel-text dv-skel-w-sm" />
          <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-lg" />
          <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-md" />
        </div>
        <div className="dv-skel-card">
          <span className="dv-skel dv-skel-text dv-skel-w-sm" />
          <span className="dv-skel dv-skel--soft" style={{ height: 36 }} />
          <span className="dv-skel dv-skel--soft dv-skel-btn" />
        </div>
      </div>
    </section>
  );
}

export function ProjectPageSkeleton({ review, label }: { review: boolean; label: string }): React.JSX.Element {
  return (
    <div aria-busy="true" data-skeleton="project-page">
      <nav aria-hidden="true" className="dv-skel-project-nav">
        <span className="dv-skel dv-skel-text dv-skel-tab" />
        <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-sub-bar" />
        <div className="dv-skel-project-nav-end">
          <span className="dv-skel dv-skel--soft dv-skel-btn" />
          <span className="dv-skel dv-skel--soft dv-skel-btn" />
        </div>
      </nav>
      {review ? <PublicationSkeleton label={label} /> : <StudioSkeleton embeddedNav label={label} />}
    </div>
  );
}

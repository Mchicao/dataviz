import React from 'react';
import { VisualKindSkeleton } from '../../skeleton/ViewerSkeleton';
import '../../skeleton/base.css';

export function MigrationBodySkeleton({ label }: { label: string }): React.JSX.Element {
  return (
    <div aria-busy="true" data-skeleton="migration">
      <p className="dv-skel-sr" role="status">{label}</p>
      <div aria-hidden="true" className="migration-disclosure">
        <span className="dv-skel dv-skel-text" style={{ background: '#d7e2ec', width: 'min(420px, 85%)' }} />
      </div>
      <div aria-hidden="true" className="migration-toolbar">
        <div className="migration-source-switch">
          <span className="dv-skel dv-skel-btn--lg" style={{ background: '#d7e2ec', border: '1px solid #c8d5e2', width: 92 }} />
          <span className="dv-skel dv-skel-btn--lg" style={{ background: '#fff', border: '1px solid #c8d5e2', width: 88 }} />
        </div>
        <span className="dv-skel dv-skel-btn--lg" style={{ background: '#fff', border: '1px solid #c8d5e2', width: 156 }} />
        <span className="dv-skel dv-skel-btn--lg" style={{ background: '#fff', border: '1px solid #c8d5e2', width: 148 }} />
        <span className="dv-skel dv-skel-btn--lg" style={{ background: '#fff', border: '1px solid #c8d5e2', width: 112 }} />
        <span className="dv-skel dv-skel-btn--lg migration-view-control" style={{ background: '#fff', border: '1px solid #c8d5e2', width: 164 }} />
      </div>
      <main aria-hidden="true" id="migration-content" tabIndex={-1}>
        <div className="migration-comparison">
          <section className="migration-source">
            <header className="migration-panel-heading">
              <span className="dv-skel dv-skel-title-bar" />
              <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-page-title" style={{ marginBottom: 0, marginTop: 8 }} />
            </header>
            <div className="migration-source-report">
              <div className="migration-source-menubar">
                <span className="dv-skel dv-skel-text dv-skel-sub-bar" style={{ opacity: 0.45 }} />
              </div>
              <div className="migration-source-sheet">
                <span className="dv-skel dv-skel-heading dv-skel-title-bar" />
                <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-sub-bar" style={{ marginBlock: 12 }} />
                <div className="dv-skel-table-rows">
                  {[0, 1, 2, 3].map((row) => (
                    <div className="dv-skel-table-row" key={row}>
                      <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-md" />
                      <span className="dv-skel" style={{ height: 22 }} />
                      <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-md" />
                    </div>
                  ))}
                </div>
              </div>
              <div className="migration-source-page">
                <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-sub-bar" />
              </div>
            </div>
          </section>
          <section className="migration-destination">
            <header className="migration-panel-heading">
              <span className="dv-skel dv-skel-title-bar" />
              <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-page-title" style={{ marginBottom: 0, marginTop: 8 }} />
            </header>
            <div className="dv-viewer-zoom" style={{ background: '#e2e9f0', border: '1px solid #c8d5e2', height: 428 }}>
              <div className="dv-skel-stack" style={{ flex: 1, padding: 16 }}>
                <div className="dv-skel-card"><VisualKindSkeleton kind="kpi" /></div>
                <div className="dv-skel-card" style={{ flex: 1 }}><VisualKindSkeleton kind="bar" /></div>
              </div>
              <div className="dv-viewer-zoom-bar" style={{ padding: '4px 12px' }}>
                <span />
                <div className="dv-viewer-zoom-controls">
                  <span className="dv-skel dv-skel--soft" style={{ height: 22, width: 22 }} />
                  <span className="dv-skel dv-skel--soft" style={{ height: 6, width: 84 }} />
                  <span className="dv-skel dv-skel--soft" style={{ height: 22, width: 32 }} />
                </div>
              </div>
            </div>
          </section>
        </div>
        <section className="migration-evidence">
          <span className="dv-skel dv-skel-heading dv-skel-page-title" />
          <div className="migration-table-scroll">
            <table>
              <tbody>
                {[0, 1, 2, 3].map((row) => (
                  <tr key={row}>
                    <th><span className="dv-skel dv-skel-text dv-skel-tab" /></th>
                    <td><span className="dv-skel dv-skel--soft dv-skel-text dv-skel-sub-bar" /></td>
                    <td><span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-lg" /></td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </section>
      </main>
    </div>
  );
}

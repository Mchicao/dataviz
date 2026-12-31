import React from 'react';
import { VisualKindSkeleton } from '../../skeleton/ViewerSkeleton';
import '../../skeleton/base.css';

export function MigrationBodySkeleton({ label }: { label: string }): React.JSX.Element {
  return (
    <div aria-busy="true" data-skeleton="migration">
      <p className="dv-skel-sr" role="status">{label}</p>
      <main aria-hidden="true" id="migration-content" tabIndex={-1}>
        <section className="migration-container migration-demo-section">
          <div className="migration-section-head">
            <div>
              <span className="dv-skel dv-skel-heading dv-skel-title-bar" style={{ background: '#ead9c8' }} />
              <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-page-title" style={{ background: '#f2e6da', marginTop: 8 }} />
            </div>
          </div>
          <div className="migration-toolbar">
            <div className="migration-segment">
              <span className="dv-skel dv-skel-btn--lg" style={{ background: '#ead9c8', width: 92 }} />
              <span className="dv-skel dv-skel-btn--lg" style={{ background: '#fff', width: 88 }} />
            </div>
            <span className="dv-skel dv-skel-btn--lg" style={{ background: '#fff', border: '1px solid #ead9c8', width: 156 }} />
            <span className="dv-skel dv-skel-btn--lg" style={{ background: '#fff', border: '1px solid #ead9c8', width: 156 }} />
            <span className="dv-skel dv-skel-btn--lg" style={{ background: '#fff', border: '1px solid #ead9c8', width: 112 }} />
            <span className="dv-skel dv-skel-btn--lg migration-view-toggle" style={{ background: '#fff', border: '1px solid #ead9c8', width: 184 }} />
          </div>
          <div className="migration-comparison">
            <section className="migration-panel migration-source">
              <header className="migration-panel-heading">
                <span className="dv-skel dv-skel-title-bar" style={{ background: '#ead9c8' }} />
              </header>
              <div className="migration-source-report">
                <div className="migration-source-menubar">
                  <span className="dv-skel dv-skel-text dv-skel-sub-bar" style={{ opacity: 0.45 }} />
                </div>
                <div className="migration-source-sheet">
                  <span className="dv-skel dv-skel-heading dv-skel-title-bar" />
                  <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-sub-bar" style={{ marginBlock: 14 }} />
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
            <section className="migration-panel migration-destination">
              <header className="migration-panel-heading">
                <span className="dv-skel dv-skel-title-bar" style={{ background: '#ead9c8' }} />
              </header>
              <div className="dv-viewer-zoom" style={{ background: '#f6ede4', height: 444 }}>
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
        </section>
        <section className="migration-container migration-mappings">
          <span className="dv-skel dv-skel-heading dv-skel-page-title" style={{ background: '#ead9c8', marginBottom: 14 }} />
          <div className="migration-table-scroll">
            <table className="migration-translation-table">
              <tbody>
                {[0, 1, 2].map((row) => (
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

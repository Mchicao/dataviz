import React from 'react';
import './base.css';

const BARS = ['48%', '78%', '62%', '90%', '56%', '72%'];
const FOUR = [0, 1, 2, 3];
const S = (cls: string, style?: React.CSSProperties, key?: number) => (
  <span aria-hidden="true" className={`dv-skel ${cls}`} key={key} style={style} />
);
const T = (cls: string) => S(`dv-skel--soft dv-skel-text ${cls}`);

export function VisualKindSkeleton({
  kind,
  title,
  showTitle = true,
  statusText,
}: {
  kind: string;
  title?: string;
  showTitle?: boolean;
  statusText?: string;
}): React.JSX.Element {
  const status = statusText ? <span className="dv-skel-sr" role="status">{statusText}</span> : null;
  if (kind === 'slicer') {
    return <div aria-busy="true" className="dv-skel-row" data-skeleton-kind={kind} style={{ height: '100%' }}>{status}{S('dv-skel-text dv-skel-w-sm')}{S('dv-skel--soft dv-skel-btn--sm', { flex: 1 })}</div>;
  }
  const kpi = kind === 'card' || kind === 'kpi';
  const plain = kind === 'text_box' || kind === 'shape';
  const body = kpi ? <>{S('dv-skel-kpi-num')}{T('dv-skel-w-sm')}</>
    : kind === 'table' || kind === 'matrix' ? <div aria-hidden="true" className="dv-skel-stack">{FOUR.map((r) => <div className="dv-skel-table-row" key={r}>{r ? T('dv-skel-w-lg') : S('dv-skel-text')}{r ? T('dv-skel-w-md') : S('dv-skel-text')}{r ? T('dv-skel-w-md') : S('dv-skel-text')}</div>)}</div>
    : /^(?:pie|donut|gauge|radial)$/.test(kind) ? <div aria-hidden="true" className="dv-skel-radial"><span className="dv-skel-ring" /><div className="dv-skel-stack" style={{ maxWidth: 110 }}>{T('dv-skel-w-xl')}{T('dv-skel-w-lg')}{T('dv-skel-w-md')}</div></div>
    : /^(?:line|area|scatter)$/.test(kind) ? <div aria-hidden="true" className="dv-skel-line">{['dv-skel-w-xl', 'dv-skel-w-lg', 'dv-skel-w-md'].map((w, i) => S(`dv-skel--soft ${w}`, { height: 4 }, i))}</div>
    : /^(?:map|filled_map|treemap|image)$/.test(kind) ? S('dv-skel--soft', { flex: 1, minHeight: 48 })
    : plain ? <>{T('dv-skel-w-lg')}{T('dv-skel-w-md')}</>
    : <div aria-hidden="true" className="dv-skel-bars">{BARS.map((height, i) => S('dv-skel--soft', { height }, i))}</div>;

  return (
    <div aria-busy="true" className={kpi ? 'dv-skel-visual dv-skel-visual--kpi' : 'dv-skel-visual'} data-skeleton-kind={kind}>
      {status}
      {!plain && showTitle && (title ? <strong>{title}</strong> : S('dv-skel-text dv-skel-w-md'))}
      {body}
    </div>
  );
}

export function ViewerSkeleton({
  shell = true,
  label,
  reportName,
  containerRef,
}: {
  shell?: boolean;
  label: string;
  reportName?: string;
  containerRef?: React.RefObject<HTMLElement | null>;
}): React.JSX.Element {
  const cleanName = reportName?.replace(/\.(?:twbx?|pbi[xpt])$/i, '').trim() ?? '';
  const sheet = (
    <div aria-hidden="true" className="dv-skel-sheet">
      <div className="dv-skel-kpi-row">{FOUR.map((i) => <div className="dv-skel-card" key={i}><VisualKindSkeleton kind="kpi" /></div>)}</div>
      <div className="dv-skel-chart-row"><div className="dv-skel-card"><VisualKindSkeleton kind="bar" /></div><div className="dv-skel-card"><VisualKindSkeleton kind="line" /></div></div>
      <div className="dv-skel-bottom-row"><div className="dv-skel-card"><VisualKindSkeleton kind="donut" /></div><div className="dv-skel-card"><VisualKindSkeleton kind="table" /></div></div>
    </div>
  );

  return (
    <main aria-busy="true" className={shell ? 'dv-runtime dv-runtime--shell dv-runtime-loading' : 'dv-runtime dv-runtime-loading'} data-skeleton={shell ? 'viewer-shell' : 'viewer'} ref={containerRef} role="status" tabIndex={-1}>
      <span className="dv-skel-sr">{label}</span>
      {shell ? (
        <>
          <header className="dv-report-bar">
            <div className="dv-report-heading"><div aria-hidden="true" className="dv-skel dv-skel-title-bar" />{cleanName ? <span title={cleanName}>{cleanName}</span> : T('dv-skel-sub-bar')}</div>
            <div aria-hidden="true" className="dv-report-toolbar">{S('dv-skel-btn')}{S('dv-skel-btn')}</div>
          </header>
          <div className="dv-skel-stage">{sheet}</div>
          <div aria-hidden="true" className="dv-viewer-zoom-bar" style={{ padding: '4px 12px' }}>
            <div className="dv-skel-row">{S('dv-skel-text dv-skel-tab')}{T('dv-skel-tab')}</div>
            <div className="dv-viewer-zoom-controls">{S('dv-skel--soft', { height: 6, width: 84 })}{S('dv-skel--soft', { height: 22, width: 32 })}</div>
          </div>
        </>
      ) : (
        <>
          <div aria-hidden="true" className="dv-report-status">{cleanName ? <strong>{cleanName}</strong> : S('dv-skel-text dv-skel-sub-bar', { marginRight: 'auto' })}{T('dv-skel-tab')}</div>
          <div aria-hidden="true" className="dv-report-toolbar">{S('dv-skel-btn')}{S('dv-skel-btn')}</div>
          <div aria-hidden="true" className="dv-page">{S('dv-skel-heading dv-skel-page-title')}{sheet}</div>
        </>
      )}
    </main>
  );
}

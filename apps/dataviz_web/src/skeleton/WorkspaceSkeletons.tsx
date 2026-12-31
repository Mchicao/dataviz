import React from 'react';
import './base.css';

export function WorkspaceTableSkeleton({
  columns,
  rows = 4,
  label,
}: {
  columns: readonly string[];
  rows?: number;
  label?: string;
}): React.JSX.Element {
  return (
    <>
      {label && <p className="dv-ws-visually-hidden" role="status">{label}</p>}
      <div aria-hidden="true" className="dv-ws-table" data-skeleton="workspace-table">
        <table>
          <thead>
            <tr>{columns.map((heading) => <th key={heading} scope="col">{heading}</th>)}</tr>
          </thead>
          <tbody>
            {Array.from({ length: rows }, (_, row) => (
              <tr key={row}>
                <th scope="row">
                  <div className="dv-skel-stack" style={{ gap: 6 }}>
                    <span className="dv-skel dv-skel-text dv-skel-w-lg" />
                    <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-md" />
                  </div>
                </th>
                {columns.slice(1, -1).map((col) => (
                  <td key={col}><span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-md" /></td>
                ))}
                <td className="dv-ws-actions">
                  <div className="dv-skel-row">
                    <span className="dv-skel dv-skel--soft dv-skel-text" style={{ width: 44 }} />
                    <span className="dv-skel dv-skel--soft dv-skel-text" style={{ width: 40 }} />
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </>
  );
}

export function WorkspaceCatalogSkeletonContent({
  locale,
  label,
}: {
  locale: 'en' | 'es';
  label: string;
}): React.JSX.Element {
  const columns = locale === 'es'
    ? ['Proyecto', 'Publicado', 'Borrador', 'Tu acceso', 'Acciones']
    : ['Project', 'Published', 'Draft', 'Access', 'Actions'];
  return (
    <>
      <p className="dv-ws-visually-hidden" role="status">{label}</p>
      <header aria-hidden="true" className="dv-ws-row dv-ws-between">
        <span className="dv-skel dv-skel-heading dv-skel-page-title" style={{ marginBottom: 0 }} />
        <div className="dv-ws-row">
          <span className="dv-skel dv-skel-btn" />
          <span className="dv-skel dv-skel--soft dv-skel-btn" />
        </div>
      </header>
      <WorkspaceTableSkeleton columns={columns} rows={4} />
    </>
  );
}

export function WorkspaceCatalogSkeleton({
  locale,
  label,
}: {
  locale: 'en' | 'es';
  label: string;
}): React.JSX.Element {
  return (
    <section aria-busy="true" className="dv-ws" data-skeleton="workspace-catalog">
      <WorkspaceCatalogSkeletonContent label={label} locale={locale} />
    </section>
  );
}

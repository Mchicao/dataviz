import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react';
import type { AuthController } from '../auth/controller';
import { findProjectName, readProjectAccess } from './projectAccess';
import type { ProjectAccess } from './projectAccess';
import type { WorkspaceApi } from '../workspaces/api';

const AuthoringEntry = lazy(() => import('../authoring/AuthoringEntry'));
const AgentProposals = lazy(() => import('../authoring/AgentProposals'));
const PublicationPage = lazy(() => import('./PublicationPage'));
const ImportPanel = lazy(() => import('../connections/ImportPanel'));

export default function ProjectPage({ api, controller, apiBase, projectId, review, locale, epoch }: {
  api: WorkspaceApi; controller: AuthController; apiBase: string; projectId: string; review: boolean; locale: 'en' | 'es'; epoch: number;
}) {
  const [access, setAccess] = useState<ProjectAccess>();
  const [name, setName] = useState<string>();
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [importing, setImporting] = useState(false);
  const [importBusy, setImportBusy] = useState(false);
  const [draft, setDraft] = useState({ revision: 0, connections: false });
  const editor = useRef<HTMLDivElement>(null);
  const getAccessToken = useCallback(async () => await controller.getAccessToken() ?? '', [controller]);
  const fetchReview = useCallback((path: string, init?: RequestInit) => controller.fetch(`${apiBase}${path}`, init), [controller, apiBase]);
  useEffect(() => {
    const pending = new AbortController();
    setFailed(false);
    void readProjectAccess(controller.fetch, apiBase, projectId, pending.signal).then((value) => {
      if (!pending.signal.aborted) { setAccess(value); }
    }).catch(() => { if (!pending.signal.aborted) { setFailed(true); } });
    return () => pending.abort();
  }, [controller, apiBase, projectId, attempt]);
  useEffect(() => {
    if (!access) { return; }
    if (access.projectName) { setName(access.projectName); return; }
    const pending = new AbortController();
    void findProjectName(api, projectId, pending.signal).then((value) => {
      if (!pending.signal.aborted) { setName(value); }
    }).catch(() => { if (!pending.signal.aborted) { setName(''); } });
    return () => pending.abort();
  }, [access, api, projectId]);
  useEffect(() => { if (draft.revision > 0) { editor.current?.focus(); } }, [draft.revision]);
  if (failed) {
    return <div role="alert"><p>{locale === 'es' ? 'El proyecto no está disponible o no tienes acceso.' : 'The project is unavailable or access was denied.'}</p>
      <button type="button" onClick={() => setAttempt((value) => value + 1)}>{locale === 'es' ? 'Reintentar' : 'Retry'}</button></div>;
  }
  if (!access) { return <p role="status">{locale === 'es' ? 'Cargando permisos del proyecto…' : 'Loading project access…'}</p>; }
  const reviewer = access.permissions.includes('request_publish') || access.permissions.includes('publish') || access.permissions.includes('revert');
  const canAuthor = access.permissions.includes('author');
  const projectHref = `/app/projects/${encodeURIComponent(projectId)}`;
  return <>
    <nav className="dv-saas-project-nav" aria-label={locale === 'es' ? 'Proyecto' : 'Project'}>
      <a href={projectHref} aria-current={review ? undefined : 'page'}>{locale === 'es' ? 'Editor' : 'Editor'}</a>
      {reviewer && <a href={`${projectHref}/publication`} aria-current={review ? 'page' : undefined}>{locale === 'es' ? 'Revisión de publicación' : 'Publication review'}</a>}
      {canAuthor && !review && !importing && <Suspense fallback={null}>
        <AgentProposals projectId={projectId} fetchReview={fetchReview} principalId={access.principal.id} locale={locale}
          onApplied={() => setDraft(({ revision }) => ({ revision: revision + 1, connections: false }))} />
      </Suspense>}
      {canAuthor && <button type="button" aria-haspopup="dialog" aria-expanded={importing} onClick={(event) => {
        event.currentTarget.focus();
        setImporting((open) => importBusy || !open);
      }}>{locale === 'es' ? 'Importar dashboard' : 'Import dashboard'}</button>}
    </nav>
    {importing && <Suspense fallback={<p role="status">{locale === 'es' ? 'Cargando…' : 'Loading…'}</p>}>
      <ImportPanel apiBaseUrl={apiBase} projectId={projectId} projectHref={projectHref} projectsHref="/app" fetchImpl={controller.fetch} getAccessToken={getAccessToken}
        canManageConnections={access.permissions.includes('manage_connections')} locale={locale} onBusyChange={setImportBusy} onClose={() => setImporting(false)}
        onOpenDraft={(connections) => {
          setImporting(false);
          setDraft(({ revision }) => ({ revision: revision + 1, connections }));
        }} />
    </Suspense>}
    <Suspense fallback={<p role="status">{locale === 'es' ? 'Cargando proyecto…' : 'Loading project…'}</p>}>
      {review ? <PublicationPage controller={controller} apiBase={apiBase} projectId={projectId} access={access} epoch={epoch} locale={locale} />
        : canAuthor ? <div ref={editor} role="region" aria-label="Editor" tabIndex={-1} inert={importBusy}><AuthoringEntry key={draft.revision} headerNavigation={<></>} openConnections={draft.connections} projectName={name} onImportDashboard={() => setImporting(true)} remote={{ endpoint: apiBase, projectId, fetchImpl: controller.fetch, getAccessToken, principal: access.principal, sessionEpoch: epoch,
          viewerHref: (versionId) => `/app/view?version=${encodeURIComponent(versionId)}&project=${encodeURIComponent(projectId)}` }} permissions={access.permissions} /></div>
        : <p role="status">{locale === 'es' ? 'No tienes permiso de edición. Abre la versión publicada desde el catálogo.' : 'You cannot edit this project. Open its published version from the catalog.'}</p>}
    </Suspense>
  </>;
}

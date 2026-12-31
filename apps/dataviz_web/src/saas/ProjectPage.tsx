import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react';
import type { AuthController } from '../auth/controller';
import { findProjectName, readProjectAccess } from './projectAccess';
import type { ProjectAccess } from './projectAccess';
import { pendingImportKey, readPendingImport } from '../connections/pendingImport';
import { hasUnsavedEdits } from '../unsavedEdits';
import { PaneSkeleton } from '../skeleton/RouteSkeletons';
import { ProjectPageSkeleton, PublicationSkeleton, StudioSkeleton } from '../skeleton/StudioSkeleton';
import type { WorkspaceApi } from '../workspaces/api';

const AuthoringEntry = lazy(() => import('../authoring/AuthoringEntry'));
const AgentProposals = lazy(() => import('../authoring/AgentProposals'));
const PublicationPage = lazy(() => import('./PublicationPage'));
const ImportPanel = lazy(() => import('../connections/ImportPanel'));
const PowerBiDownload = lazy(() => import('../connections/PowerBiDownload'));

export default function ProjectPage({ api, controller, apiBase, projectId, review, locale, epoch }: {
  api: WorkspaceApi; controller: AuthController; apiBase: string; projectId: string; review: boolean; locale: 'en' | 'es'; epoch: number;
}) {
  const [access, setAccess] = useState<ProjectAccess>();
  const [name, setName] = useState<string>();
  const [nameLookupFailed, setNameLookupFailed] = useState(false);
  const [nameAttempt, setNameAttempt] = useState(0);
  const [failure, setFailure] = useState<{ status?: number } | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [importing, setImporting] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [importBusy, setImportBusy] = useState(false);
  const [draft, setDraft] = useState({ revision: 0, connections: false });
  const editor = useRef<HTMLDivElement>(null);
  const outdated = useRef(false);
  const closeImport = (connections = false) => {
    setImporting(false);
    if (outdated.current && !hasUnsavedEdits()) {
      outdated.current = false;
      setDraft(({ revision }) => ({ revision: revision + 1, connections }));
    }
  };
  const getAccessToken = useCallback(async () => await controller.getAccessToken() ?? '', [controller]);
  const fetchReview = useCallback((path: string, init?: RequestInit) => controller.fetch(`${apiBase}${path}`, init), [controller, apiBase]);
  useEffect(() => {
    const pending = new AbortController();
    setFailure(null);
    void readProjectAccess(controller.fetch, apiBase, projectId, pending.signal).then((value) => {
      if (!pending.signal.aborted) { setAccess(value); }
    }).catch((error: unknown) => {
      if (!pending.signal.aborted) { setFailure({ status: typeof error === 'object' && error !== null && 'status' in error && typeof error.status === 'number' ? error.status : undefined }); }
    });
    return () => pending.abort();
  }, [controller, apiBase, projectId, attempt]);
  useEffect(() => {
    if (!access) { return; }
    if (access.projectName) {
      setName(access.projectName);
      setNameLookupFailed(false);
      return;
    }
    const pending = new AbortController();
    setNameLookupFailed(false);
    void findProjectName(api, projectId, pending.signal).then((value) => {
      if (pending.signal.aborted) { return; }
      if (value) {
        setName(value);
        setNameLookupFailed(false);
      } else {
        setName(projectId);
        setNameLookupFailed(true);
      }
    }).catch(() => {
      if (pending.signal.aborted) { return; }
      console.warn('Failed to resolve project name', { projectId });
      setName(projectId);
      setNameLookupFailed(true);
    });
    return () => pending.abort();
  }, [access, api, projectId, nameAttempt]);
  useEffect(() => {
    if (access?.permissions.includes('author') && !review && readPendingImport(pendingImportKey(access.principal, projectId))) { setImporting(true); }
  }, [access, projectId, review]);
  useEffect(() => { if (draft.revision > 0) { editor.current?.focus(); } }, [draft.revision]);
  if (failure) {
    const status = failure.status;
    const retry = status === undefined || status === 429 || status >= 500;
    const message = status === 429
      ? (locale === 'es' ? 'Se hicieron demasiadas solicitudes en poco tiempo. Espera un minuto.' : 'Too many requests were made in a short time. Wait a minute.')
      : retry ? (locale === 'es' ? 'El servicio no está disponible en este momento.' : 'The service is unavailable right now.')
        : (locale === 'es' ? 'El proyecto no está disponible o no tienes acceso.' : 'The project is unavailable or access was denied.');
    return <div role="alert"><p>{message}</p>
      {retry && <button type="button" onClick={() => setAttempt((value) => value + 1)}>{locale === 'es' ? 'Reintentar' : 'Retry'}</button>}</div>;
  }
  if (!access) {
    return <ProjectPageSkeleton label={locale === 'es' ? 'Cargando permisos del proyecto…' : 'Loading project access…'} review={review} />;
  }
  const reviewer = access.permissions.includes('request_publish') || access.permissions.includes('publish') || access.permissions.includes('revert');
  const canAuthor = access.permissions.includes('author');
  const projectHref = `/app/projects/${encodeURIComponent(projectId)}`;
  return <>
    <nav className="dv-saas-project-nav" aria-label={locale === 'es' ? 'Proyecto' : 'Project'}>
      <a href={projectHref} aria-current={review ? undefined : 'page'}>{locale === 'es' ? 'Editor' : 'Editor'}</a>
      {reviewer && <a href={`${projectHref}/publication`} aria-current={review ? 'page' : undefined}>{locale === 'es' ? 'Revisión de publicación' : 'Publication review'}</a>}
      {canAuthor && !review && !importing && <Suspense fallback={null}>
        <AgentProposals projectId={projectId} fetchReview={fetchReview} principalId={access.principal.id} locale={locale}
          onApplied={() => { if (!hasUnsavedEdits()) { setDraft(({ revision }) => ({ revision: revision + 1, connections: false })); } }} />
      </Suspense>}
      {canAuthor && !review && <button type="button" aria-haspopup="dialog" aria-expanded={exporting} onClick={(event) => {
        event.currentTarget.focus();
        setExporting((open) => !open);
      }}>{locale === 'es' ? 'Descargar para Power BI' : 'Download for Power BI'}</button>}
      {canAuthor && <button type="button" aria-haspopup="dialog" aria-expanded={importing} onClick={(event) => {
        event.currentTarget.focus();
        if (!importing) { setImporting(true); } else if (!importBusy) { closeImport(); }
      }}>{locale === 'es' ? 'Importar dashboard' : 'Import dashboard'}</button>}
    </nav>
    {exporting && <Suspense fallback={<PaneSkeleton className="dv-ws" label={locale === 'es' ? 'Cargando…' : 'Loading…'} rows={3} />}>
      <PowerBiDownload apiBaseUrl={apiBase} projectId={projectId} fetchImpl={controller.fetch} locale={locale} onClose={() => setExporting(false)} />
    </Suspense>}
    {importing && <Suspense fallback={<PaneSkeleton className="dv-ws" label={locale === 'es' ? 'Cargando…' : 'Loading…'} rows={4} />}>
      <ImportPanel apiBaseUrl={apiBase} projectId={projectId} pendingKey={pendingImportKey(access.principal, projectId)} projectHref={projectHref} projectsHref="/app" fetchImpl={controller.fetch} getAccessToken={getAccessToken}
        canManageConnections={access.permissions.includes('manage_connections')} locale={locale} onBusyChange={setImportBusy}
        onImported={() => { outdated.current = true; }} onClose={() => closeImport()} onOpenDraft={closeImport} />
    </Suspense>}
    <Suspense fallback={review
      ? <PublicationSkeleton label={locale === 'es' ? 'Cargando proyecto…' : 'Loading project…'} />
      : <StudioSkeleton embeddedNav label={locale === 'es' ? 'Cargando proyecto…' : 'Loading project…'} projectName={name} />}>
      {review ? <PublicationPage controller={controller} apiBase={apiBase} projectId={projectId} access={access} epoch={epoch} locale={locale} />
        : canAuthor ? <div ref={editor} role="region" aria-label="Editor" tabIndex={-1} inert={importBusy}><AuthoringEntry key={draft.revision} headerNavigation={<></>} openConnections={draft.connections} projectName={name} onImportDashboard={() => setImporting(true)} remote={{ endpoint: apiBase, projectId, fetchImpl: controller.fetch, getAccessToken, principal: access.principal, sessionEpoch: epoch,
          viewerHref: (versionId) => `/app/view?version=${encodeURIComponent(versionId)}&project=${encodeURIComponent(projectId)}` }} permissions={access.permissions} /></div>
        : <p role="status">{locale === 'es' ? 'No tienes permiso de edición. Abre la versión publicada desde el catálogo.' : 'You cannot edit this project. Open its published version from the catalog.'}</p>}
    </Suspense>
    {nameLookupFailed && (
      <footer className="dv-saas-project-footer">
        <span role="status">
          {locale === 'es'
            ? `No se pudo cargar el nombre del proyecto. Se muestra el identificador (${projectId}).`
            : `Could not load the project name. Showing project ID (${projectId}).`}
        </span>{' '}
        <button type="button" onClick={() => setNameAttempt((value) => value + 1)}>
          {locale === 'es' ? 'Volver a buscar el nombre' : 'Retry project name lookup'}
        </button>
      </footer>
    )}
  </>;
}

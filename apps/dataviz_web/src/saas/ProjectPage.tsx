import { lazy, Suspense, useCallback, useEffect, useState } from 'react';
import type { AuthController } from '../auth/controller';
import { readProjectAccess } from './projectAccess';
import type { ProjectAccess } from './projectAccess';

const AuthoringEntry = lazy(() => import('../authoring/AuthoringEntry'));
const PublicationPage = lazy(() => import('./PublicationPage'));

export default function ProjectPage({ controller, apiBase, projectId, review, locale, epoch }: {
  controller: AuthController; apiBase: string; projectId: string; review: boolean; locale: 'en' | 'es'; epoch: number;
}) {
  const [access, setAccess] = useState<ProjectAccess>();
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const getAccessToken = useCallback(async () => await controller.getAccessToken() ?? '', [controller]);
  useEffect(() => {
    const pending = new AbortController();
    setFailed(false);
    void readProjectAccess(controller.fetch, apiBase, projectId, pending.signal).then((value) => {
      if (!pending.signal.aborted) { setAccess(value); }
    }).catch(() => { if (!pending.signal.aborted) { setFailed(true); } });
    return () => pending.abort();
  }, [controller, apiBase, projectId, attempt]);
  if (failed) {
    return <div role="alert"><p>{locale === 'es' ? 'El proyecto no está disponible o no tienes acceso.' : 'The project is unavailable or access was denied.'}</p>
      <button type="button" onClick={() => setAttempt((value) => value + 1)}>{locale === 'es' ? 'Reintentar' : 'Retry'}</button></div>;
  }
  if (!access) { return <p role="status">{locale === 'es' ? 'Cargando permisos del proyecto…' : 'Loading project access…'}</p>; }
  const reviewer = access.permissions.includes('request_publish') || access.permissions.includes('publish') || access.permissions.includes('revert');
  return <>
    <nav className="dv-saas-project-nav" aria-label={locale === 'es' ? 'Proyecto' : 'Project'}>
      <a href={`/app/projects/${encodeURIComponent(projectId)}`} aria-current={review ? undefined : 'page'}>{locale === 'es' ? 'Editor' : 'Editor'}</a>
      {reviewer && <a href={`/app/projects/${encodeURIComponent(projectId)}/publication`} aria-current={review ? 'page' : undefined}>{locale === 'es' ? 'Revisión de publicación' : 'Publication review'}</a>}
    </nav>
    <Suspense fallback={<p role="status">{locale === 'es' ? 'Cargando proyecto…' : 'Loading project…'}</p>}>
      {review ? <PublicationPage controller={controller} apiBase={apiBase} projectId={projectId} access={access} epoch={epoch} locale={locale} />
        : access.permissions.includes('author') ? <AuthoringEntry headerNavigation={<></>} remote={{ endpoint: apiBase, projectId, fetchImpl: controller.fetch, getAccessToken, principal: access.principal, sessionEpoch: epoch }} permissions={access.permissions} />
        : <p role="status">{locale === 'es' ? 'No tienes permiso de edición. Abre la versión publicada desde el catálogo.' : 'You cannot edit this project. Open its published version from the catalog.'}</p>}
    </Suspense>
  </>;
}

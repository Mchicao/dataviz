import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react';
import type { MouseEvent } from 'react';
import { AuthCallbackPage, AuthProvider, OrganizationSwitcher, RequireAuth, SignOutButton, useAuth } from '../auth/AuthProvider';
import { createAuthController } from '../auth/controller';
import type { AuthController } from '../auth/controller';
import { parseAuthBootstrap } from '../auth/config';
import { LOADING_TEXT, useDemoLang } from '../language';
import { isSaaSPath, saaSRoute } from './routes';
import { hasUnsavedEdits } from '../unsavedEdits';
import { readProjectAccess } from './projectAccess';
import { CanConnectData } from '../connections/missingData';
import { ViewerSkeleton } from '../skeleton/ViewerSkeleton';
import './saas.css';

const InvitationPage = lazy(async () => ({ default: (await import('./InvitationPage')).InvitationPage }));
const WorkspacePages = lazy(() => import('./WorkspacePages'));
const loadWorkspaceApi = () => import('./workspaceApi');
const loadKeepFocus = () => import('../keepFocus');
const ViewerEntry = lazy(() => import('../ViewerEntry'));
const bootstrap = window as unknown as { __DATAVIZ_CONFIG__?: { auth?: unknown } };
const defaultController = createAuthController(parseAuthBootstrap(bootstrap.__DATAVIZ_CONFIG__?.auth, location.origin));

function ProjectViewer({ controller, apiBase, projectId, versionId, locale }: {
  controller: AuthController; apiBase: string; projectId?: string; versionId: string; locale: 'en' | 'es';
}) {
  const [name, setName] = useState<string>();
  const [editable, setEditable] = useState<string>();
  const [published, setPublished] = useState<string>();
  useEffect(() => {
    if (!projectId) { return; }
    const pending = new AbortController();
    void readProjectAccess(controller.fetch, apiBase, projectId, pending.signal)
      .then(async (access) => {
        if (!pending.signal.aborted && access.permissions.includes('author') && access.permissions.includes('manage_connections')) {
          setEditable(projectId);
        }
        if (!pending.signal.aborted) { setPublished(access.publishedVersionId); }
        if (access.projectName) { return access.projectName; }
        const { findProjectName, workspaceApi } = await loadWorkspaceApi();
        return findProjectName(workspaceApi(controller, apiBase), projectId, pending.signal);
      })
      .then((value) => { if (!pending.signal.aborted) { setName(value); } })
      .catch(() => { if (!pending.signal.aborted) { setName(''); } });
    return () => pending.abort();
  }, [controller, apiBase, projectId]);
  return <CanConnectData.Provider value={!!projectId && editable === projectId}>
    {projectId && published && published !== versionId && <p role="status" className="dv-saas-published">
      {locale === 'es' ? 'Esta no es la versión publicada del informe.' : 'This is not the published version of the report.'}{' '}
      <a href={`/app/view?version=${encodeURIComponent(published)}&project=${encodeURIComponent(projectId)}`}>{locale === 'es' ? 'Abrir la versión publicada' : 'Open the published version'}</a>
    </p>}
    <ViewerEntry locale={locale} reportName={name} endpoint={`${apiBase}/api/versions/${encodeURIComponent(versionId)}/runtime`} fetchImpl={controller.fetch} persistBookmarks={false} remoteBookmarks />
  </CanConnectData.Provider>;
}

function Shell() {
  const { controller, snapshot } = useAuth();
  const [locale, setLocale] = useDemoLang();
  const [href, setHref] = useState(() => location.href);
  const main = useRef<HTMLElement>(null);
  const firstRoute = useRef(true);
  const callbackPath = controller.config.kind === 'oidc' ? controller.config.callbackPath : '/auth/callback';
  const navigate = useCallback((path: string, replace = false) => {
    const url = new URL(path, location.origin);
    if (url.origin !== location.origin) { throw new Error('Invalid application route'); }
    if (!isSaaSPath(url.pathname, callbackPath) || hasUnsavedEdits()) { location.assign(`${url.pathname}${url.search}${url.hash}`); return; }
    history[replace ? 'replaceState' : 'pushState'](null, '', `${url.pathname}${url.search}${url.hash}`);
    setHref(url.href);
  }, [callbackPath]);
  useEffect(() => {
    const changed = () => {
      if (isSaaSPath(location.pathname, callbackPath)) {
        const next = location.href;
        if (next !== href && hasUnsavedEdits()) { history.pushState(null, '', href); location.assign(next); return; }
        setHref(next);
      }
      else { location.reload(); }
    };
    window.addEventListener('popstate', changed);
    return () => window.removeEventListener('popstate', changed);
  }, [callbackPath, href]);
  useEffect(() => {
    if (firstRoute.current) { firstRoute.current = false; return; }
    main.current?.focus();
  }, [href]);
  useEffect(() => {
    let release: (() => void) | undefined;
    let left = false;
    void loadKeepFocus().then(({ keepFocusInside }) => { if (!left && main.current) { release = keepFocusInside(main.current); } });
    return () => { left = true; release?.(); };
  }, []);
  const apiBase = controller.config.kind === 'oidc' ? controller.config.apiOrigins[0] : location.origin;
  const url = new URL(href);
  const route = saaSRoute(url);
  const click = (event: MouseEvent<HTMLDivElement>) => {
    const target = event.target instanceof Element ? event.target.closest('a[href]') : null;
    if (!(target instanceof HTMLAnchorElement) || target.target || target.hasAttribute('download')
      || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.defaultPrevented) { return; }
    const next = new URL(target.href);
    if (next.origin === location.origin && isSaaSPath(next.pathname, callbackPath)) { event.preventDefault(); navigate(next.href); }
  };
  const localDemo = snapshot.status === 'local-demo';
  const content = route.kind === 'catalog' || route.kind === 'project'
    ? <WorkspacePages controller={controller} apiBase={apiBase} route={route} locale={locale} epoch={snapshot.epoch} />
    : route.kind === 'viewer' ? <ProjectViewer key={route.versionId} controller={controller} apiBase={apiBase} projectId={route.projectId} versionId={route.versionId} locale={locale} />
    : <p role="alert">{locale === 'es' ? 'Página no encontrada.' : 'Page not found.'}</p>;
  const viewing = route.kind === 'viewer';
  const fallback = viewing
    ? <ViewerSkeleton label={LOADING_TEXT[locale]} shell />
    : <section aria-busy="true" className="dv-skel-card" data-skeleton={`saas-${route.kind}`} style={{ margin: '0 auto', maxWidth: '72rem', padding: 24 }}>
      <p className="dv-skel-sr" role="status">{LOADING_TEXT[locale]}</p>
      <div aria-hidden="true" className="dv-skel-row" style={{ justifyContent: 'space-between' }}>
        <span className="dv-skel dv-skel-heading dv-skel-page-title" style={{ marginBottom: 0 }} />
        <span className="dv-skel dv-skel--soft dv-skel-btn" />
      </div>
      <div aria-hidden="true" className="dv-skel-stack">
        {[0, 1, 2, 3].map((row) => <div className="dv-skel-table-row" key={row}>
          <span className="dv-skel dv-skel-text dv-skel-w-lg" />
          <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-md" />
          <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-sm" />
        </div>)}
      </div>
    </section>;
  return <div className={viewing ? 'dv-saas dv-saas--viewer' : 'dv-saas'} lang={locale} onClick={click}>
    <header className="dv-saas-header"><a href="/app">DataVIZ</a><a href="/app">{locale === 'es' ? 'Proyectos' : 'Projects'}</a>
      {route.kind === 'viewer' ? route.projectId && <a href={`/app/projects/${encodeURIComponent(route.projectId)}`}>{locale === 'es' ? 'Volver al editor' : 'Back to editor'}</a>
        : <a href="/app/invitations/accept">{locale === 'es' ? 'Aceptar invitación' : 'Accept invitation'}</a>}
      <label><span>{locale === 'es' ? 'Idioma' : 'Language'}</span><select value={locale} onChange={(event) => setLocale(event.target.value === 'es' ? 'es' : 'en')}><option value="en">EN</option><option value="es">ES</option></select></label>
      <OrganizationSwitcher locale={locale} />
      <SignOutButton locale={locale} /></header>
    <main ref={main} tabIndex={-1}><Suspense fallback={fallback}>
      {url.pathname === callbackPath ? <AuthCallbackPage locale={locale} callbackUrl={href} homePath="/app" onComplete={(path) => navigate(path, true)} />
        : route.kind === 'invitation' ? <InvitationPage key={snapshot.epoch} controller={controller} apiBase={apiBase} locale={locale} />
        : localDemo ? <section><h1>{locale === 'es' ? 'Demos de DataVIZ' : 'DataVIZ demos'}</h1><p>{locale === 'es' ? 'El modo demo no concede acceso a espacios de trabajo.' : 'Demo mode grants no workspace access.'}</p><a href="/studio">Studio</a> · <a href="https://dataviz.matiaschicao.cl/migration/">BI migration</a></section>
        : <RequireAuth locale={locale} returnPath={`${url.pathname}${url.search}`} invitationHref="/app/invitations/accept"><div key={snapshot.epoch}>{content}</div></RequireAuth>}
    </Suspense></main>
  </div>;
}

export default function SaaSEntry({ controller = defaultController }: { controller?: AuthController }) {
  return <AuthProvider controller={controller}><Shell /></AuthProvider>;
}

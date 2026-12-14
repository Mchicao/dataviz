import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { MouseEvent } from 'react';
import { AuthCallbackPage, AuthProvider, RequireAuth, SignOutButton, useAuth } from '../auth/AuthProvider';
import { createAuthController } from '../auth/controller';
import type { AuthController } from '../auth/controller';
import { parseAuthBootstrap } from '../auth/config';
import { WorkspaceApi } from '../workspaces/api';
import { LOADING_TEXT, useDemoLang } from '../language';
import { InvitationPage } from './InvitationPage';
import { isSaaSPath, saaSRoute } from './routes';
import './saas.css';

const ProjectPage = lazy(() => import('./ProjectPage'));
const WorkspaceCatalog = lazy(async () => ({ default: (await import('../workspaces/WorkspaceCatalog')).WorkspaceCatalog }));
const ViewerEntry = lazy(() => import('../ViewerEntry'));
const bootstrap = window as unknown as { __DATAVIZ_CONFIG__?: { auth?: unknown } };
const defaultController = createAuthController(parseAuthBootstrap(bootstrap.__DATAVIZ_CONFIG__?.auth, location.origin));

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
    if (!isSaaSPath(url.pathname, callbackPath)) { location.assign(`${url.pathname}${url.search}${url.hash}`); return; }
    history[replace ? 'replaceState' : 'pushState'](null, '', `${url.pathname}${url.search}${url.hash}`);
    setHref(url.href);
  }, [callbackPath]);
  useEffect(() => {
    const changed = () => {
      if (isSaaSPath(location.pathname, callbackPath)) { setHref(location.href); }
      else { location.reload(); }
    };
    window.addEventListener('popstate', changed);
    return () => window.removeEventListener('popstate', changed);
  }, [callbackPath]);
  useEffect(() => {
    if (firstRoute.current) { firstRoute.current = false; return; }
    main.current?.focus();
  }, [href]);
  const apiBase = controller.config.kind === 'oidc' ? controller.config.apiOrigins[0] : location.origin;
  const api = useMemo(() => new WorkspaceApi({ apiBaseUrl: apiBase, fetchImpl: controller.fetch,
    getAccessToken: async () => { const token = await controller.getAccessToken(); if (!token) { throw new Error('Sign in required'); } return token; },
  }), [controller, apiBase]);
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
  const content = route.kind === 'catalog' ? <WorkspaceCatalog api={api} locale={locale} links={{
    editorHref: (project) => `/app/projects/${encodeURIComponent(project.id)}`,
    viewerHref: (project) => project.published ? `/app/view?version=${encodeURIComponent(project.published.version_id)}` : null,
  }} /> : route.kind === 'project' ? <ProjectPage key={route.projectId} controller={controller} apiBase={apiBase} projectId={route.projectId} review={route.review} locale={locale} epoch={snapshot.epoch} />
    : route.kind === 'viewer' ? <ViewerEntry key={route.versionId} endpoint={`${apiBase}/api/versions/${encodeURIComponent(route.versionId)}/runtime`} fetchImpl={controller.fetch} persistBookmarks={false} remoteBookmarks />
    : <p role="alert">{locale === 'es' ? 'Página no encontrada.' : 'Page not found.'}</p>;
  return <div className="dv-saas" lang={locale} onClick={click}>
    <header className="dv-saas-header"><a href="/app">DataVIZ</a><a href="/app">{locale === 'es' ? 'Proyectos' : 'Projects'}</a>
      <a href="/app/invitations/accept">{locale === 'es' ? 'Aceptar invitación' : 'Accept invitation'}</a>
      <label>{locale === 'es' ? 'Idioma' : 'Language'}<select value={locale} onChange={(event) => setLocale(event.target.value === 'es' ? 'es' : 'en')}><option value="en">EN</option><option value="es">ES</option></select></label>
      <SignOutButton locale={locale} /></header>
    <main ref={main} tabIndex={-1}><Suspense fallback={<p role="status">{LOADING_TEXT[locale]}</p>}>
      {url.pathname === callbackPath ? <AuthCallbackPage locale={locale} callbackUrl={href} homePath="/app" onComplete={(path) => navigate(path, true)} />
        : route.kind === 'invitation' ? <InvitationPage key={snapshot.epoch} api={api} locale={locale} />
        : localDemo ? <section><h1>{locale === 'es' ? 'Demos de DataVIZ' : 'DataVIZ demos'}</h1><p>{locale === 'es' ? 'El modo demo no concede acceso a espacios de trabajo.' : 'Demo mode grants no workspace access.'}</p><a href="/studio">Studio</a> · <a href="/migration">BI migration</a></section>
        : <RequireAuth locale={locale} returnPath={`${url.pathname}${url.search}`}><div key={snapshot.epoch}>{content}</div></RequireAuth>}
    </Suspense></main>
  </div>;
}

export default function SaaSEntry({ controller = defaultController }: { controller?: AuthController }) {
  return <AuthProvider controller={controller}><Shell /></AuthProvider>;
}

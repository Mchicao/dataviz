import React from 'react';
import ReactDOM from 'react-dom/client';
import { optionalQueryValue, resolveEntryMode } from './entryMode';
import { RouteErrorBoundary } from './RouteErrorBoundary';
import { demoRoute } from './demos/routes';
import { getDemoLang, LOADING_TEXT } from './language';
import { isSaaSPath } from './saas/routes';
import { ViewerSkeleton } from './skeleton/ViewerSkeleton';
import { reloadStaleBuild } from './staleBuild';
import './route.css';

const AuthoringEntry = React.lazy(() => import('./authoring/AuthoringEntry'));
const ViewerEntry = React.lazy(() => import('./ViewerEntry'));
const AnalysisEntry = React.lazy(() => import('./analysis/AnalysisEntry'));
const demos = {
  agents: () => import('./demos/Specialists'),
  dashboard: () => import('./demos/ClinicDashboard'),
  migration: () => import('./demos/migration/MigrationEntry'),
  studio: () => import('./demos/ClinicStudio'),
};
const SaaSEntry = React.lazy(() => import('./saas/SaaSEntry'));
const UploadPage = React.lazy(() => import('./connections/UploadPage'));

const rootElement = document.querySelector('#root');
if (!rootElement) {throw new Error('DataVIZ Studio requires a #root element');}
reloadStaleBuild(() => window.location.reload());
{
  const query = new URL(window.location.href).searchParams;
  const route = query.get('mode') === 'viewer' && query.has('localVersion') ? undefined : demoRoute(window.location.pathname);
  const lang = getDemoLang();
  document.documentElement.lang = lang;
  const Demo = route && React.lazy(async () => {
    const [, { DEMO_TEXTS }, entry] = await Promise.all([
      import('./demos/demos.css'), import('./demos/demoLang'), demos[route](),
    ]);
    const copy = DEMO_TEXTS[lang];
    document.title = `${route === 'agents' ? copy.agents : route === 'dashboard' ? copy.view_dashboard : route === 'migration' ? copy.migration : copy.create_dashboards} · ${copy.clinic_title} · DataVIZ`;
    return entry;
  });
  if (route) {document.documentElement.dataset.demoRoute = route;}
  const versionId = optionalQueryValue(query, 'version');
  const endpoint = optionalQueryValue(query, 'endpoint');
  const localVersion = optionalQueryValue(query, 'localVersion');
  const projectId = optionalQueryValue(query, 'project') ?? optionalQueryValue(query, 'projectId');
  const sessionConfig = window as unknown as {
    __DATAVIZ_CONFIG__?: {
      authoring?: { authToken?: string };
      viewer?: { authToken?: string; baseUrl?: string };
      remote?: { authToken?: string };
      analysis?: { authToken?: string; baseUrl?: string; projectId?: string; versionId?: string };
      auth?: { callbackPath?: unknown };
    };
    __DATAVIZ_REMOTE__?: { authToken?: string };
  };
  const sharedAuthToken = sessionConfig.__DATAVIZ_CONFIG__?.authoring?.authToken
    || sessionConfig.__DATAVIZ_CONFIG__?.remote?.authToken
    || sessionConfig.__DATAVIZ_REMOTE__?.authToken
    || undefined;
  const mode = route === 'studio' ? 'authoring' : resolveEntryMode(query);
  const viewerConfig = sessionConfig.__DATAVIZ_CONFIG__?.viewer;
  const authoring = mode === 'authoring';
  const analysisConfig = sessionConfig.__DATAVIZ_CONFIG__?.analysis;
  const saas = isSaaSPath(window.location.pathname, sessionConfig.__DATAVIZ_CONFIG__?.auth?.callbackPath);
  const uploading = /^\/upload\/?$/.test(window.location.pathname);
  document.documentElement.dataset.dvMode = uploading ? 'upload' : mode;
  const fallback = <ViewerSkeleton label={LOADING_TEXT[lang]} shell={!uploading && !saas} />;
  ReactDOM.createRoot(rootElement).render(
    <React.StrictMode>
      <RouteErrorBoundary>
        <React.Suspense fallback={fallback}>
          {uploading ? <UploadPage locale={lang} /> : saas ? <SaaSEntry /> : Demo ? <Demo />
            : mode === 'analysis'
              ? <AnalysisEntry authToken={analysisConfig?.authToken ?? (analysisConfig?.baseUrl ? undefined : sharedAuthToken)} baseUrl={analysisConfig?.baseUrl} projectId={projectId ?? analysisConfig?.projectId ?? ''} versionId={versionId ?? analysisConfig?.versionId} />
              : authoring
              ? <AuthoringEntry endpoint={endpoint} projectId={projectId} />
              : <ViewerEntry baseUrl={viewerConfig?.authToken ? viewerConfig.baseUrl : undefined} endpoint={endpoint} localVersion={localVersion} localStorageKey={optionalQueryValue(query, 'localDraft')} versionId={versionId} authToken={viewerConfig?.authToken ?? sharedAuthToken} />}
        </React.Suspense>
      </RouteErrorBoundary>
    </React.StrictMode>
  );
}

import { Suspense, lazy, useMemo } from 'react';
import type { AuthController } from '../auth/controller';
import type { ConvertPanelProps } from '../connections/ConvertPanel';
import type { CatalogProject } from '../workspaces/api';
import type { SaaSRoute } from './routes';
import { PaneSkeleton } from '../skeleton/RouteSkeletons';
import { workspaceApi } from './workspaceApi';

const ConvertPanel = lazy(() => import('../connections/ConvertPanel'));
const ProjectPage = lazy(() => import('./ProjectPage'));
const WorkspaceCatalog = lazy(async () => ({ default: (await import('../workspaces/WorkspaceCatalog')).WorkspaceCatalog }));

const editorHref = (project: CatalogProject) => `/app/projects/${encodeURIComponent(project.id)}`;

export default function WorkspacePages({ controller, apiBase, route, locale, epoch }: {
  controller: AuthController; apiBase: string; route: Extract<SaaSRoute, { kind: 'catalog' | 'project' }>; locale: 'en' | 'es'; epoch: number;
}) {
  const api = useMemo(() => workspaceApi(controller, apiBase), [controller, apiBase]);
  const uploads = useMemo(() => ({ apiBaseUrl: apiBase, fetchImpl: controller.fetch }), [apiBase, controller.fetch]);
  const converter = (panel: Pick<ConvertPanelProps, 'workspaceId' | 'onCreated' | 'onClose'>) => <Suspense fallback={<PaneSkeleton className="dv-ws" label={locale === 'es' ? 'Cargando…' : 'Loading…'} rows={4} />}>
    <ConvertPanel api={api} apiBaseUrl={apiBase} fetchImpl={controller.fetch} locale={locale} projectHref={editorHref} {...panel} />
  </Suspense>;
  return route.kind === 'catalog' ? <WorkspaceCatalog api={api} locale={locale} uploads={uploads} links={{
    editorHref,
    viewerHref: (project) => project.published ? `/app/view?version=${encodeURIComponent(project.published.version_id)}&project=${encodeURIComponent(project.id)}` : null,
  }} converter={converter} /> : <ProjectPage key={route.projectId} api={api} controller={controller} apiBase={apiBase} projectId={route.projectId} review={route.review} locale={locale} epoch={epoch} />;
}

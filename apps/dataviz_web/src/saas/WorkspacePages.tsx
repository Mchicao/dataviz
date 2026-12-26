import { lazy, useMemo } from 'react';
import type { AuthController } from '../auth/controller';
import type { SaaSRoute } from './routes';
import { workspaceApi } from './workspaceApi';

const ProjectPage = lazy(() => import('./ProjectPage'));
const WorkspaceCatalog = lazy(async () => ({ default: (await import('../workspaces/WorkspaceCatalog')).WorkspaceCatalog }));

export default function WorkspacePages({ controller, apiBase, route, locale, epoch }: {
  controller: AuthController; apiBase: string; route: Extract<SaaSRoute, { kind: 'catalog' | 'project' }>; locale: 'en' | 'es'; epoch: number;
}) {
  const api = useMemo(() => workspaceApi(controller, apiBase), [controller, apiBase]);
  return route.kind === 'catalog' ? <WorkspaceCatalog api={api} locale={locale} links={{
    editorHref: (project) => `/app/projects/${encodeURIComponent(project.id)}`,
    viewerHref: (project) => project.published ? `/app/view?version=${encodeURIComponent(project.published.version_id)}&project=${encodeURIComponent(project.id)}` : null,
  }} /> : <ProjectPage key={route.projectId} api={api} controller={controller} apiBase={apiBase} projectId={route.projectId} review={route.review} locale={locale} epoch={epoch} />;
}

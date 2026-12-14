import { useCallback, useEffect, useRef, useState } from 'react';
import type { AuthController } from '../auth/controller';
import { PublicationActionsPanel } from '../publication/PublicationActionsPanel';
import type { PublicationRecord } from '../publication/actions';
import { RemoteHistory } from '../authoring/remoteHistory';
import type { ProjectAccess } from './projectAccess';

export default function PublicationPage({ controller, apiBase, projectId, access, epoch, locale }: {
  controller: AuthController; apiBase: string; projectId: string; access: ProjectAccess; epoch: number; locale: 'en' | 'es';
}) {
  const [canonical, setCanonical] = useState<{ head: number; published: number }>();
  const mounted = useRef(false);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const fetchReview = useCallback((path: string, init?: RequestInit) => controller.fetch(`${apiBase}${path}`, init), [controller, apiBase]);
  const onActivated = useCallback(async (record: PublicationRecord, signal: AbortSignal) => {
    const live = () => mounted.current && !signal.aborted;
    const read = new RemoteHistory((path) => controller.fetch(`${apiBase}${path}`, { signal }), projectId, live);
    const head = await read.bootstrap();
    const published = read.snapshot().page?.published_version ?? null;
    if (published !== record.target_version) { throw new Error('The service does not report the activated version yet.'); }
    if (live()) { setCanonical({ head: head.version_number, published }); }
  }, [controller, apiBase, projectId]);
  return <>
    <PublicationActionsPanel projectId={projectId} initialCandidateId={new URLSearchParams(location.search).get('candidate') ?? undefined}
      fetchReview={fetchReview} principal={access.principal} contextKey={`${epoch}:${projectId}`} locale={locale}
      permissions={{ canRequest: access.permissions.includes('request_publish'), canApprove: access.permissions.includes('publish'),
        canActivate: access.permissions.includes('publish'), canRollback: access.permissions.includes('revert') }}
      onClose={() => { history.pushState(null, '', `/app/projects/${encodeURIComponent(projectId)}`); window.dispatchEvent(new PopStateEvent('popstate')); }}
      onActivated={onActivated} />
    {canonical && <p role="status">{locale === 'es'
      ? `Estado canónico recargado: publicada v${canonical.published}, borrador v${canonical.head}.`
      : `Canonical project state reloaded: published v${canonical.published}, draft head v${canonical.head}.`}</p>}
  </>;
}

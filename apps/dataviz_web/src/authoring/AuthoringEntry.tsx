import React from 'react';
import { getDemoLang, LOADING_TEXT } from '../language';
import { StudioSkeleton } from '../skeleton/StudioSkeleton';
import { tr } from '../uiText';
import { fetchProject, useRemoteContext } from './remoteSession';
import { remoteHeadDocument } from './remoteHead';
import type { RemoteHistory } from './remoteHistory';
import type { Document } from './types';
import type { LocalDataset } from './dataset';
import { ALL_AUTHORING_PERMISSIONS, parseAuthoringPermissions } from './permissions';
import type { AuthoringPermission } from './permissions';
import type { AuthoringPaneKey } from './VisualAuthoringEditor';
import type { RemoteAuthoringConfig, VisualAuthoringEditorProps } from './VisualAuthoringEditor';
import type { AgentModel, ThinkingLevel } from './agentSettings';

const VisualAuthoringEditor = React.lazy(() => import('./VisualAuthoringEditor'));
const LocalProject = React.lazy(() => import('./LocalProject'));
const loadHistory = () => import('./remoteHistory');
const ENTRY_DEFAULT_COLLAPSED_PANES: readonly AuthoringPaneKey[] = ['filters', 'agent'];

export interface AuthoringEntryProps {
  headerNavigation?: React.ReactNode;
  labels?: VisualAuthoringEditorProps['labels'];
  defaultCollapsedPanes?: readonly AuthoringPaneKey[];
  assistantTitle?: string;
  agentModels?: readonly AgentModel[];
  agentThinkingLevels?: readonly ThinkingLevel[];
  remote?: RemoteAuthoringConfig;
  projectId?: string;
  endpoint?: string;
  authToken?: string;
  storageKey?: string;
  initialDocument?: Document;
  initialDataset?: LocalDataset | null;
  permissions?: readonly AuthoringPermission[];
  openConnections?: boolean;
  onImportDashboard?: () => void;
  projectName?: string;
}

export default function AuthoringEntry(props: AuthoringEntryProps = {}): React.JSX.Element {
  const remoteConfig = React.useMemo<RemoteAuthoringConfig | undefined>(() => {
    if (props.remote) {return props.remote;}
    if (typeof window === 'undefined') {return;}

    const globalConfig = window as unknown as {
      __DATAVIZ_CONFIG__?: {
        authoring?: { projectId?: string; endpoint?: string; authToken?: string };
        remote?: { projectId?: string; endpoint?: string; authToken?: string };
      };
      __DATAVIZ_REMOTE__?: { projectId?: string; endpoint?: string; authToken?: string };
    };
    const configRemote = globalConfig.__DATAVIZ_CONFIG__?.authoring
      || globalConfig.__DATAVIZ_CONFIG__?.remote
      || globalConfig.__DATAVIZ_REMOTE__;

    const params = new URLSearchParams(window.location.search);
    const projectId = props.projectId
      || configRemote?.projectId
      || params.get('project')
      || params.get('projectId');
    if (!projectId) {return;}

    const endpoint = props.endpoint
      || configRemote?.endpoint
      || params.get('endpoint')
      || window.location.origin;

    const authToken = props.authToken || configRemote?.authToken || undefined;

    return {
      authToken,
      endpoint,
      projectId,
      trustedApiBaseUrl: configRemote?.endpoint ?? '',
    };
  }, [props.remote, props.projectId, props.endpoint, props.authToken]);

  const permissions = React.useMemo<readonly AuthoringPermission[]>(() => {
    if (props.permissions) {return props.permissions;}
    if (typeof window === 'undefined') {return ALL_AUTHORING_PERMISSIONS;}
    return parseAuthoringPermissions(new URLSearchParams(window.location.search).get('permissions'));
  }, [props.permissions]);

  const collapsedPanes = props.defaultCollapsedPanes ?? ENTRY_DEFAULT_COLLAPSED_PANES;
  const common = {
    agentModels: props.agentModels,
    agentThinkingLevels: props.agentThinkingLevels,
    assistantTitle: props.assistantTitle,
    defaultCollapsedPanes: collapsedPanes,
    headerNavigation: props.headerNavigation,
    labels: props.labels,
    onImportDashboard: props.onImportDashboard,
    permissions,
    projectName: props.projectName,
  };
  return (
    <React.Suspense
      fallback={
        <StudioSkeleton
          collapsedPanes={collapsedPanes}
          embeddedNav={props.headerNavigation !== undefined}
          label={LOADING_TEXT[getDemoLang()]}
          projectName={props.projectName}
        />
      }
    >
      {remoteConfig
        ? <RemoteProject {...common} openConnections={props.openConnections} remote={remoteConfig} />
        : <LocalProject {...common} storageKey={props.storageKey} initialDocument={props.initialDocument} initialDataset={props.initialDataset} />}
    </React.Suspense>
  );
}

type RemoteProjectState = { context: symbol } & (
  | { error: string }
  | { history: RemoteHistory; document: Document }
);

function RemoteProject({ remote, ...props }: Omit<VisualAuthoringEditorProps, 'initialDocument'> & { remote: RemoteAuthoringConfig }) {
  const context = useRemoteContext(remote);
  const [attempt, setAttempt] = React.useState(0);
  const [project, setProject] = React.useState<RemoteProjectState>();
  React.useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const active = () => !signal.aborted;
    const open = async () => {
      const { RemoteHistory } = await loadHistory();
      if (!active()) {return;}
      const history = new RemoteHistory((path) => fetchProject(remote, signal, path), remote.projectId, active);
      const head = await history.bootstrap();
      if (!active()) {return;}
      const document = remoteHeadDocument({ head, history: [], project_id: remote.projectId, published_version: history.snapshot().page!.published_version });
      setProject({ context, document, history });
    };
    void open().catch((error: unknown) => {
      if (active()) {setProject({ context, error: error instanceof Error ? error.message : tr('No se pudo cargar el proyecto remoto.', 'The project could not be loaded.') });}
    });
    return () => controller.abort();
  }, [context, attempt]);

  if (project?.context !== context) {
    return (
      <StudioSkeleton
        collapsedPanes={props.defaultCollapsedPanes}
        embeddedNav={props.headerNavigation !== undefined}
        label={tr('Cargando proyecto remoto…', 'Loading project…')}
        projectName={props.projectName}
        remoteTestId="remote-save-state"
      />
    );
  }
  if ('error' in project) {
    return <main className="dv-runtime-error" data-testid="remote-error-banner" role="alert">
      <strong>{tr('Aviso del servicio.', 'Service notice.')}</strong> {project.error}{' '}
      <button onClick={() => { setProject(undefined); setAttempt((value) => value + 1); }} type="button">{tr('Recargar desde el servicio', 'Reload from the service')}</button>
    </main>;
  }
  return <VisualAuthoringEditor {...props} initialDocument={project.document} initialHistory={project.history} remote={remote} />;
}

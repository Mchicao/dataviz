import { DEMO_TEXTS, useDemoLang } from '../demos/demoLang';
import { keepFocusInside } from '../keepFocus';
import { withLocalStorageLock } from '../localStorageLock';
import { usePanelFocus } from '../usePanelFocus';
import React, { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { name } from '@gdp-ts/core';
import type { Named } from '@gdp-ts/core';
import { loadDeferredAssistant } from './assistantBoundary';
import type { DeferredAssistantProps } from './DeferredAssistant';
import { AuthoringCanvas, MIN_VISUAL_HEIGHT, MIN_VISUAL_WIDTH, MoreIcon } from './AuthoringCanvas';
import type { CanvasRuntime } from './AuthoringCanvas';
import type { InteractionIR } from '../interactions/types';
import { missingTable } from '../connections/missingData';
import type { DataConnectionsPanelProps } from '../connections/DataConnectionsPanel';
import type { PublicationActionsPanelProps } from '../publication/PublicationActionsPanel';
import type { PublicationPrincipal, PublicationRecord } from '../publication/actions';
import { decodeCandidate } from '../publication/candidate';
import { runtimeEndpointFor } from '../runtime/endpoints';
import { errorDetailOf } from '../errorDetail';
import { describeServiceRefusal, serviceCodeOf } from './serviceRefusal';
import { completeTotals, fetchRuntime, loadQueryClient, loadRuntimeClient, requestAnalysis, RuntimeLoadError } from '../runtime/deferred';
import type { LoadTotals } from '../visuals/base/types';
import type { RequestAnalysis } from '../visuals/advanced/analysisClient';
import { validateLegacyAuthTarget } from '../security/apiOrigin';
import type { RuntimeFetch, RuntimePayload } from '../runtime/client';
import type { FilterDraftState, FiltersPanelProps } from './FiltersPanel';
import { InspectorPanel } from './InspectorPanel';
import { authorizeAgentProposal, authorizePublication, authorizeRollback, requestRemotePublication } from '../proofs/authorization';
import type { ProposalApproved, RollbackAuthorized } from '../proofs/authorization';
import type { AgentModel, ThinkingLevel } from './agentSettings';
import { ALL_AUTHORING_PERMISSIONS, hasAuthoringPermission } from './permissions';
import type { AuthoringPermission } from './permissions';
import { DEFAULT_CSV_LIMITS, datasetFingerprint } from './dataset';
import type { LocalDataset } from './dataset';
import { diff, diffCanonicalAuthoring } from './diff';
import { jsonEqual } from './jsonEqual';
import { documentLabel, modelLabel } from './modelLabel';
import { addFilter, addMetric, removeFilter, removeMetric, updateFilter } from './operations';
import { duplicatePage, duplicateVisual, interactionOperations, newVisualIds, pageOperations, pruneInteractions, removeScopes } from './pageEdits';
import { createVisual } from './seed';
import {
  createLocalWriterId,
  formatLocalLoadError,
  inspectDraftToken,
  loadLocalProject,
  saveLocalProject,
} from './storage';
import type { LocalDraftToken } from './storage';
import { presentationFromIR, updatePresentationIRFromSnapshot, visualFromIR } from './presentationBridge';
import { isAnalysisKind, normalizeAnalysisRoles, rolesForKindChange } from './analysisRoles';
import type { RemoteHistory } from './remoteHistory';
import { fetchProject, useRemoteContext } from './remoteSession';
import { PaneSkeleton } from '../skeleton/RouteSkeletons';
import './authoring.css';
import type {
  AgentMessage,
  AgentProposal,
  Document,
  Filter,
  Metric,
  Operation,
  PresentationIR,
  RemoteDraftRequest,
  RemoteDurableVersion,
  RemoteEdits,
  RemotePresentationOperation,
  RemoteRollbackRequest,
  RemoteSaveState,
  RemoteVersionMetadata,
  PresentationSnapshot,
  SemanticDiff,
  Version,
  VisualLayoutSpec,
  VisualOperation,
} from './types';
import {
  addVisual,
  materializeVisuals,
  removeVisual,
  updateVisual,
} from './visualOperations';
import {
  applyOps,
  buildRemoteDraftRequest,
  buildRemoteRollbackRequest,
  createPresentation,
  getHeadVersion,
  getPublishedVersion,
  joinRemoteEdits,
  newRemoteIdempotencyKey,
  presentationOpsFromVisualOps,
  remoteBaseFromVersion,
  remoteHeadDocument,
  rollback,
} from './versioning';
import { counted, pageLabel, tr } from '../uiText';
import { contentCounts, versionStatus } from './historyLabels';

export interface RemoteAuthoringConfig {
  endpoint: string;
  projectId: string;
  authToken?: string;
  trustedApiBaseUrl?: string;
  getAccessToken?: () => string | Promise<string>;
  principal?: PublicationPrincipal;
  sessionEpoch?: number;
  fetchImpl?: typeof fetch;
  viewerHref?: (versionId: string) => string;
}

export type AuthoringPaneKey = 'agent' | 'data' | 'filters' | 'visual';

const narrowQuery = '(max-width: 900px)';

export interface LocalPersistenceBootstrap {
  readonly blockedByLoadError: boolean;
  readonly datasetError: string;
  readonly loadError: string;
  readonly token?: LocalDraftToken;
}

export interface VisualAuthoringEditorProps {
  headerNavigation?: React.ReactNode;
  labels?: Partial<Record<'canvas' | 'changes' | 'versions' | 'projects' | 'saved_locally' | 'visualizations' | 'filters' | 'data' | 'undo' | 'redo', string>>;
  assistantTitle?: string;
  agentModels?: readonly AgentModel[];
  agentThinkingLevels?: readonly ThinkingLevel[];
  agentEndpoint?: string;
  initialDocument: Document;
  initialHistory?: RemoteHistory;
  initialVisuals?: VisualLayoutSpec[];
  initialDataset?: LocalDataset | null;
  initialLocalState?: LocalPersistenceBootstrap;
  onDocumentChange?: (doc: Document) => void;
  storageKey?: string;
  permissions?: readonly AuthoringPermission[];
  defaultCollapsedPanes?: readonly AuthoringPaneKey[];
  onRequestPublication?: (version: number) => void;
  onManageConnections?: () => void;
  onImportDashboard?: () => void;
  projectName?: string;
  openConnections?: boolean;
  remote?: RemoteAuthoringConfig;
  loadFiltersPanel?: () => Promise<{ FiltersPanel: React.ComponentType<FiltersPanelProps> }>;
}

type WorkspaceView = 'canvas' | 'changes' | 'history';

type HistoryIntent = 'edit' | 'undo' | 'redo';
interface SessionTransition { before: number; after: number }
interface DurableHead { version_number: number; checksum: string }
const SESSION_HISTORY_LIMIT = 50;

let cachedFiltersPanel: React.ComponentType<FiltersPanelProps> | null = null;
let cachedAssistantPanel: React.ComponentType<DeferredAssistantProps> | null = null;
const EMPTY_HISTORY: ReturnType<RemoteHistory['snapshot']> = { details: new Map(), error: '', loading: false, page: null, pending: new Set(), retry: null };
const subscribeEmptyHistory = () => () => {};
const HistoryView = lazy(() => import('./HistoryViews').then((module) => ({ default: module.HistoryView })));
const HistoryPreviewHeader = lazy(() => import('./HistoryViews').then((module) => ({ default: module.HistoryPreviewHeader })));
const InteractionRules = lazy(() => import('./InteractionRules'));
const ChangesView = lazy(() => import('./HistoryViews').then((module) => ({ default: module.ChangesView })));

const fieldTypeLabels = (): Record<string, string> => ({
  binary: tr('binario', 'binary'), boolean: tr('booleano', 'boolean'), date: tr('fecha', 'date'), datetime: tr('fecha y hora', 'date and time'),
  decimal: tr('número', 'number'), integer: tr('número entero', 'whole number'), string: tr('texto', 'text'), time: tr('hora', 'time'),
  unknown: tr('tipo desconocido', 'unknown type'), variant: tr('tipo variable', 'variant type'),
});

export const VisualAuthoringEditor: React.FC<VisualAuthoringEditorProps> = ({
  headerNavigation,
  labels,
  assistantTitle,
  agentModels,
  agentThinkingLevels,
  agentEndpoint,
  initialDocument,
  initialHistory,
  initialVisuals = [],
  initialDataset = null,
  initialLocalState,
  onDocumentChange,
  storageKey,
  permissions = ALL_AUTHORING_PERMISSIONS,
  defaultCollapsedPanes = [],
  onRequestPublication,
  onManageConnections,
  onImportDashboard,
  projectName,
  openConnections = false,
  remote,
  loadFiltersPanel,
}) => {
  const [lang, setLang] = useDemoLang();
  const t = { ...DEMO_TEXTS[lang], ...labels };
  const remoteMode = remote !== undefined;
  const [doc, setDoc] = useState<Document>(() => (
    remoteMode ? initialDocument : withInitialVisuals(initialDocument, initialVisuals)
  ));
  const [dataset, setDataset] = useState<LocalDataset | null>(initialDataset);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [proposal, setProposal] = useState<AgentProposal | null>(null);
  const [agentResponse, setAgentResponse] = useState('');
  const [agentHistory, setAgentHistory] = useState<AgentMessage[]>([]);
  const [agentBusy, setAgentBusy] = useState(false);
  const agentRequest = useRef<AbortController | null>(null);
  useEffect(() => () => agentRequest.current?.abort(), []);
  const [view, setView] = useState<WorkspaceView>('canvas');
  const [validationError, setValidationError] = useState('');
  const [initialLocalBootstrap] = useState<LocalPersistenceBootstrap>(() => {
    if (initialLocalState) {return initialLocalState;}
    if (remoteMode || !storageKey || typeof window === 'undefined') {
      return { blockedByLoadError: false, datasetError: '', loadError: '', token: undefined };
    }
    const inspected = inspectDraftToken(window.localStorage, storageKey);
    if (inspected.status === 'ok') {
      return { blockedByLoadError: false, datasetError: '', loadError: '', token: inspected.token };
    }
    return {
      blockedByLoadError: true,
      datasetError: '',
      loadError: formatLocalLoadError(inspected),
      token: undefined,
    };
  });
  const localWriterIdRef = useRef<string>(createLocalWriterId());
  const localTokenRef = useRef<LocalDraftToken | undefined>(initialLocalBootstrap.token);
  const persistedLocalRef = useRef<{ dataset: LocalDataset | null; doc: Document; storageKey: string | undefined }>({
    dataset,
    doc,
    storageKey,
  });
  const [storageError, setStorageError] = useState(() => initialLocalBootstrap.loadError);
  const [datasetStorageError, setDatasetStorageError] = useState(() => initialLocalBootstrap.datasetError);
  const [localBlockedByLoadError, setLocalBlockedByLoadError] = useState(() => initialLocalBootstrap.blockedByLoadError);
  const [localConflict, setLocalConflict] = useState(false);
  const [saveAttempt, setSaveAttempt] = useState(0);
  const [forceSaveAttempt, setForceSaveAttempt] = useState(0);
  const lastSaveAttemptRef = useRef(0);
  const lastForceSaveAttemptRef = useRef(0);
  const localSaveSeqRef = useRef(0);
  const editorMountedRef = useRef(true);
  useEffect(() => {
    editorMountedRef.current = true;
    return () => { editorMountedRef.current = false; };
  }, []);
  const localUnsaved = !remoteMode && Boolean(storageError || datasetStorageError || localConflict || localBlockedByLoadError);
  const [importingCsv, setImportingCsv] = useState(false);
  const [dataPaneCollapsed, setDataPaneCollapsed] = useState(defaultCollapsedPanes.includes('data'));
  const [dataSearch, setDataSearch] = useState('');
  const dataSearchRef = useRef<HTMLInputElement | null>(null);
  const [inspectorCollapsed, setInspectorCollapsed] = useState(defaultCollapsedPanes.includes('visual'));
  const [desktopFiltersCollapsed, setFiltersCollapsed] = useState(defaultCollapsedPanes.includes('filters'));
  const [desktopAgentCollapsed, setAgentCollapsed] = useState(defaultCollapsedPanes.includes('agent'));
  const [narrow, setNarrow] = useState(() => typeof window !== 'undefined' && (window.matchMedia?.(narrowQuery).matches ?? window.innerWidth <= 900));
  const [drawer, setDrawer] = useState<AuthoringPaneKey | null>(null);
  const workspace = useRef<HTMLDivElement>(null);
  const [optionsOpen, setOptionsOpen] = useState(false);
  const optionsLabel = lang === 'es' ? 'Opciones del proyecto' : 'Project options';
  const optionsPanel = usePanelFocus<HTMLDivElement>(narrow && optionsOpen);
  const paneBar = useRef<HTMLDivElement>(null);
  const filtersCollapsed = narrow ? drawer !== 'filters' : desktopFiltersCollapsed;
  const agentCollapsed = narrow ? drawer !== 'agent' : desktopAgentCollapsed;
  const paneNames = { visual: t.visualizations, filters: t.filters, data: t.data, agent: assistantTitle ?? t.assistant };
  const paneFocus = useRef<AuthoringPaneKey | null>(null);
  const panes = useRef<HTMLDivElement>(null);
  const togglePane = (key: AuthoringPaneKey, collapsed: boolean) => {
    paneFocus.current = key;
    const setters = { visual: setInspectorCollapsed, filters: setFiltersCollapsed, data: setDataPaneCollapsed, agent: setAgentCollapsed };
    setters[key](collapsed);
  };
  useLayoutEffect(() => {
    if (!paneFocus.current || narrow) {return;}
    panes.current?.querySelector<HTMLElement>(`[data-pane-toggle="${paneFocus.current}"]`)?.focus();
    paneFocus.current = null;
  }, [inspectorCollapsed, filtersCollapsed, dataPaneCollapsed, agentCollapsed, narrow]);
  const paneStrip = (key: AuthoringPaneKey, label: string) => (
    <button aria-expanded={false} aria-label={label} className="dv-side-strip" data-pane-toggle={key} onClick={() => togglePane(key, false)} type="button">
      <span aria-hidden="true" className="dv-side-strip-label">{paneNames[key]}</span>
    </button>
  );
  useEffect(() => {
    const media = window.matchMedia?.(narrowQuery);
    const resize = () => {
      const next = media?.matches ?? window.innerWidth <= 900;
      setNarrow(next);
      if (!next) {setDrawer(null); setOptionsOpen(false);}
    };
    if (media) {
      media.addEventListener('change', resize);
      return () => media.removeEventListener('change', resize);
    }
    window.addEventListener('resize', resize);
    return () => window.removeEventListener('resize', resize);
  }, []);
  useLayoutEffect(() => {
    if (!drawer) {return;}
    const toggle = paneBar.current?.querySelector<HTMLButtonElement>('[aria-expanded="true"]');
    toggle?.focus({ preventScroll: true });
    const onKey = (event: KeyboardEvent) => {
      if (event.isComposing || event.defaultPrevented) {return;}
      if (event.key === 'Escape') {
        event.preventDefault();
        setDrawer(null);
      }
      const dialog = paneBar.current?.parentElement;
      if (event.key !== 'Tab' || !dialog) {return;}
      const controls = [...dialog.querySelectorAll<HTMLElement>('button, input, select, textarea, a[href], summary, [tabindex]')]
        .filter((item) => item.tabIndex >= 0 && !item.matches(':disabled') && !item.closest('[hidden], [inert]') && item.checkVisibility?.() !== false);
      const first = controls[0];
      const last = controls.at(-1);
      if (!dialog.contains(document.activeElement) || document.activeElement === (event.shiftKey ? first : last)) {
        event.preventDefault();
        (event.shiftKey ? last : first)?.focus();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('keydown', onKey);
      toggle?.focus({ preventScroll: true });
    };
  }, [drawer]);
  const [AssistantPanel, setAssistantPanel] = useState<React.ComponentType<DeferredAssistantProps> | null>(
    () => agentCollapsed ? null : cachedAssistantPanel,
  );
  const [assistantLoadFailed, setAssistantLoadFailed] = useState(false);
  const [assistantLoadAttempt, setAssistantLoadAttempt] = useState(0);
  useEffect(() => {
    if (agentCollapsed || AssistantPanel) {return;}
    if (cachedAssistantPanel) {
      setAssistantPanel(() => cachedAssistantPanel);
      return;
    }
    let cancelled = false;
    setAssistantLoadFailed(false);
    void loadDeferredAssistant().then((module) => {
      cachedAssistantPanel = module.DeferredAssistant;
      if (!cancelled) {setAssistantPanel(() => module.DeferredAssistant);}
    }).catch(() => {
      if (!cancelled) {setAssistantLoadFailed(true);}
    });
    return () => {cancelled = true;};
  }, [agentCollapsed, AssistantPanel, assistantLoadAttempt]);
  const [pageMenu, setPageMenu] = useState<{ openerId?: string; pageId: string; x: number; y: number } | null>(null);
  const pageMenuRef = useRef<HTMLDivElement | null>(null);
  const visualMenuRef = useRef<HTMLDivElement | null>(null);
  const [copiedVisual, setCopiedVisual] = useState<{ id: string; project: string } | null>(null);
  const [visualMenu, setVisualMenu] = useState<{ openerId?: string; visualId: string; x: number; y: number } | null>(null);
  const [referencedVisualId, setReferencedVisualId] = useState<string | null>(null);
  const [agentPrefill, setAgentPrefill] = useState('');
  const [zoom, setZoom] = useState(80);
  const [dismissedRuntime, setDismissedRuntime] = useState<CanvasRuntime>();
  const [autoFit, setAutoFit] = useState(true);
  const [paneWidths, setPaneWidths] = useState({ agent: 240, data: 240, filters: 240, visual: 280 });
  const [undoStack, setUndoStack] = useState<SessionTransition[]>([]);
  const [redoStack, setRedoStack] = useState<SessionTransition[]>([]);
  const [historyNotice, setHistoryNotice] = useState('');
  const expectedHistoryHead = useRef<number | DurableHead | null>(null);
  const paneResizeCleanup = useRef<(() => void) | null>(null);
  const canvasViewportRef = useRef<HTMLDivElement | null>(null);
  const [renamingPage, setRenamingPage] = useState<{ id: string; value: string } | null>(null);
  const renameReturnFocus = useRef<string | null>(null);
  useLayoutEffect(() => {
    if (!renamingPage && renameReturnFocus.current) {
      document.getElementById(`dv-page-tab-${renameReturnFocus.current}`)?.focus();
      renameReturnFocus.current = null;
    }
  }, [renamingPage]);
  const movedPage = useRef<string | null>(null);
  const pageTabsRef = useRef<HTMLDivElement | null>(null);
  const [pageScroll, setPageScroll] = useState({ previous: false, next: false });
  const canConsume = hasAuthoringPermission(permissions, 'consume');
  const canAuthor = hasAuthoringPermission(permissions, 'author') && view !== 'history';
  const canRequestPublish = hasAuthoringPermission(permissions, 'request_publish');
  const canRevert = hasAuthoringPermission(permissions, 'revert');
  const canManageConnections = hasAuthoringPermission(permissions, 'manage_connections');
  const importBusyRef = React.useRef(false);
  const canEditPages = canAuthor && !importingCsv && !proposal;

  const [remoteHead, setRemoteHead] = useState<{ version_number: number; checksum: string } | null>(null);
  const [remoteVersionId, setRemoteVersionId] = useState<string | null>(null);
  const [docVersion, setDocVersion] = useState<{ context: symbol; id: string; saved: Version } | null>(null);
  const [runtimeState, setRuntimeState] = useState<(
    | { status: 'loading' }
    | { status: 'unavailable'; message: string; empty: boolean }
    | { status: 'ready'; payload: RuntimePayload }
  ) & { context: symbol; versionId: string } | null>(null);
  const [runtimeNonce, setRuntimeNonce] = useState(0);
  const [connectionsFor, setConnectionsFor] = useState<symbol | null>(null);
  const [remoteState, setRemoteState] = useState<RemoteSaveState>(remoteMode ? 'loading' : 'ready');
  const [remoteError, setRemoteError] = useState('');
  const [finalRefusal, setFinalRefusal] = useState(false);
  const [remoteNotice, setRemoteNotice] = useState('');
  const [historySelection, setHistorySelection] = useState<RemoteVersionMetadata | null>(null);
  const historyReturnFocus = useRef<number | null>(null);
  const [requestingPublication, setRequestingPublication] = useState(false);
  const [publicationCandidate, setPublicationCandidate] = useState<{ context: symbol; id: string; version: number } | null>(null);
  const [publicationFor, setPublicationFor] = useState<{ context: symbol; version: string | null; candidateId: string } | null>(null);
  const [PublicationPanel, setPublicationPanel] = useState<React.ComponentType<PublicationActionsPanelProps> | null>(null);
  const [publicationLoadFailed, setPublicationLoadFailed] = useState(false);
  const [publicationLoadAttempt, setPublicationLoadAttempt] = useState(0);
  const remoteContext = useRemoteContext(remote);
  const remoteSession = useRef<{ context: symbol; controller: AbortController } | null>(null);
  const remoteLoad = useRef(0);
  const historyClient = useRef<RemoteHistory | null>(null);
  const [historySession, setHistorySession] = useState<{ context: symbol; client: RemoteHistory } | null>(null);
  const history = historySession?.context === remoteContext ? historySession.client : null;
  const historyState = useSyncExternalStore(history?.subscribe ?? subscribeEmptyHistory, history?.snapshot ?? (() => EMPTY_HISTORY));
  const remotePublished = historyState.page?.published_version ?? null;
  const isCurrentRemoteSession = (session: typeof remoteSession.current): boolean => Boolean(
    session && session === remoteSession.current && session.context === remoteContext && !session.controller.signal.aborted,
  );
  const pendingRemote = React.useRef<{
    kind: 'draft' | 'rollback';
    request: RemoteDraftRequest | RemoteRollbackRequest;
    idempotencyKey: string;
    baseVersion: number;
    intent: HistoryIntent;
  } | null>(null);
  const waitingEdits = useRef<RemoteEdits[]>([]);
  const savedHead = useRef<DurableHead | null>(null);
  const [undoAfterSave, setUndoAfterSave] = useState(false);
  const unsavedNames = (batch = pendingRemote.current): string => (
    [...new Set([...(batch ? [batch.request] : []), ...waitingEdits.current].map(({ message }) => message))].join(' · ')
  );
  useEffect(() => {
    if (!remoteMode && !localUnsaved) {return;}
    const warn = (event: BeforeUnloadEvent) => { if (localUnsaved || unsavedNames() || undoAfterSave) {event.preventDefault();} };
    window.addEventListener('beforeunload', warn);
    return () => window.removeEventListener('beforeunload', warn);
  }, [remoteMode, undoAfterSave, localUnsaved]);

  const recordTransition = (base: number, nextHead: number | DurableHead, intent: HistoryIntent) => {
    const version = typeof nextHead === 'number' ? nextHead : nextHead.version_number;
    setHistoryNotice(intent === 'edit' ? '' : `${intent === 'undo' ? t.undo : t.redo} · v${version}`);
    const expected = expectedHistoryHead.current;
    const followsSession = (typeof expected === 'number' ? expected : expected?.version_number) === base;
    expectedHistoryHead.current = nextHead;
    if (intent === 'edit') {
      const entry = { after: version, before: base };
      setUndoStack((stack) => [...(followsSession ? stack.slice(-(SESSION_HISTORY_LIMIT - 1)) : []), entry]);
      setRedoStack([]);
    } else if (intent === 'undo') {
      setUndoStack((stack) => stack.slice(0, -1));
      const entry = undoStack.at(-1);
      if (entry) {setRedoStack((stack) => [...stack, entry]);}
    } else {
      setRedoStack((stack) => stack.slice(0, -1));
      const entry = redoStack.at(-1);
      if (entry) {setUndoStack((stack) => [...stack, entry]);}
    }
  };
  const clearSessionHistory = () => {
    setHistoryNotice('');
    expectedHistoryHead.current = null;
    setUndoStack([]);
    setRedoStack([]);
  };

  const remoteSaveLabel: Record<RemoteSaveState, string> = {
    loading: tr('Cargando proyecto remoto…', 'Loading project…'),
    ready: tr('Guardado en el servicio', 'Saved to the service'),
    saving: tr('Guardando en el servicio…', 'Saving to the service…'),
    'server-error': tr('Error del servicio', 'Service error'),
    'stale-conflict': tr('Conflicto de versión', 'Version conflict'),
  };

  const remoteFetch = async (path: string, init: RequestInit = {}): Promise<Response> => {
    if (!remote) {throw new Error(tr('el proyecto no está conectado al servicio', 'the project is not connected to the service'));}
    const session = remoteSession.current;
    if (!session || !isCurrentRemoteSession(session)) {throw new DOMException('Proyecto remoto cambiado', 'AbortError');}
    return fetchProject(remote, session.controller.signal, path, init);
  };

  const fetchPublicationReview = useCallback((path: string, init?: RequestInit) => remoteFetch(path, init), [remoteContext]);
  const publicationOpen = remoteMode && publicationFor?.context === remoteContext && publicationFor.version === remoteVersionId;
  useEffect(() => {
    if (!publicationOpen || PublicationPanel) { return; }
    let cancelled = false;
    setPublicationLoadFailed(false);
    void import('../publication/PublicationActionsPanel').then((module) => {
      if (!cancelled) { setPublicationPanel(() => module.PublicationActionsPanel); }
    }).catch(() => { if (!cancelled) { setPublicationLoadFailed(true); } });
    return () => { cancelled = true; };
  }, [publicationOpen, PublicationPanel, publicationLoadAttempt]);

  const loadRemoteProject = async (conflict: string | false, quiet = false, signal?: AbortSignal, expectedPublished?: number, confirmedHead?: DurableHead): Promise<Document | null> => {
    if (!remoteMode || !remote) {return null;}
    const session = remoteSession.current;
    if (!isCurrentRemoteSession(session) || signal?.aborted) {return null;}
    const load = ++remoteLoad.current;
    if (!conflict && !quiet) {
      setRemoteState('loading');
      setRemoteError('');
    }
    const lost = conflict ? tr(`No se guardó: ${conflict}.`, `Not saved: ${conflict}.`) : '';
    try {
      void loadRuntimeClient().catch(() => null);
      const { RemoteHistory } = await import('./remoteHistory');
      if (!isCurrentRemoteSession(session) || load !== remoteLoad.current || signal?.aborted) {return null;}
      let reading = true;
      const client: RemoteHistory = new RemoteHistory((path) => remoteFetch(path, reading ? { signal } : {}), remote.projectId,
        () => isCurrentRemoteSession(session) && (reading ? load === remoteLoad.current && !signal?.aborted : historyClient.current === client));
      const canonicalHead = await client.bootstrap();
      if (!isCurrentRemoteSession(session) || load !== remoteLoad.current || signal?.aborted) {return null;}
      const page = client.snapshot().page!;
      if (expectedPublished !== undefined && page.published_version !== expectedPublished) {throw new Error(tr('La publicación canónica no coincide con la activación.', 'The published version does not match the activation.'));}
      const nextHead = remoteBaseFromVersion(canonicalHead);
      reading = false;
      historyClient.current = client;
      setHistorySession({ client, context: remoteContext });
      const loaded = remoteHeadDocument({ head: canonicalHead, history: [], project_id: remote.projectId, published_version: page.published_version });
      if (quiet && pendingRemote.current) {return loaded;}
      const expected = confirmedHead ?? expectedHistoryHead.current;
      if (expected !== null && !jsonEqual(expected, nextHead)) {clearSessionHistory();}
      setDoc(loaded);
      setRemoteHead(nextHead);
      setRemoteVersionId(canonicalHead.id);
      setDocVersion({ context: remoteContext, id: canonicalHead.id, saved: getHeadVersion(loaded) });
      setHistorySelection(null);
      if (!quiet) {
        setSelectedId(null);
        setProposal(null);
        if (unsavedNames()) {setUndoAfterSave(false);}
        pendingRemote.current = null;
        waitingEdits.current = [];
      }
      setRemoteState(conflict ? 'stale-conflict' : 'ready');
      setRemoteNotice(conflict
        ? `${tr('El proyecto cambió en el servicio; se cargó la versión vigente y tus cambios pendientes se descartaron.', 'The project changed on the service; the current version was loaded and your pending changes were discarded.')} ${lost}`
        : '');
      return loaded;
    } catch (error: unknown) {
      if (!isCurrentRemoteSession(session) || load !== remoteLoad.current || signal?.aborted || (quiet && pendingRemote.current)) {return null;}
      setRemoteError(`${lost} ${error instanceof Error ? error.message : tr('No se pudo cargar el proyecto remoto.', 'The project could not be loaded.')}`.trim());
      setRemoteState('server-error');
      return null;
    }
  };

  const reloadActivatedPublication = async (record: PublicationRecord, signal: AbortSignal) => {
    const session = remoteSession.current;
    const canonical = await loadRemoteProject(false, true, signal, record.target_version);
    if (!canonical || signal.aborted || !isCurrentRemoteSession(session)) {throw new Error('Canonical publication reload failed');}
    onDocumentChange?.(canonical);
  };

  const persistRemoteMutation = async (batch: NonNullable<typeof pendingRemote.current>): Promise<void> => {
    if (!remoteMode || !remote) {return;}
    const session = remoteSession.current;
    if (!isCurrentRemoteSession(session)) {return;}
    try {
      const path = batch.kind === 'draft'
        ? `/api/projects/${encodeURIComponent(remote.projectId)}/authoring/drafts`
        : `/api/projects/${encodeURIComponent(remote.projectId)}/authoring/rollback`;
      const response = await remoteFetch(path, {
        body: JSON.stringify(batch.request),
        headers: { 'Idempotency-Key': batch.idempotencyKey },
        method: 'POST',
      });
      if (!isCurrentRemoteSession(session)) {return;}
      const body: unknown = await response.json().catch(() => null);
      if (!isCurrentRemoteSession(session)) {return;}
      if (response.ok) {
        pendingRemote.current = null;
        setFinalRefusal(false);
        const version = body as RemoteDurableVersion;
        const confirmedHead = remoteBaseFromVersion(version);
        savedHead.current = batch.kind === 'draft' ? confirmedHead : null;
        setRemoteHead(confirmedHead);
        setRemoteVersionId(version.id);
        setRemoteError('');
        setRemoteNotice('');
        setRemoteState('saving');
        recordTransition(batch.baseVersion, confirmedHead, batch.intent);
        const waiting = waitingEdits.current;
        if (waiting.length > 0) {
          sendDraft(waiting, confirmedHead);
          waitingEdits.current = [];
          return;
        }
        const canonical = await loadRemoteProject(false, true, undefined, undefined, confirmedHead);
        if (canonical && isCurrentRemoteSession(session)) {onDocumentChange?.(canonical);}
        return;
      }
      if (response.status === 409) {
        const lost = unsavedNames(batch);
        pendingRemote.current = null;
        waitingEdits.current = [];
        setUndoAfterSave(false);
        clearSessionHistory();
        await loadRemoteProject(lost);
        return;
      }
      const refusal = describeServiceRefusal('save', response.status, serviceCodeOf(body));
      setFinalRefusal(!refusal.retry);
      setRemoteError(`${refusal.reason}${refusal.showsDetail && errorDetailOf(body) ? ` ${errorDetailOf(body)}` : ''}`);
      setRemoteState('server-error');
    } catch (error: unknown) {
      if (!isCurrentRemoteSession(session)) {return;}
      setRemoteError(error instanceof Error && !(error instanceof TypeError) ? error.message : tr('No se pudo contactar con el servicio. Comprueba tu conexión y reintenta.', 'The service could not be reached. Check your connection and retry.'));
      setRemoteState('server-error');
    }
  };

  const sendDraft = (edits: readonly RemoteEdits[], base: DurableHead): void => {
    const batch = {
      baseVersion: base.version_number,
      idempotencyKey: newRemoteIdempotencyKey(),
      intent: 'edit' as const,
      kind: 'draft' as const,
      request: buildRemoteDraftRequest({ ...joinRemoteEdits(edits), ...base }),
    };
    pendingRemote.current = batch;
    setFinalRefusal(false);
    setRemoteError('');
    setRemoteState('saving');
    void persistRemoteMutation(batch);
  };

  const retryPendingMutation = () => {
    const batch = pendingRemote.current;
    if (!batch) {return;}
    setRemoteError('');
    setRemoteState('saving');
    void persistRemoteMutation(batch);
  };

  const reloadRemoteProject = async () => {
    const session = remoteSession.current;
    setValidationError('');
    const canonical = await loadRemoteProject(false);
    if (canonical && isCurrentRemoteSession(session)) {onDocumentChange?.(canonical);}
  };

  useEffect(() => {
    const session = { context: remoteContext, controller: new AbortController() };
    remoteSession.current = session;
    historyClient.current = null;
    setHistorySession(null);
    const interrupted = unsavedNames() !== '';
    pendingRemote.current = null;
    waitingEdits.current = [];
    setUndoAfterSave(false);
    setDoc(remoteMode ? initialDocument : withInitialVisuals(initialDocument, initialVisuals));
    setRemoteHead(null);
    setRemoteVersionId(null);
    setDocVersion(null);
    setRuntimeState(null);
    setConnectionsFor(openConnections ? remoteContext : null);
    setHistorySelection(null);
    historyReturnFocus.current = null;
    setRemoteError('');
    setRemoteNotice('');
    setRequestingPublication(false);
    setSelectedId(null);
    setPageMenu(null);
    setVisualMenu(null);
    setProposal(null);
    setAgentHistory([]);
    setReferencedVisualId(null);
    setAgentPrefill('');
    setValidationError(interrupted ? tr('La sesión o el proyecto cambió antes de confirmar los últimos cambios. Revisa si se guardaron.', 'The session or project changed before the last changes were confirmed. Check whether they were saved.') : '');
    clearSessionHistory();
    const initialPage = initialHistory?.snapshot().page;
    const initialHead = initialPage?.anchor && initialHistory?.snapshot().details.get(initialPage.anchor.id);
    if (remote && initialHistory && initialHead && initialPage.project_id === remote.projectId) {
      historyClient.current = initialHistory;
      setHistorySession({ client: initialHistory, context: remoteContext });
      setRemoteHead(remoteBaseFromVersion(initialHead));
      setRemoteVersionId(initialHead.id);
      setDocVersion({ context: remoteContext, id: initialHead.id, saved: getHeadVersion(initialDocument) });
      setRemoteState('ready');
    } else if (remoteMode) {void loadRemoteProject(false);}
    else {setRemoteState('ready');}
    return () => {
      session.controller.abort();
      if (remoteSession.current === session) {remoteSession.current = null;}
    };
  }, [remoteContext]);

  const head = getHeadVersion(doc);
  const documentTitle = documentLabel(head.presentation_ir.title || head.model.name, projectName);
  const visibleData = useMemo(() => {
    const query = normalizeDataSearch(dataSearch.trim());
    return {
      entities: head.model.entities.map((entity) => ({
        ...entity,
        fields: entity.fields.filter((field) => !field.hidden
          && normalizeDataSearch(`${modelLabel(entity)}.${modelLabel(field)}`).includes(query)),
      })).filter((entity) => entity.fields.length > 0),
      metrics: head.model.metrics.filter((metric) => normalizeDataSearch(modelLabel(metric)).includes(query)),
    };
  }, [head.model, dataSearch]);
  const matchingFieldsCount = useMemo(
    () => visibleData.entities.reduce((count, entity) => count + entity.fields.length, 0),
    [visibleData.entities],
  );
  const matchingMetricsCount = visibleData.metrics.length;
  const inspected = historySelection ? historyState.details.get(historySelection.id) : null;
  const historical = inspected?.checksum === historySelection?.checksum
    && inspected?.version_number === historySelection?.version_number ? inspected : null;
  const previewingHistory = view === 'history' && Boolean(historical);
  const currentPages = previewingHistory ? historical!.presentation.pages : head.presentation_ir.pages;
  const [activePageId, setActivePageId] = useState<string | null>(null);
  const [historicalPageId, setHistoricalPageId] = useState<string | null>(null);
  const selectedPageId = previewingHistory ? historicalPageId : activePageId;
  const selectPage = (pageId: string) => {
    if (previewingHistory) {setHistoricalPageId(pageId); return;}
    if (pageId !== effectivePageId && proposal) {
      setProposal(null);
      setAgentResponse(tr('Se descartó la propuesta al cambiar de página.', 'Changing pages dismissed the proposal.'));
    }
    setActivePageId(pageId);
  };
  const effectivePageId = (selectedPageId && currentPages.some((p) => p.page_id === selectedPageId))
    ? selectedPageId
    : (currentPages[0]?.page_id ?? 'canvas');
  const menuPage = currentPages.find((page) => page.page_id === pageMenu?.pageId);
  const shownPresentation = useRef<PresentationSnapshot | null>(null);
  const activePresentation = useMemo(() => {
    const next = presentationFromIR(head.presentation_ir, effectivePageId);
    if (!shownPresentation.current || !jsonEqual(shownPresentation.current, next)) {shownPresentation.current = next;}
    return shownPresentation.current;
  }, [head.presentation_ir, effectivePageId]);

  useLayoutEffect(() => {
    if (movedPage.current) {document.getElementById(`dv-page-tab-${movedPage.current}`)?.focus();}
    movedPage.current = null;
  }, [currentPages]);

  const updatePageScroll = () => {
    const node = pageTabsRef.current;
    if (!node) {return;}
    const previous = node.scrollLeft > 1;
    const next = node.scrollLeft + node.clientWidth < node.scrollWidth - 1;
    setPageScroll((current) => current.previous === previous && current.next === next ? current : { previous, next });
  };

  useEffect(() => {
    const node = pageTabsRef.current;
    if (!node) {return;}
    const revealSelection = () => {
      const selectedTab = node.querySelector<HTMLElement>('input') ?? node.querySelector<HTMLElement>('[aria-selected="true"]');
      if (selectedTab && node.clientWidth > 0) {
        const left = selectedTab.offsetLeft;
        const right = left + selectedTab.offsetWidth;
        if (left < node.scrollLeft || selectedTab.offsetWidth > node.clientWidth) {node.scrollLeft = left;}
        else if (right > node.scrollLeft + node.clientWidth) {node.scrollLeft = right - node.clientWidth;}
      }
      updatePageScroll();
    };
    revealSelection();
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(revealSelection);
    observer?.observe(node);
    window.addEventListener('resize', revealSelection);
    return () => {
      observer?.disconnect();
      window.removeEventListener('resize', revealSelection);
    };
  }, [currentPages, effectivePageId, renamingPage?.id]);

  const scrollPages = (direction: number) => {
    const node = pageTabsRef.current;
    if (!node) {return;}
    node.scrollLeft = Math.max(0, Math.min(node.scrollWidth - node.clientWidth, node.scrollLeft + direction * node.clientWidth));
    updatePageScroll();
  };

  const headFingerprint = head.dataset_fingerprint ?? null;
  const activeDataset = dataset && headFingerprint !== null && datasetFingerprint(dataset) === headFingerprint
    ? dataset
    : null;
  const datasetMissing = !remoteMode && headFingerprint !== null && !activeDataset;
  const published = remoteMode ? null : getPublishedVersion(doc);
  const historyPage = historyState.page;
  const comparisonSelector = historyPage?.published_version_id && historyPage.published_version !== null
    ? { id: historyPage.published_version_id, version_number: historyPage.published_version }
    : historyPage?.versions[1] ?? null;
  const comparison = remoteMode && comparisonSelector ? historyState.details.get(comparisonSelector.id) : null;
  const localComparison = published ?? doc.versions.at(-2);
  const comparisonModel = remoteMode ? comparison?.semantic : localComparison?.model;
  const comparisonPresentation = remoteMode ? comparison?.presentation : localComparison?.presentation_ir;
  const comparisonInteraction = remoteMode ? comparison?.interaction : localComparison?.interaction_ir;
  useLayoutEffect(() => {
    history?.pinDetails(historySelection?.id, comparisonSelector?.id);
  }, [history, historySelection?.id, comparisonSelector?.id]);
  useEffect(() => {
    if (!remoteMode || view !== 'changes') { return; }
    if (comparisonSelector) { void history?.inspect(comparisonSelector); }
    else if (historyPage?.has_more) { void history?.more(); }
  }, [history, remoteMode, view, comparisonSelector?.id, historyPage?.has_more]);
  const historicalPresentation = useMemo(() => historical ? presentationFromIR(historical.presentation, effectivePageId) : null, [historical, effectivePageId]);
  useEffect(() => {
    if (view !== 'history') { return; }
    if (!historical && historyReturnFocus.current !== null) {
      document.querySelector<HTMLButtonElement>(tr(`button[aria-label="Ver versión ${historyReturnFocus.current}"]`, `button[aria-label="View version ${historyReturnFocus.current}"]`))?.focus();
      historyReturnFocus.current = null;
    }
  }, [view, historical]);
  const selected = activePresentation.visuals.find((visual) => visual.id === selectedId) ?? null;
  useEffect(() => {
    if (!agentRequest.current) {return;}
    agentRequest.current.abort();
    agentRequest.current = null;
    setAgentBusy(false);
    setAgentResponse(tr('El dashboard cambió durante la consulta. Vuelve a enviar tu solicitud con la versión actual.', 'The dashboard changed during the request. Send your request again with the current version.'));
  }, [head.number, effectivePageId]);
  const preview = useMemo(() => {
    if (!proposal) {return { presentation: activePresentation, error: '' };}
    try {
      return { error: '', presentation: materializeVisuals(activePresentation, proposal.visual_ops) };
    } catch (error: unknown) {
      return {
        error: error instanceof Error ? error.message : tr('Error desconocido', 'Unknown error'),
        presentation: activePresentation,
      };
    }
  }, [activePresentation, proposal]);
  const canvasVersionId = docVersion?.context === remoteContext ? docVersion.id : null;
  const historyVersionId = historical?.id ?? null;
  const runtimeTarget = remoteMode ? (view === 'history' ? historyVersionId : canvasVersionId) : null;
  useEffect(() => {
    if (!remote || !runtimeTarget) {return;}
    const session = remoteSession.current;
    if (!session || !isCurrentRemoteSession(session)) {return;}
    const controller = new AbortController();
    const abort = () => controller.abort();
    session.controller.signal.addEventListener('abort', abort);
    const stamp = { context: remoteContext, versionId: runtimeTarget };
    const current = () => !controller.signal.aborted && isCurrentRemoteSession(session);
    setRuntimeState({ ...stamp, status: 'loading' });
    void fetchRuntime({
      authToken: remote.authToken,
      baseUrl: remote.endpoint,
      trustedApiBaseUrl: remote.trustedApiBaseUrl,
      fetchImpl: remote.fetchImpl as RuntimeFetch | undefined,
      signal: controller.signal,
      versionId: runtimeTarget,
    }).then((payload) => {
      if (current()) {setRuntimeState({ ...stamp, payload, status: 'ready' });}
    }).catch((error: unknown) => {
      if (current() && error instanceof Error && error.message) {
        setRuntimeState({ ...stamp, empty: error instanceof RuntimeLoadError && error.code === 'not_materialized', message: error.message, status: 'unavailable' });
      }
    });
    return () => {
      controller.abort();
      session.controller.signal.removeEventListener('abort', abort);
    };
  }, [remoteContext, runtimeTarget, runtimeNonce]);
  const runtimeForTarget = runtimeState && runtimeTarget && runtimeState.context === remoteContext
    && runtimeState.versionId === runtimeTarget ? runtimeState : null;
  const isPowerBi = head.presentation_ir.metadata?.origin === 'power_bi';
  const canvasBaseline = useMemo(() => view === 'history' ? historicalPresentation?.visuals
    : docVersion && presentationFromIR(docVersion.saved.presentation_ir, effectivePageId).visuals,
  [view, historicalPresentation, docVersion, effectivePageId]);
  const modelChanged = useMemo(() => view === 'canvas' && Boolean(proposal?.semantic_ops.length
    || (docVersion && !jsonEqual(docVersion.saved.model, head.model))), [view, proposal, docVersion, head.model]);
  const canvasTarget = useMemo(() => remote && runtimeTarget && runtimeForTarget?.status === 'ready' ? {
    authToken: remote.authToken,
    baseUrl: remote.trustedApiBaseUrl ?? remote.endpoint,
    fetchImpl: remote.fetchImpl as RuntimeFetch | undefined,
    materializationToken: runtimeForTarget.payload.materialization_token,
    runtimeEndpoint: runtimeEndpointFor(runtimeTarget, remote.endpoint),
  } : undefined, [remoteContext, runtimeTarget, runtimeForTarget]);
  const loadTotals = useMemo((): LoadTotals | undefined => {
    if (!canvasTarget || !canConsume) {return undefined;}
    const { baseUrl: trustedApiBaseUrl, ...target } = canvasTarget;
    return async (visuals, signal) => {
      const { refreshVisuals } = await loadQueryClient();
      signal.throwIfAborted();
      const windows = new WeakMap<object, boolean>();
      return completeTotals(await refreshVisuals({
        ...target, signal, trustedApiBaseUrl, visuals,
        onWindow: (data, more) => windows.set(data, more),
        predicatesFor: () => [],
      }), windows);
    };
  }, [canConsume, canvasTarget]);
  const canvasRuntime = useMemo((): CanvasRuntime | undefined => {
    if (!remoteMode) {return undefined;}
    if (!runtimeForTarget || runtimeForTarget.status === 'loading' || !canvasBaseline) {return { status: 'loading' };}
    if (runtimeForTarget.status === 'unavailable') {return { message: runtimeForTarget.message, status: 'unavailable' };}
    return { baseline: canvasBaseline, loadTotals, modelChanged, payload: runtimeForTarget.payload, status: 'ready' };
  }, [remoteMode, runtimeForTarget, canvasBaseline, loadTotals, modelChanged]);
  const canvasImages = useMemo(() => (remote && runtimeTarget ? {
    authToken: remote.authToken,
    baseUrl: remote.trustedApiBaseUrl ?? remote.endpoint,
    endpoint: runtimeEndpointFor(runtimeTarget, remote.endpoint),
    fetchImpl: remote.fetchImpl as RuntimeFetch | undefined,
  } : {}), [remote?.authToken, remote?.endpoint, remote?.trustedApiBaseUrl, remote?.fetchImpl, runtimeTarget]);
  const canvasAnalyze = useMemo<RequestAnalysis | undefined>(() => canvasTarget
    ? (request, signal) => requestAnalysis({ ...canvasTarget, authorDetails: true }, request, signal)
    : undefined, [canvasTarget]);

  const [filterDraft, setFilterDraft] = useState<FilterDraftState>({ fieldKey: 'sales.Region', operator: 'eq', values: [''] });
  const [FiltersView, setFiltersView] = useState<React.ComponentType<FiltersPanelProps> | null>(
    () => (!loadFiltersPanel && !filtersCollapsed ? cachedFiltersPanel : null),
  );
  const [filtersLoadFailed, setFiltersLoadFailed] = useState(false);
  const [filtersLoadAttempt, setFiltersLoadAttempt] = useState(0);
  useEffect(() => {
    if (filtersCollapsed || FiltersView) {return;}
    if (!loadFiltersPanel && cachedFiltersPanel) {
      setFiltersView(() => cachedFiltersPanel);
      return;
    }
    let cancelled = false;
    setFiltersLoadFailed(false);
    const loader = loadFiltersPanel ?? (() => import('./FiltersPanel'));
    void loader().then((module) => {
      if (!loadFiltersPanel) {cachedFiltersPanel = module.FiltersPanel;}
      if (!cancelled) {setFiltersView(() => module.FiltersPanel);}
    }).catch(() => {
      if (!cancelled) {setFiltersLoadFailed(true);}
    });
    return () => {cancelled = true;};
  }, [filtersCollapsed, FiltersView, filtersLoadAttempt, loadFiltersPanel]);

  const getConnectionsToken = useCallback(() => {
    if (remote?.getAccessToken) {return remote.getAccessToken();}
    if (!remote?.authToken) {return '';}
    validateLegacyAuthTarget(remote.endpoint || '/', remote.trustedApiBaseUrl ?? remote.endpoint);
    return remote.authToken;
  }, [remote?.getAccessToken, remote?.authToken, remote?.endpoint, remote?.trustedApiBaseUrl]);
  const connectionsOpen = remoteMode && connectionsFor === remoteContext;
  const connectionsPanel = usePanelFocus<HTMLDivElement>(connectionsOpen && canManageConnections);
  const [ConnectionPanel, setConnectionPanel] = useState<React.ComponentType<DataConnectionsPanelProps> | null>(null);
  const [connectionsLoadFailed, setConnectionsLoadFailed] = useState(false);
  const [connectionsLoadAttempt, setConnectionsLoadAttempt] = useState(0);
  useEffect(() => {
    if (!connectionsOpen || ConnectionPanel) {return;}
    let cancelled = false;
    setConnectionsLoadFailed(false);
    void import('../connections/DataConnectionsPanel').then((module) => {
      if (!cancelled) {setConnectionPanel(() => module.DataConnectionsPanel);}
    }).catch(() => {
      if (!cancelled) {setConnectionsLoadFailed(true);}
    });
    return () => {cancelled = true;};
  }, [connectionsOpen, ConnectionPanel, connectionsLoadAttempt]);
  const canImportConnections = hasAuthoringPermission(permissions, 'author') && canManageConnections
    && remoteState === 'ready' && view !== 'history' && !proposal;
  const handleConnectionImported = async (version: RemoteDurableVersion): Promise<void> => {
    const session = remoteSession.current;
    if (!remote || !session || !isCurrentRemoteSession(session) || version.project_id !== remote.projectId) {
      throw new Error(tr('El proyecto remoto cambió durante la importación.', 'The project changed during the import.'));
    }
    const lost = unsavedNames();
    pendingRemote.current = null;
    waitingEdits.current = [];
    setUndoAfterSave(false);
    setProposal(null);
    const canonical = await loadRemoteProject(lost || false, true);
    if (!isCurrentRemoteSession(session)) {throw new Error(tr('El proyecto remoto cambió durante la importación.', 'The project changed during the import.'));}
    if (!canonical || getHeadVersion(canonical).number < version.version_number) {
      setRemoteError(tr(`La versión v${version.version_number} se guardó, pero no se pudo leer su estado canónico. Recarga desde el servicio.`, `Version v${version.version_number} was saved, but its state could not be read. Reload from the service.`));
      setRemoteState('server-error');
      throw new Error(tr('Lectura canónica no disponible tras la importación.', 'The saved version could not be read after the import.'));
    }
    setRuntimeNonce((value) => value + 1);
    onDocumentChange?.(canonical);
  };

  const currentDiff: SemanticDiff = useMemo(() => diff(comparisonModel ?? head.model, head.model), [comparisonModel, head.model]);
  const canonicalChanges = useMemo(() => comparisonPresentation && comparisonInteraction
    ? diffCanonicalAuthoring(
        { presentation: comparisonPresentation, interaction: comparisonInteraction },
        { presentation: head.presentation_ir, interaction: head.interaction_ir },
      )
    : [], [comparisonPresentation, comparisonInteraction, head.presentation_ir, head.interaction_ir]);

  useEffect(() => {
    const previous = document.title;
    return () => { document.title = previous; };
  }, []);

  useEffect(() => {
    document.title = `${documentTitle} · DataVIZ Studio`;
  }, [documentTitle]);

  useEffect(() => {
    if (remoteMode || !storageKey || typeof window === 'undefined') {
      localSaveSeqRef.current += 1;
      return;
    }
    if (persistedLocalRef.current.storageKey !== storageKey) {
      localSaveSeqRef.current += 1;
      persistedLocalRef.current = { dataset, doc, storageKey };
      const inspected = inspectDraftToken(window.localStorage, storageKey);
      if (inspected.status === 'ok') {
        localTokenRef.current = inspected.token;
        setLocalBlockedByLoadError(false);
        setLocalConflict(false);
        setStorageError('');
      } else {
        localTokenRef.current = undefined;
        setLocalBlockedByLoadError(true);
        setLocalConflict(false);
        setStorageError(formatLocalLoadError(inspected));
      }
      return;
    }

    const changed = persistedLocalRef.current.doc !== doc || persistedLocalRef.current.dataset !== dataset;
    const forced = forceSaveAttempt > lastForceSaveAttemptRef.current;
    const retried = saveAttempt > lastSaveAttemptRef.current;
    if (!changed && !forced && !retried) {return;}

    lastForceSaveAttemptRef.current = forceSaveAttempt;
    lastSaveAttemptRef.current = saveAttempt;

    if ((localBlockedByLoadError || localConflict) && !forced) {return;}

    const mySeq = ++localSaveSeqRef.current;
    const snapshotKey = storageKey;
    const snapshotDoc = doc;
    const snapshotDataset = dataset;

    withLocalStorageLock(
      `dataviz.local.draft:${snapshotKey}`,
      () => {
        if (localSaveSeqRef.current !== mySeq) {return null;}
        return saveLocalProject(
          window.localStorage,
          snapshotKey,
          { dataset: snapshotDataset, document: snapshotDoc },
          {
            expectedToken: forced ? undefined : localTokenRef.current,
            force: forced,
            writerId: localWriterIdRef.current,
          },
        );
      },
      (result) => {
        if (!result || !editorMountedRef.current || localSaveSeqRef.current !== mySeq) {return;}
        if (result.ok) {
          localTokenRef.current = result.token;
          persistedLocalRef.current = { dataset: snapshotDataset, doc: snapshotDoc, storageKey: snapshotKey };
          setStorageError('');
          setDatasetStorageError('');
          setLocalConflict(false);
          setLocalBlockedByLoadError(false);
          return;
        }
        if (result.kind === 'conflict') {
          setLocalConflict(true);
          setStorageError(result.message);
          return;
        }
        setStorageError(tr(
          `El cambio sigue abierto, pero no se pudo guardar localmente. ${result.message}`,
          `The change is still open, but it could not be saved locally. ${result.message}`,
        ));
      },
      (error: unknown) => {
        if (!editorMountedRef.current || localSaveSeqRef.current !== mySeq) {return;}
        const detail = error instanceof Error ? ` ${error.message}` : '';
        setStorageError(tr(
          `El cambio sigue abierto, pero no se pudo guardar localmente.${detail}`,
          `The change is still open, but it could not be saved locally.${detail}`,
        ));
      },
    );
  }, [doc, dataset, storageKey, remoteMode, saveAttempt, forceSaveAttempt, localBlockedByLoadError, localConflict]);

  useEffect(() => {
    if (remoteMode || !storageKey || typeof window === 'undefined') {return;}
    const onStorage = (event: StorageEvent) => {
      if (event.storageArea !== window.localStorage) {return;}
      if (event.key !== null && event.key !== storageKey && event.key !== `${storageKey}.dataset`) {return;}
      const inspected = inspectDraftToken(window.localStorage, storageKey);
      if (inspected.status === 'ok' && jsonEqual(inspected.token, localTokenRef.current)) {return;}
      setLocalConflict(true);
      setStorageError(tr(
        'El borrador cambió en otra pestaña. Recarga la versión guardada o confirma si deseas sobrescribirla.',
        'The draft changed in another tab. Reload the saved version or confirm if you want to overwrite it.',
      ));
    };
    window.addEventListener('storage', onStorage);
    return () => window.removeEventListener('storage', onStorage);
  }, [remoteMode, storageKey]);

  const reloadLocalDraft = () => {
    if (remoteMode || !storageKey || typeof window === 'undefined') {return;}
    localSaveSeqRef.current += 1;
    const result = loadLocalProject(window.localStorage, storageKey);
    if (result.status === 'ok') {
      localTokenRef.current = result.token;
      persistedLocalRef.current = { dataset: result.dataset, doc: result.document, storageKey };
      setDoc(result.document);
      setDataset(result.dataset);
      setSelectedId(null);
      setProposal(null);
      clearSessionHistory();
      setLocalConflict(false);
      setLocalBlockedByLoadError(Boolean(result.datasetError));
      setStorageError('');
      setDatasetStorageError(result.datasetError ?? '');
      onDocumentChange?.(result.document);
      return;
    }
    if (result.status === 'empty') {
      localTokenRef.current = result.token;
      persistedLocalRef.current = { dataset, doc, storageKey };
      setLocalConflict(false);
      setLocalBlockedByLoadError(false);
      setStorageError('');
      setDatasetStorageError('');
      return;
    }
    setLocalBlockedByLoadError(true);
    setStorageError(formatLocalLoadError(result));
  };

  const savingEdit = remoteState === 'saving' && !undoAfterSave
    && (pendingRemote.current ? pendingRemote.current.kind === 'draft' : savedHead.current !== null);
  const editBlock = (applyingProposal = false): string => {
    if (!canAuthor) {return tr('No tienes permiso para crear o modificar este proyecto.', 'You do not have permission to create or change this project.');}
    if (proposal && !applyingProposal) {return tr('Aplica o rechaza la propuesta del agente antes de editar manualmente.', 'Apply or reject the agent proposal before editing manually.');}
    if (importBusyRef.current) {return tr('Espera a que termine la importación de datos antes de editar.', 'Wait for the data import to finish before editing.');}
    if (!remoteMode) {return '';}
    if (savingEdit) {return '';}
    if (remoteState === 'saving') {return tr('Espera a que el servicio confirme el guardado actual.', 'Wait for the service to confirm the current save.');}
    if (remoteState === 'loading') {return tr('El proyecto remoto todavía se está cargando.', 'The project is still loading.');}
    if (remoteState === 'stale-conflict') {return tr('El proyecto cambió en el servicio; usa la versión vigente antes de editar.', 'The project changed on the service; use the current version before editing.');}
    if (remoteState !== 'ready' || !isCurrentRemoteSession(remoteSession.current)) {return tr('Resuelve el error del servicio antes de seguir editando.', 'Resolve the service error before you continue editing.');}
    return remoteHead ? '' : tr('El proyecto remoto no tiene un head durable cargado.', 'The project has no saved version loaded.');
  };

  const saveEdit = (
    edit: { presentation: PresentationIR; interaction?: InteractionIR; semanticOps?: Operation[] },
    message: string,
    presentationOpsFor: (saved: PresentationIR) => RemotePresentationOperation[],
  ): void => {
    const { presentation, interaction = head.interaction_ir, semanticOps = [] } = edit;
    const shown = remoteMode ? { ...doc, versions: [{ ...head, number: head.number - (waitingEdits.current.length > 0 ? 1 : 0) }] } : doc;
    const next = applyOps(shown, semanticOps, { activePageId: effectivePageId, interaction_ir: interaction, message, presentation_ir: presentation });
    const nextHead = getHeadVersion(next);
    if (remoteMode && remoteHead) {
      const edits: RemoteEdits = {
        interaction_ops: interactionOperations(head.interaction_ir, interaction),
        message,
        presentation_ops: presentationOpsFor(nextHead.presentation_ir),
        semantic_ops: semanticOps,
      };
      if (pendingRemote.current) {waitingEdits.current.push(edits);}
      else {sendDraft([edits], (remoteState === 'saving' && savedHead.current) || remoteHead);}
    } else {
      recordTransition(head.number, nextHead.number, 'edit');
      onDocumentChange?.(next);
    }
    setDoc(next);
    setProposal(null);
    setValidationError('');
  };

  const attemptEdit = (save: () => void, applyingProposal = false): boolean => {
    const blocked = editBlock(applyingProposal);
    if (blocked) {
      setValidationError(blocked);
      return false;
    }
    try {
      save();
      return true;
    } catch (error: unknown) {
      setValidationError(error instanceof Error ? error.message : String(error));
      return false;
    }
  };

  const commit = (
    semanticOps: Operation[],
    visualOps: VisualOperation[],
    message: string,
    applyingProposal = false,
  ): boolean => attemptEdit(() => {
    const presentation = updatePresentationIRFromSnapshot(
      head.presentation_ir, materializeVisuals(activePresentation, visualOps), doc.doc_id, effectivePageId,
    );
    const interaction = visualOps.some((op) => op.kind === 'remove')
      ? pruneInteractions(head.interaction_ir, presentation, head.presentation_ir) : undefined;
    const deleted = visualOps.filter((op) => op.kind === 'remove' && !presentation.pages.some((page) => page.visuals.some((item) => item.visual_id === op.visual_id)));
    const cleanup = deleted.length ? removeScopes(head.model, deleted.map((op) => `visual:${op.visual_id}`)) : [];
    saveEdit({ interaction, presentation, semanticOps: [...semanticOps, ...cleanup] }, message,
      (saved) => presentationOpsFromVisualOps(saved, visualOps, effectivePageId));
  }, applyingProposal);

  const addedVisual = useRef<string | null>(null);
  useLayoutEffect(() => {
    if (addedVisual.current === selectedId && selectedId) {
      document.getElementById(`dv-visual-${selectedId}`)?.focus();
    }
    addedVisual.current = null;
  }, [selectedId]);

  const handleAddVisual = (kind: string) => {
    const binding = defaultBindingForModel(kind, head.model);
    const visual = createVisual(kind, activePresentation.visuals.length, {
      data_roles: binding.dataRoles,
      id: newVisualIds(head.presentation_ir, activePresentation.visuals.length + 1, 1)[0],
      title: activeDataset && kind !== 'shape' ? binding.title : undefined,
    });
    const { geometry } = visual;
    geometry.width = Math.min(geometry.width, canvasWidth);
    geometry.height = Math.min(geometry.height, canvasHeight);
    geometry.x = Math.min(geometry.x, canvasWidth - geometry.width);
    geometry.y = Math.min(geometry.y, canvasHeight - geometry.height);
    if (commit([], [addVisual(visual)], tr(`Agregar ${visual.title}`, `Add ${visual.title}`))) {
      addedVisual.current = visual.id;
      setSelectedId(visual.id);
      setDrawer(null);
      setView('canvas');
    }
  };

  const handleCsvImport = async (file: File | undefined) => {
    if (!file) {return;}
    if (remoteMode) {
      setValidationError(tr('No disponible: los datos de este proyecto se administran en el servicio.', 'Not available: the data of this project is managed in the service.'));
      return;
    }
    if (proposal) {
      setValidationError(tr('Aplica o rechaza la propuesta del agente antes de importar datos.', 'Apply or reject the agent proposal before importing data.'));
      return;
    }
    if (file.size > DEFAULT_CSV_LIMITS.maxBytes) {
      setValidationError(
        tr(`El CSV pesa ${Math.round(file.size / (1024 * 1024))} MiB y supera el límite de 2 MiB.`, `The CSV is ${Math.round(file.size / (1024 * 1024))} MiB and exceeds the 2 MiB limit.`),
      );
      return;
    }
    if (importBusyRef.current) {return;}
    importBusyRef.current = true;
    setImportingCsv(true);
    try {
      const [csv, text] = await Promise.all([import('./csv'), file.text()]);
      const parsed = csv.parseLocalCsv(text, file.name);
      const model = csv.semanticModelForDataset(parsed);
      const available = new Set([
        ...parsed.columns.flatMap(({ name }) => [`field:${name}`, `field:${parsed.name}.${name}`]),
        ...model.metrics.map(({ name }) => `measure:${name}`),
      ]);
      const conflict = head.presentation_ir.pages.find(page => page.page_id !== effectivePageId
        && page.visuals.some(visual => {
          const roles = visualFromIR(visual).data_roles;
          return Object.values(roles).some(ref => !available.has(ref))
            || visual.bindings.some(({ field_name }) => !available.has(`field:${field_name}`) && !available.has(`measure:${field_name}`));
        }));
      if (conflict) {
        const page = conflict.display_name || conflict.name;
        setValidationError(tr(
          `El CSV no incluye campos o métricas que usa otra página («${page}»). Conserva las columnas necesarias o cambia los visuales de esa página antes de importar.`,
          `The CSV is missing fields or measures used on another page (“${page}”). Keep the required columns or change the visuals on that page before importing.`,
        ));
        return;
      }
      const semanticOps = csv.semanticReplacementOps(head.model, model);
      const next = applyOps(doc, semanticOps, {
        activePageId: effectivePageId,
        datasetFingerprint: datasetFingerprint(parsed),
        message: tr(`Importar CSV local ${parsed.source_filename}`, `Import local CSV ${parsed.source_filename}`),
        modelMetadata: {
          description: model.description,
          name: model.name,
          schema_version: model.schema_version,
        },
        presentation: { ...activePresentation, visuals: [] },
      });
      setDoc(next);
      clearSessionHistory();
      setDataset(parsed);
      setProposal(null);
      setSelectedId(null);
      setValidationError('');
      setView('canvas');
      onDocumentChange?.(next);
    } catch (error: unknown) {
      setValidationError(error instanceof Error ? error.message : tr('No se pudo importar el CSV.', 'The CSV could not be imported.'));
    } finally {
      importBusyRef.current = false;
      setImportingCsv(false);
    }
  };

  const handleUpdateVisual = (visual: VisualLayoutSpec, message: string) => {
    commit([], [updateVisual(visual)], message);
  };

  const commitPages = (edit: Parameters<typeof saveEdit>[0], message: string): boolean => attemptEdit(
    () => saveEdit(edit, message, (saved) => pageOperations(head.presentation_ir, saved)),
  );

  useEffect(() => () => paneResizeCleanup.current?.(), []);

  const beginPaneResize = (event: React.PointerEvent<HTMLDivElement>, key: keyof typeof paneWidths) => {
    if (paneResizeCleanup.current) {return;}
    event.preventDefault();
    const pointerId = event.pointerId;
    const startX = event.clientX;
    const startWidth = paneWidths[key];
    const onMove = (moveEvent: PointerEvent) => {
      if (moveEvent.pointerId !== pointerId) {return;}
      const maximum = key === 'agent' ? Math.min(960, Math.max(190, window.innerWidth - 80)) : 480;
      const width = Math.min(maximum, Math.max(190, Math.round(startWidth + (startX - moveEvent.clientX))));
      setPaneWidths((current) => ({ ...current, [key]: width }));
    };
    const cleanup = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onUp);
      window.removeEventListener('blur', cleanup);
      paneResizeCleanup.current = null;
    };
    const onUp = (upEvent: PointerEvent) => {if (upEvent.pointerId === pointerId) {cleanup();}};
    paneResizeCleanup.current = cleanup;
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onUp);
    window.addEventListener('blur', cleanup);
  };

  const canvasWidth = activePresentation.canvas.width;
  const canvasHeight = activePresentation.canvas.height;
  const minZoom = narrow ? 15 : 30;
  const fitZoom = (node: HTMLElement) => {
    const { clientWidth, clientHeight } = node;
    if (clientWidth <= 0 || clientHeight <= 0) {return null;}
    const padding = narrow ? 12 : 28;
    const fit = Math.min((clientWidth - padding) / canvasWidth, (clientHeight - padding) / canvasHeight) * 100;
    return Math.min(200, Math.max(minZoom, Math.floor(fit)));
  };
  const readableZoom = narrow && activePresentation.visuals.length > 0;
  const fitToCanvas = () => {
    setAutoFit(!readableZoom);
    const node = canvasViewportRef.current;
    const next = node ? fitZoom(node) : null;
    if (next !== null) {setZoom(next);}
  };
  const changeZoom = (value: number) => {
    setAutoFit(false);
    setZoom(value);
  };

  useEffect(() => {
    const node = canvasViewportRef.current;
    if (!autoFit || !node) {return;}
    const apply = () => {
      const next = fitZoom(node);
      if (next !== null) {setZoom(readableZoom ? Math.max(70, next) : next);}
    };
    apply();
    if (typeof ResizeObserver === 'undefined') {return;}
    const observer = new ResizeObserver(apply);
    observer.observe(node);
    return () => observer.disconnect();
  }, [autoFit, canvasWidth, canvasHeight, narrow, readableZoom, view]);

  useLayoutEffect(() => {
    const menu = pageMenu ?? visualMenu;
    if (!menu) {return;}
    const node = pageMenu ? pageMenuRef.current : visualMenuRef.current;
    const position = () => {
      if (!node) {return;}
      node.style.left = `${Math.max(8, Math.min(menu.x, window.innerWidth - node.offsetWidth - 8))}px`;
      node.style.top = `${Math.max(8, Math.min(menu.y, window.innerHeight - node.offsetHeight - 8))}px`;
    };
    position();
    window.addEventListener('resize', position);
    const opener = document.getElementById(menu.openerId ?? ('pageId' in menu ? `dv-page-tab-${menu.pageId}` : `dv-visual-${menu.visualId}`));
    const items = [...(node?.querySelectorAll<HTMLButtonElement>('button:enabled') ?? [])];
    items[0]?.focus();
    const close = () => {
      setPageMenu(null);
      setVisualMenu(null);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing) {return;}
      if (event.key === 'Escape' || event.key === 'Tab') {close(); return;}
      if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) {return;}
      event.preventDefault();
      const index = document.activeElement instanceof HTMLButtonElement ? items.indexOf(document.activeElement) : -1;
      const next = event.key === 'Home' ? 0 : event.key === 'End' ? -1 : index + (event.key === 'ArrowDown' ? 1 : -1);
      items.at(next % items.length)?.focus();
    };
    window.addEventListener('click', close);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('resize', position);
      window.removeEventListener('click', close);
      window.removeEventListener('keydown', onKey);
      if (document.activeElement === document.body || node?.contains(document.activeElement)) {opener?.focus();}
    };
  }, [pageMenu, visualMenu]);

  const toggleMenu = (event: React.MouseEvent<HTMLButtonElement>, target: { pageId: string } | { visualId: string }) => {
    event.stopPropagation();
    const rect = event.currentTarget.getBoundingClientRect();
    const menu = { openerId: event.currentTarget.id, x: rect.left, y: rect.bottom };
    const isOpen = Boolean(pageMenu ?? visualMenu);
    setPageMenu(!isOpen && 'pageId' in target ? { ...menu, ...target } : null);
    setVisualMenu(!isOpen && 'visualId' in target ? { ...menu, ...target } : null);
  };

  const handleAddPage = () => {
    const ir = head.presentation_ir;
    const base = ir.pages.find((page) => page.page_id === effectivePageId) ?? ir.pages[0];
    if (!base) {return;}
    const pageId = `page-${crypto.randomUUID()}`;
    const displayName = tr(`Página ${ir.pages.length + 1}`, `Page ${ir.pages.length + 1}`);
    const nextIR: PresentationIR = {
      ...ir,
      pages: [...ir.pages, { ...base, display_name: displayName, is_hidden: false, name: pageId, page_id: pageId, properties: {}, visuals: [] }],
    };
    if (commitPages({ presentation: nextIR }, tr(`Agregar página ${displayName}`, `Add page ${displayName}`))) {
      setActivePageId(pageId);
      setSelectedId(null);
    }
  };

  const handleDuplicatePage = (pageId: string) => {
    const ir = head.presentation_ir;
    const source = ir.pages.find((page) => page.page_id === pageId);
    if (!source) {return;}
    const newId = `page-${crypto.randomUUID()}`;
    const copy = duplicatePage(head, source, newId, tr(`${source.display_name} (copia)`, `${source.display_name} (copy)`));
    if (commitPages(copy, tr(`Duplicar página ${source.display_name}`, `Duplicate page ${source.display_name}`))) {
      setActivePageId(newId);
      setSelectedId(null);
    }
  };

  const handleDeletePage = (pageId: string) => {
    const ir = head.presentation_ir;
    if (ir.pages.length <= 1) {
      setValidationError(tr('Debe quedar al menos una página en el dashboard.', 'The dashboard must keep at least one page.'));
      return;
    }
    const page = ir.pages.find((item) => item.page_id === pageId);
    const nextIR: PresentationIR = { ...ir, pages: ir.pages.filter((item) => item.page_id !== pageId) };
    const semanticOps = removeScopes(head.model, [`page:${pageId}`, ...(page?.visuals ?? []).map((item) => `visual:${item.visual_id}`)]);
    if (commitPages({ interaction: pruneInteractions(head.interaction_ir, nextIR, head.presentation_ir), presentation: nextIR, semanticOps }, tr(`Eliminar página ${page?.display_name ?? pageId}`, `Delete page ${page?.display_name ?? pageId}`))) {
      if (activePageId === pageId) {setActivePageId(null);}
      setSelectedId(null);
    }
  };

  const handleRenamePage = (pageId: string, displayName: string) => {
    const ir = head.presentation_ir;
    const nextIR: PresentationIR = {
      ...ir,
      pages: ir.pages.map((page) => (page.page_id === pageId ? { ...page, display_name: displayName } : page)),
    };
    commitPages({ presentation: nextIR }, tr(`Renombrar página a ${displayName}`, `Rename page to ${displayName}`));
  };

  const handleTogglePage = (page: PresentationIR['pages'][number]) => {
    const ir = head.presentation_ir;
    const pages = ir.pages.map((item) => (item === page ? { ...item, is_hidden: !item.is_hidden } : item));
    commitPages({ presentation: { ...ir, pages } }, page.is_hidden
      ? tr(`Mostrar página ${page.display_name}`, `Show page ${page.display_name}`)
      : tr(`Ocultar página ${page.display_name}`, `Hide page ${page.display_name}`));
  };

  const handleMovePage = (pageId: string, step: -1 | 1) => {
    const ir = head.presentation_ir;
    const index = ir.pages.findIndex((page) => page.page_id === pageId);
    if (!ir.pages[index + step]) {return;}
    const pages = [...ir.pages];
    const [page] = pages.splice(index, 1);
    pages.splice(index + step, 0, page);
    if (commitPages({ presentation: { ...ir, pages } }, tr(`Mover página ${page.display_name}`, `Move page ${page.display_name}`))) {
      setActivePageId(effectivePageId);
      movedPage.current = pageId;
    }
  };

  const copyVisualTo = (id: string, pageId: string) => {
    const { pages } = head.presentation_ir;
    const source = pages.find((page) => page.visuals.some((item) => item.visual_id === id));
    const original = source?.visuals.find((item) => item.visual_id === id);
    const target = pages.find((page) => page.page_id === pageId);
    if (!source || !original || !target) {
      setValidationError(tr('El visual copiado ya no existe. Cópialo de nuevo.', 'The copied visual no longer exists. Copy it again.'));
      return;
    }
    const { geometry, name, title } = visualFromIR(original);
    const shown = target.visuals.map((item) => visualFromIR(item));
    const copyOf = (value: string) => source === target ? tr(`${value} copia`, `${value} copy`) : value;
    let suffix = '';
    for (let index = 2; shown.some((item) => item.name === copyOf(name) + suffix); index += 1) {suffix = ` ${index}`;}
    let offset = 0;
    while (shown.some((item) => item.geometry.x === geometry.x + offset && item.geometry.y === geometry.y + offset)) {offset += 28;}
    const width = Math.min(geometry.width, target.width);
    const height = Math.min(geometry.height, target.height);
    const { visualId, ...copy } = duplicateVisual(head, source, original, {
      geometry: { height, width, x: Math.max(0, Math.min(geometry.x + offset, target.width - width)), y: Math.max(0, Math.min(geometry.y + offset, target.height - height)) },
      name: copyOf(name) + suffix,
      title: copyOf(title) + suffix,
    }, target);
    const message = source === target ? tr(`Duplicar ${title}`, `Duplicate ${title}`) : tr(`Pegar ${title}`, `Paste ${title}`);
    const saved = attemptEdit(() => saveEdit(copy, message,
      (next) => presentationOpsFromVisualOps(next, [{ kind: 'add', visual_id: visualId }], pageId)));
    if (saved) {
      setActivePageId(pageId);
      setSelectedId(visualId);
    }
  };

  const clipboardProject = remote?.projectId ?? doc.doc_id;
  const handleCopyVisual = (id: string) => {
    setCopiedVisual({ id, project: clipboardProject });
    setHistoryNotice(tr('Visual copiado', 'Visual copied'));
  };
  const pasteId = copiedVisual?.project === clipboardProject ? copiedVisual.id : null;

  const handleRemove = () => {
    if (!selected) {return;}
    if (commit([], [removeVisual(selected.id)], tr(`Eliminar ${selected.title}`, `Delete ${selected.title}`))) {setSelectedId(null);}
  };

  const handleRemoveForId = (visualId: string) => {
    const visual = activePresentation.visuals.find((item) => item.id === visualId);
    if (!visual) {return;}
    if (commit([], [removeVisual(visual.id)], tr(`Eliminar ${visual.title}`, `Delete ${visual.title}`))) {setSelectedId(null);}
  };

  const handleKeyDown = (event: React.KeyboardEvent<HTMLElement>) => {
    const isEscape = event.key === 'Escape';
    const isDelete = event.key === 'Delete' || event.key === 'Backspace';
    const isArrow = event.key.startsWith('Arrow');
    if (
      (!isDelete && !isArrow && !isEscape) || event.defaultPrevented || event.nativeEvent.isComposing
      || event.ctrlKey || event.metaKey || event.altKey
      || (isDelete && (event.shiftKey || event.repeat))
      || (isArrow && event.repeat)
      || view !== 'canvas'
    ) {return;}
    if (!(event.target instanceof Element) || !event.target.closest('.dv-authoring-canvas')) {return;}
    if (event.target instanceof Element && event.target.closest(
      'input, textarea, select, .dv-editable-content button, .dv-editable-content a[href], [contenteditable]:not([contenteditable="false"]), [role="textbox"], [role="combobox"], [role="spinbutton"], [role="slider"], [role="dialog"], dialog',
    )) {return;}
    if (isEscape) {
      setSelectedId(null);
      return;
    }
    if (!selected || !canAuthor || proposal) {return;}
    if (isDelete) {
      event.preventDefault();
      handleRemove();
      return;
    }
    const step = 8;
    const { width: canvasWidth, height: canvasHeight } = activePresentation.canvas;
    const { x, y, width, height } = selected.geometry;
    if (event.shiftKey) {
      event.preventDefault();
      const dw = event.key === 'ArrowLeft' ? -step : event.key === 'ArrowRight' ? step : 0;
      const dh = event.key === 'ArrowUp' ? -step : event.key === 'ArrowDown' ? step : 0;
      handleUpdateVisual({
        ...selected,
        geometry: {
          height: Math.min(Math.max(height + dh, MIN_VISUAL_HEIGHT), canvasHeight - y),
          width: Math.min(Math.max(width + dw, MIN_VISUAL_WIDTH), canvasWidth - x),
          x,
          y,
        },
      }, tr(`Redimensionar ${selected.title}`, `Resize ${selected.title}`));
      return;
    }
    const dx = event.key === 'ArrowLeft' ? -step : event.key === 'ArrowRight' ? step : 0;
    const dy = event.key === 'ArrowUp' ? -step : event.key === 'ArrowDown' ? step : 0;
    event.preventDefault();
    handleUpdateVisual({
      ...selected,
      geometry: {
        height,
        width,
        x: Math.min(Math.max(x + dx, 0), canvasWidth - width),
        y: Math.min(Math.max(y + dy, 0), canvasHeight - height),
      },
    }, tr(`Mover ${selected.title}`, `Move ${selected.title}`));
  };

  const handlePlan: DeferredAssistantProps['onPlan'] = (prompt, selection, localPlanner) => {
    if (agentRequest.current) {return false;}
    if (importBusyRef.current) {
      setValidationError(tr('Espera a que termine la importación de datos antes de pedir propuestas.', 'Wait for the data import to finish before asking for proposals.'));
      return false;
    }
    const accept = (planned: AgentProposal) => {
      const hasChanges = planned.visual_ops.length > 0 || planned.semantic_ops.length > 0;
      setProposal(hasChanges ? planned : null);
      setAgentResponse(hasChanges ? '' : planned.summary);
      setAgentHistory((history) => [...history, { role: 'user' as const, content: prompt },
        { role: 'assistant' as const, content: planned.summary }].slice(-20));
      setValidationError('');
      if (hasChanges) {setView('canvas');}
      return true;
    };
    if (selection && selection.model !== 'local') {
      if (!agentEndpoint || remoteMode || !effectivePageId) {
        setValidationError(tr('La conexión de IA requiere el editor local y su servicio de asistente.', 'The AI connection requires the local editor and its assistant service.'));
        return false;
      }
      const controller = new AbortController();
      agentRequest.current = controller;
      setAgentBusy(true);
      setAgentResponse('');
      setValidationError('');
      return import('./agentClient')
        .then(({ requestAgentProposal }) => {
          if (controller.signal.aborted) {throw new DOMException('Solicitud cancelada', 'AbortError');}
          return requestAgentProposal(agentEndpoint, doc, prompt, selection, effectivePageId,
            activePresentation.visuals.some((visual) => visual.id === referencedVisualId) ? referencedVisualId : selectedId,
            controller.signal, agentHistory);
        })
        .then((planned) => controller.signal.aborted ? false : accept(planned))
        .catch((error: unknown) => {
          if (!controller.signal.aborted) {setValidationError(error instanceof Error ? error.message : tr('No se pudo consultar a la IA.', 'The AI could not be reached.'));}
          return false;
        })
        .finally(() => {
          if (agentRequest.current === controller) {
            agentRequest.current = null;
            setAgentBusy(false);
          }
        });
    }
    try {
      return accept(localPlanner(doc, prompt, activePresentation));
    } catch (error: unknown) {
      setValidationError(error instanceof Error ? error.message : tr('No se pudo construir la propuesta.', 'The proposal could not be built.'));
      return false;
    }
  };

  const handleApplyProposal = () => {
    if (remoteMode) {
      setValidationError(tr('En este proyecto las propuestas del asistente se pueden previsualizar, pero no aplicar directamente.', 'In this project, assistant proposals can be previewed but not applied directly.'));
      return;
    }
    if (!proposal) {return;}
    name(proposal, head.number, (namedProposal, headVersion) => {
      const approved = authorizeAgentProposal(namedProposal, headVersion, {
        previewError: preview.error,
        remoteMode,
      });
      if (!approved.proof) {
        setValidationError(approved.error);
        return;
      }
      commitApprovedProposal(namedProposal, headVersion, approved.proof);
    });
  };

  function commitApprovedProposal<P, V>(
    proposal: Named<P, AgentProposal>,
    _head: Named<V, number>,
    _proof: ProposalApproved<P, V>,
  ): void {
    commit(proposal.value.semantic_ops, proposal.value.visual_ops, agentCommitMessage(proposal.value.prompt), true);
  }

  const handleRequestPublication = async () => {
    if (remoteMode) {
      const session = remoteSession.current;
      if (remoteState !== 'ready' || !isCurrentRemoteSession(session)) {
        setValidationError(tr('Espera a que el proyecto termine de cargarse para solicitar la publicación.', 'Wait until the project finishes loading before requesting publication.'));
        return;
      }
      if (!remoteHead || !remote) {return;}
      if (requestingPublication) {return;}
      setRequestingPublication(true);
      setRemoteError('');
      try {
        await name(remoteHead.version_number, async (targetVersion) => {
          const authorized = authorizePublication(targetVersion, {
            canRequestPublish,
            datasetMissing,
            hasPendingProposal: Boolean(proposal),
            hasPublicationHook: Boolean(onRequestPublication),
            importBusy: importBusyRef.current,
            mode: 'remote',
            remoteReady: remoteState === 'ready',
          });
          if (!authorized.proof) {
            setValidationError(authorized.error);
            return;
          }
          const outcome = await requestRemotePublication(
            { fetchImpl: remoteFetch, projectId: remote.projectId },
            targetVersion,
            authorized.proof,
          );
          if (!isCurrentRemoteSession(session)) {return;}
          const body = outcome.body;
          if (!outcome.ok) {
            const refusal = describeServiceRefusal('publish', outcome.status, serviceCodeOf(body));
            setRemoteError(`${refusal.reason}${refusal.retry ? ` ${tr('Tu borrador sigue guardado.', 'Your draft is still saved.')}` : ''}`);
            return;
          }
          const candidate = decodeCandidate(body, remote.projectId, targetVersion.value);
          setPublicationCandidate({ context: remoteContext, id: candidate.id, version: candidate.target_version });
          setValidationError('');
          setRemoteNotice(
            tr(`Publicación solicitada para v${candidate.target_version}. Está pendiente de aprobación.`, `Publication requested for v${candidate.target_version}. It is pending approval.`),
          );
        });
      } catch (error: unknown) {
        if (!isCurrentRemoteSession(session)) {return;}
        setRemoteError(error instanceof Error && !(error instanceof TypeError) ? error.message : tr('No se pudo contactar con el servicio. Comprueba tu conexión y reintenta.', 'The service could not be reached. Check your connection and retry.'));
      } finally {
        if (isCurrentRemoteSession(session)) {setRequestingPublication(false);}
      }
      return;
    }

    name(head.number, (targetVersion) => {
      const authorized = authorizePublication(targetVersion, {
        canRequestPublish,
        datasetMissing,
        hasPendingProposal: Boolean(proposal),
        hasPublicationHook: Boolean(onRequestPublication),
        importBusy: importBusyRef.current,
        mode: 'local',
        remoteReady: false,
      });
      if (!authorized.proof) {
        setValidationError(authorized.error);
        return;
      }
      onRequestPublication?.(targetVersion.value);
      setValidationError('');
    });
  };

  const handleRollback = (version: number, intent: HistoryIntent = 'edit') => {
    name(version, (target) => {
      const authorized = authorizeRollback(target, {
        canRevert,
        hasRemoteHead: Boolean(remoteHead),
        importBusy: importBusyRef.current,
        remoteMode,
        remoteReady: remoteState === 'ready',
      });
      if (!authorized.proof) {
        setValidationError(authorized.error);
        return;
      }
      executeRollback(target, authorized.proof, intent);
    });
  };

  function executeRollback<V>(target: Named<V, number>, _proof: RollbackAuthorized<V>, intent: HistoryIntent = 'edit'): void {
    const version = target.value;
    const message = intent === 'undo' ? tr(`Deshacer (restaura v${version})`, `Undo (restores v${version})`)
      : intent === 'redo' ? tr(`Rehacer (restaura v${version})`, `Redo (restores v${version})`)
      : tr(`Restaurar v${version}`, `Restore v${version}`);
    if (remoteMode) {
      if (!remoteHead) {return;}
      if (intent === 'edit' && (!historySelection || historySelection.version_number !== version || !historical)) {
        setValidationError(tr('Carga y revisa el detalle canónico antes de restaurar.', 'Load and review the version detail before restoring.'));
        return;
      }
      try {
        const request = buildRemoteRollbackRequest({
          checksum: remoteHead.checksum,
          message,
          target_version: version,
          version_number: remoteHead.version_number,
        });
        pendingRemote.current = {
          baseVersion: remoteHead.version_number,
          idempotencyKey: newRemoteIdempotencyKey(),
          intent,
          kind: 'rollback',
          request,
        };
        setProposal(null);
        setSelectedId(null);
        if (!undoAfterSave) {setValidationError('');}
        setFinalRefusal(false);
        setRemoteError('');
        setRemoteState('saving');
        void persistRemoteMutation(pendingRemote.current);
      } catch (error: unknown) {
        setValidationError(error instanceof Error ? error.message : String(error));
      }
      return;
    }

    const next = rollback(doc, version, { message });
    setDoc(next);
    recordTransition(head.number, getHeadVersion(next).number, intent);
    setProposal(null);
    setSelectedId(null);
    onDocumentChange?.(next);
  }

  const currentHistoryHead = remoteMode ? remoteHead : head.number;
  const sessionTransitionFor = (stack: SessionTransition[]): SessionTransition | null =>
    jsonEqual(expectedHistoryHead.current, currentHistoryHead) ? stack.at(-1) ?? null : null;
  const historyActionsReady = canRevert && view === 'canvas' && !importingCsv
    && (!remoteMode || remoteState === 'ready');
  const undoTarget = historyActionsReady && !proposal ? sessionTransitionFor(undoStack) : null;
  const redoTarget = historyActionsReady && !proposal ? sessionTransitionFor(redoStack) : null;
  const canUndoAfterSave = savingEdit && canRevert && view === 'canvas';
  const canUndo = Boolean(proposal) || undoTarget !== null || canUndoAfterSave;
  const canRedo = redoTarget !== null;

  const handleUndo = () => {
    if (proposal) {
      setProposal(null);
      setHistoryNotice(lang === 'es' ? 'Propuesta descartada' : 'Proposal dismissed');
      return;
    }
    if (undoTarget) {handleRollback(undoTarget.before, 'undo');}
    else if (canUndoAfterSave) {
      setUndoAfterSave(true);
      setHistoryNotice(tr('Se deshará al terminar de guardar', 'Will undo when the save finishes'));
    }
  };
  useEffect(() => {
    if (!undoAfterSave || remoteState !== 'ready') {return;}
    setUndoAfterSave(false);
    const target = proposal ? null : sessionTransitionFor(undoStack);
    if (target) {handleRollback(target.before, 'undo');}
    else {setValidationError(tr('No se deshizo el último cambio. Revisa la versión vigente antes de deshacer.', 'The last change was not undone. Check the current version before undoing.'));}
  }, [undoAfterSave, remoteState]);

  const handleRedo = () => {
    if (redoTarget) {handleRollback(redoTarget.after, 'redo');}
  };

  const canEditVisuals = view === 'canvas' && canAuthor && !proposal;
  const shortcuts = {
    copy: canEditVisuals && selected ? () => handleCopyVisual(selected.id) : null,
    paste: canEditVisuals && pasteId ? () => copyVisualTo(pasteId, effectivePageId) : null,
    redo: handleRedo,
    undo: handleUndo,
  };
  const historyShortcuts = useRef(shortcuts);
  historyShortcuts.current = shortcuts;
  useEffect(() => {
    const onWindowKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || !(event.ctrlKey || event.metaKey) || event.altKey) {return;}
      const { target } = event;
      if (target instanceof Element && target.closest(
        'input:not([type="checkbox"]):not([type="radio"]):not([type="button"]):not([type="submit"]), textarea, select, [contenteditable]:not([contenteditable="false"]), [role="textbox"], [role="combobox"], [role="dialog"], dialog',
      )) {return;}
      const key = event.key.toLowerCase();
      if (key === 'z') {
        event.preventDefault();
        if (event.shiftKey) {historyShortcuts.current.redo();}
        else {historyShortcuts.current.undo();}
      } else if (key === 'y') {
        event.preventDefault();
        historyShortcuts.current.redo();
      } else if ((key === 'c' || key === 'v') && !event.shiftKey && !event.repeat) {
        const onCanvas = target instanceof Element && (target.querySelector('.dv-authoring-canvas') ?? target.closest('.dv-authoring-canvas, .dv-page-tab'));
        const run = historyShortcuts.current[key === 'c' ? 'copy' : 'paste'];
        if (!onCanvas || !run || window.getSelection()?.isCollapsed === false) {return;}
        event.preventDefault();
        run();
      }
    };
    window.addEventListener('keydown', onWindowKeyDown);
    return () => window.removeEventListener('keydown', onWindowKeyDown);
  }, []);

  const closeHistoryPreview = () => {
    if (!historical) {return;}
    historyReturnFocus.current = historical.version_number;
    setHistorySelection(null);
  };
  const csvImportNote = remoteMode
    ? tr('No disponible: los datos de este proyecto se administran en el servicio.', 'Not available: the data of this project is managed in the service.')
    : activeDataset
      ? tr(`${activeDataset.source_filename} · ${activeDataset.rows.length} filas`, `${activeDataset.source_filename} · ${activeDataset.rows.length} rows`)
      : tr('Máximo 2 MiB, 5.000 filas y 100 columnas. No se sube a un servidor.', 'Maximum 2 MiB, 5,000 rows and 100 columns. It is not uploaded to a server.');

  return (
    <main className="dv-authoring-shell" data-testid="authoring-editor-root" id="authoring-editor-root" onKeyDown={handleKeyDown} ref={keepFocusInside}>
      <h1 className="dv-sr-only">{documentTitle} · DataVIZ Studio</h1>
      <span className="dv-sr-only" role="status">{historyNotice}</span>
      <span className="dv-sr-only" aria-live="polite">{currentPages.find((page) => page.page_id === effectivePageId)?.display_name}</span>
      <header className="dv-studio-header" inert={!!drawer}>
        <button className="dv-skip" type="button" onClick={() => workspace.current?.focus()}>{lang === 'es' ? 'Saltar al área de trabajo' : 'Skip to workspace'}</button>
        <div className="dv-studio-brand">
          <a className="dv-brand-title" href="https://dataviz.matiaschicao.cl/">DataVIZ</a>
        </div>
        <nav className="dv-header-nav" aria-label={tr('Vistas del proyecto', 'Project views')}>
          <button aria-current={view === 'canvas' ? 'page' : undefined} onClick={() => setView('canvas')} type="button">
            <svg aria-hidden="true" className="dv-rail-glyph" fill="none" stroke="currentColor" strokeLinecap="round" strokeLinejoin="round" strokeWidth={1.7} viewBox="0 0 24 24">
              <rect height="8" rx="1.5" width="7" x="3" y="3" /><rect height="5" rx="1.5" width="7" x="14" y="3" /><rect height="9" rx="1.5" width="7" x="14" y="12" /><rect height="6" rx="1.5" width="7" x="3" y="15" />
            </svg>
            <span>{t.canvas}</span>
          </button>
          <button aria-current={view === 'changes' ? 'page' : undefined} aria-label={remoteMode && !comparison ? t.changes : `${t.changes} ${currentDiff.changes.length + canonicalChanges.length}`} onClick={() => setView('changes')} type="button">
            <svg aria-hidden="true" className="dv-rail-glyph" fill="none" stroke="currentColor" strokeLinecap="round" strokeLinejoin="round" strokeWidth={1.7} viewBox="0 0 24 24">
              <path d="M12 5v6M9 8h6" /><path d="M9 17h6" />
            </svg>
            <span>{t.changes}</span>
            {(!remoteMode || comparison) && <b>{currentDiff.changes.length + canonicalChanges.length}</b>}
          </button>
          <button aria-current={view === 'history' ? 'page' : undefined} aria-label={remoteMode ? `${t.versions} ${historyPage?.versions.length ?? 0} ${lang === 'es' ? 'cargadas' : 'loaded'}` : `${t.versions} ${doc.versions.length}`} onClick={() => setView('history')} type="button">
            <svg aria-hidden="true" className="dv-rail-glyph" fill="none" stroke="currentColor" strokeLinecap="round" strokeLinejoin="round" strokeWidth={1.7} viewBox="0 0 24 24">
              <path d="M3.5 12a8.5 8.5 0 1 0 2.6-6.1L3.5 8.4" /><path d="M3.5 3.5v4.9h4.9" /><path d="M12 7.5V12l3 3" />
            </svg>
            <span>{t.versions}</span>
            <b>{remoteMode ? historyPage?.versions.length ?? 0 : doc.versions.length}</b>
          </button>
        </nav>
        <div className="dv-undo-actions" role="group" aria-label={`${t.undo} / ${t.redo}`}>
          <button aria-label={t.undo_title} className="dv-header-icon-btn" disabled={!canUndo} onClick={handleUndo} title={t.undo_title} type="button">
            <svg aria-hidden="true" fill="none" height="14" stroke="currentColor" strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" viewBox="0 0 24 24" width="14">
              <path d="M9 14 4 9l5-5" />
              <path d="M4 9h10.5a5.5 5.5 0 0 1 5.5 5.5v0a5.5 5.5 0 0 1-5.5 5.5H11" />
            </svg>
            <span className="dv-btn-text">{t.undo}</span>
          </button>
          <button aria-label={t.redo_title} className="dv-header-icon-btn" disabled={!canRedo} onClick={handleRedo} title={t.redo_title} type="button">
            <svg aria-hidden="true" fill="none" height="14" stroke="currentColor" strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" viewBox="0 0 24 24" width="14">
              <path d="m15 14 5-5-5-5" />
              <path d="M20 9H9.5A5.5 5.5 0 0 0 4 14.5v0A5.5 5.5 0 0 0 9.5 20H13" />
            </svg>
            <span className="dv-btn-text">{t.redo}</span>
          </button>
        </div>
        <div className="dv-document-title">
          <span className="dv-breadcrumb">{t.projects}</span>
          <strong title={documentTitle}>{documentTitle}</strong>
          {(!narrow || remoteMode) && <span className="dv-save-state" role="status" data-testid={remoteMode ? 'remote-save-state' : undefined}><i /> {remoteMode ? remoteSaveLabel[remoteState] : localUnsaved ? tr('Sin guardar', 'Unsaved') : t.saved_locally}</span>}
        </div>
        {narrow && <button aria-expanded={optionsOpen} aria-haspopup="dialog" aria-label={optionsLabel} className="dv-header-icon-btn" popoverTarget="dv-project-options" type="button">
          <svg aria-hidden="true" width="20" height="20" viewBox="0 0 20 20" fill="currentColor"><circle cx="4" cy="10" r="1.6" /><circle cx="10" cy="10" r="1.6" /><circle cx="16" cy="10" r="1.6" /></svg>
        </button>}
        <div className="dv-header-actions" id="dv-project-options" popover={narrow ? 'auto' : undefined}
          ref={optionsPanel} role={narrow && optionsOpen ? 'dialog' : undefined} aria-label={narrow && optionsOpen ? optionsLabel : undefined}
          tabIndex={narrow ? -1 : undefined} onToggle={(event) => setOptionsOpen(event.newState === 'open')}>
          {headerNavigation ?? <><nav aria-label={tr('Navegación general', 'Main navigation')} className="dv-nav-links">
            <a aria-current="page" href="/studio">{t.create_dashboards}</a>
            <a href="/dashboard">{t.view_dashboard}</a>
            <a href="/agents">{t.agents}</a>
          </nav>
          <div aria-label={t.switch_lang_aria} className="demo-lang-toggle" role="group">
            <button aria-pressed={lang === 'en'} className={lang === 'en' ? 'is-active' : ''} lang="en" onClick={() => setLang('en')} title="English" type="button">EN</button>
            <button aria-pressed={lang === 'es'} className={lang === 'es' ? 'is-active' : ''} lang="es" onClick={() => setLang('es')} title="Español" type="button">ES</button>
          </div></>}
          {(onRequestPublication || remoteMode)
            ? <button className="dv-button-primary" disabled={!canRequestPublish || Boolean(proposal) || datasetMissing || (remoteMode && (remoteState !== 'ready' || requestingPublication))} onClick={handleRequestPublication} type="button">{tr('Solicitar publicación v', 'Request publication of v')}{head.number}</button>
            : <details className="dv-publication-help" onKeyDown={(event) => {
                if (event.key === 'Escape' && event.currentTarget.open) {
                  event.preventDefault();
                  event.currentTarget.open = false;
                }
              }} onBlur={(event) => {event.currentTarget.open = false;}}>
                <summary>{lang === 'en' ? 'Publishing unavailable' : 'Publicación no disponible'}</summary>
                <p>{lang === 'en' ? 'This draft is saved in your browser. Use Preview to explore it. To share it, open a connected project and request publication.' : 'Este borrador se guarda en tu navegador. Para compartirlo con otras personas, abre un proyecto conectado al servicio y solicita su publicación. «Vista» permite explorarlo aquí.'}</p>
              </details>}
          {(onManageConnections || remoteMode) && <button aria-haspopup={remoteMode ? 'dialog' : undefined} aria-expanded={remoteMode ? connectionsOpen : undefined} disabled={!canManageConnections} onClick={remoteMode ? (event) => {
            if (narrow) {optionsPanel.current?.hidePopover?.();} else {event.currentTarget.focus();}
            setConnectionsFor(connectionsOpen ? null : remoteContext);
          } : onManageConnections} type="button">{tr('Conexiones', 'Connections')}</button>}
          {remoteMode && <button aria-expanded={publicationOpen} onClick={() => setPublicationFor(publicationOpen ? null : { candidateId: '', context: remoteContext, version: remoteVersionId })} type="button">{lang === 'es' ? 'Revisar candidato' : 'Review candidate'}</button>}
          {remoteMode && publicationCandidate?.context === remoteContext && publicationCandidate.version === remoteHead?.version_number && <button onClick={() => setPublicationFor({ candidateId: publicationCandidate.id, context: remoteContext, version: remoteVersionId })} type="button">{lang === 'es' ? 'Revisar solicitud' : 'Review request'}</button>}
          {canConsume ? <a className="dv-view-link" href={remote?.viewerHref && remoteVersionId ? remote.viewerHref(remoteVersionId) : viewerHref(head.number, remote, { publishedVersion: remotePublished, versionId: remoteVersionId, versionNumber: remoteHead?.version_number }, storageKey)} title={lang === 'en' ? 'Open viewer' : 'Abrir visor'}>{lang === 'en' ? 'Preview' : 'Vista'}</a> : <span aria-disabled="true" className="dv-view-link">{lang === 'en' ? 'Preview' : 'Vista'}</span>}
        </div>
      </header>

      {validationError && <div className="dv-validation-error" role="alert"><strong>{tr('No se aplicó el cambio.', 'The change was not applied.')}</strong> {validationError}<button aria-label={tr('Cerrar error', 'Dismiss error')} onClick={() => setValidationError('')} type="button">×</button></div>}
      {localUnsaved && <div className="dv-validation-error" role="alert">
        {storageError && <span><strong>{tr('Borrador sin guardar.', 'Draft not saved.')}</strong> {storageError}</span>}
        {datasetStorageError && <span><strong>{tr('Datos sin guardar.', 'Data not saved.')}</strong> {datasetStorageError}</span>}
        {(localConflict || localBlockedByLoadError)
          ? <>
            {' '}<button onClick={reloadLocalDraft} type="button">{tr('Recargar borrador', 'Reload saved draft')}</button>
            {' '}<button onClick={() => setForceSaveAttempt((n) => n + 1)} type="button">{tr('Sobrescribir borrador guardado', 'Overwrite saved draft')}</button>
          </>
          : <button onClick={() => setSaveAttempt((n) => n + 1)} type="button">{tr('Reintentar guardado', 'Retry save')}</button>}
      </div>}
      {datasetMissing && <div className="dv-validation-error" role="alert" data-testid="dataset-missing-banner"><strong>{tr('Datos importados no disponibles.', 'Imported data not available.')}</strong> {tr('Esta versión se creó desde un CSV que no coincide con los datos cargados; las vistas usan datos de muestra. Reimporta el CSV antes de solicitar publicación.', 'This version was created from a CSV that does not match the loaded data; the views use sample data. Import the CSV again before requesting publication.')}</div>}
      {remoteMode && remoteError && (
        <div className="dv-validation-error" role="alert" data-testid="remote-error-banner">
          <strong>{tr('Aviso del servicio.', 'Service notice.')}</strong> {remoteError}
          {remoteState === 'server-error' && unsavedNames() && ` ${tr(`Sin guardar: ${unsavedNames()}. Al recargar se descarta.`, `Not saved: ${unsavedNames()}. Reloading discards it.`)}`}
          {remoteState === 'server-error' && (
            <>
              {pendingRemote.current && !finalRefusal && <>{' '}<button onClick={retryPendingMutation} type="button">{tr('Reintentar sincronización', 'Retry synchronization')}</button></>}
              {' '}<button onClick={() => { void reloadRemoteProject(); }} type="button">{tr('Recargar desde el servicio', 'Reload from the service')}</button>
            </>
          )}
          {remoteState !== 'server-error' && <button aria-label={tr('Cerrar error remoto', 'Dismiss service error')} className="dv-dismiss" onClick={() => setRemoteError('')} type="button">×</button>}
        </div>
      )}
      {remoteMode && remoteState === 'stale-conflict' && (
        <div className="dv-validation-error" role="alert" data-testid="remote-stale-banner">
          <strong>{tr('Conflicto de versión.', 'Version conflict.')}</strong> {remoteNotice}
          <button onClick={() => { setRemoteState('ready'); setRemoteNotice(''); }} type="button">{tr('Usar versión vigente', 'Use current version')}</button>
        </div>
      )}
      {view === 'canvas' && canImportConnections && !connectionsOpen && (
        (canvasRuntime?.status === 'ready' && Object.values(canvasRuntime.payload.results.visuals).some(missingTable))
        || (runtimeForTarget?.status === 'unavailable' && runtimeForTarget.empty && !!canvasBaseline?.length)
      ) && <div className="dv-studio-notice" role="status">
        <span>{tr('Faltan datos para algunos visuales. Conecta una base de datos o carga un CSV por tabla.', 'Some visuals need data. Connect a database or upload one CSV per table.')}</span>
        <button type="button" aria-haspopup="dialog" onClick={() => setConnectionsFor(remoteContext)}>{tr('Abrir conexiones', 'Open connections')}</button>
      </div>}
      {canvasRuntime?.status === 'unavailable' && dismissedRuntime !== canvasRuntime && !(runtimeForTarget?.status === 'unavailable' && runtimeForTarget.empty && !canvasBaseline?.length)
        && (view === 'canvas' || view === 'history') && (
        <div className="dv-validation-error" role="alert" data-testid="remote-runtime-error">
          <span><strong>{tr('Datos del servicio no disponibles.', 'Service data is not available.')}</strong> {canvasRuntime.message}</span>
          <button onClick={() => setRuntimeNonce((value) => value + 1)} type="button">{tr('Reintentar datos', 'Retry data')}</button>
          <button aria-label={tr('Cerrar aviso', 'Dismiss notice')} className="dv-dismiss" onClick={() => setDismissedRuntime(canvasRuntime)} type="button">×</button>
        </div>
      )}

      <div className="dv-studio-shell">
        <div className="dv-studio-main" inert={!!drawer} ref={workspace} tabIndex={-1} role="region" aria-label={lang === 'es' ? 'Área de trabajo' : 'Workspace'}
          onKeyDown={(event) => {
            if (previewingHistory && event.key === 'Escape' && !event.defaultPrevented && !event.nativeEvent.isComposing) {closeHistoryPreview();}
          }}>
          {remoteMode && remoteState === 'ready' && remoteNotice && (
            <div className="dv-studio-notice" role="status" data-testid="remote-notice-banner">
              <span>{remoteNotice}</span>
              <button aria-label={tr('Cerrar aviso', 'Dismiss notice')} onClick={() => setRemoteNotice('')} type="button">×</button>
            </div>
          )}
          {connectionsOpen && remote && canManageConnections && (
            <div className="dv-connections-host" ref={connectionsPanel} role="dialog" aria-label={tr('Conexiones', 'Connections')} tabIndex={-1} onKeyDown={(event) => {
              if (event.key === 'Escape' && !event.defaultPrevented && !event.nativeEvent.isComposing) {event.stopPropagation(); setConnectionsFor(null);}
            }}>
              {ConnectionPanel ? <ConnectionPanel
                apiBaseUrl={remote.endpoint}
                canImport={canImportConnections}
                fetchImpl={remote.fetchImpl}
                getAccessToken={getConnectionsToken}
                locale={lang}
                onImported={handleConnectionImported}
                projectId={remote.projectId}
              /> : connectionsLoadFailed ? <div role="alert">
                <p>{lang === 'es' ? 'No se pudo cargar el panel de conexiones.' : 'Could not load the connections panel.'}</p>
                <button onClick={() => setConnectionsLoadAttempt((value) => value + 1)} type="button">{lang === 'es' ? 'Reintentar' : 'Retry'}</button>
              </div> : <PaneSkeleton className="dv-ws" label={lang === 'es' ? 'Cargando conexiones…' : 'Loading connections…'} rows={4} />}
              <button onClick={() => setConnectionsFor(null)} type="button">{lang === 'es' ? 'Cerrar conexiones' : 'Close connections'}</button>
            </div>
          )}
          {publicationOpen && remote && publicationFor && (
            PublicationPanel ? <PublicationPanel key={`${remote.projectId}-${publicationFor.candidateId}`} contextKey={remoteContext} fetchReview={fetchPublicationReview} projectId={remote.projectId} initialCandidateId={publicationFor.candidateId} locale={lang} principal={remote.principal} permissions={{ canRequest: canRequestPublish, canApprove: hasAuthoringPermission(permissions, 'publish'), canActivate: hasAuthoringPermission(permissions, 'publish'), canRollback: canRevert }} onActivated={reloadActivatedPublication} onClose={() => setPublicationFor(null)} />
              : <section><p role={publicationLoadFailed ? 'alert' : 'status'}>{lang === 'es' ? publicationLoadFailed ? 'No se pudo cargar la revisión.' : 'Cargando revisión…' : publicationLoadFailed ? 'Could not load review.' : 'Loading review…'}</p>{publicationLoadFailed && <button onClick={() => setPublicationLoadAttempt((value) => value + 1)} type="button">{lang === 'es' ? 'Reintentar' : 'Retry'}</button>}<button onClick={() => setPublicationFor(null)} type="button">{lang === 'es' ? 'Cerrar revisión' : 'Close review'}</button></section>
          )}
          <Suspense fallback={<PaneSkeleton className="dv-ws" label={tr('Cargando historial…', 'Loading history…')} rows={5} />}>
          {historyState.error && <div className="dv-validation-error" role="alert">{historyState.error}<button disabled={historyState.loading || historyState.pending.size > 0} onClick={() => historyState.retry?.()} type="button">{tr('Reintentar historial', 'Retry history')}</button><button disabled={remoteState !== 'ready'} onClick={() => { void reloadRemoteProject(); }} type="button">{tr('Recargar desde el servicio', 'Reload from the service')}</button></div>}
          {(view === 'canvas' || (view === 'history' && historical && historicalPresentation)) && (
            <>
            {view === 'history' && <HistoryPreviewHeader version={historical!.version_number} canRestore={canRevert && remoteState === 'ready' && historical!.version_number < (remoteHead?.version_number ?? 0)} onClose={closeHistoryPreview} onRestore={() => handleRollback(historical!.version_number)} />}
            <AuthoringCanvas
              canEdit={view === 'canvas' && canAuthor && !proposal}
              dataset={view === 'canvas' ? activeDataset : null}
              model={view === 'canvas' ? head.model : historical!.semantic}
              pageId={effectivePageId}
              onImportDashboard={head.presentation_ir.pages.every((page) => page.visuals.length === 0) ? onImportDashboard : undefined}
              onAdd={canAuthor ? handleAddVisual : () => setValidationError(tr('No tienes permiso para crear o modificar este proyecto.', 'You do not have permission to create or change this project.'))}
              onResize={handleUpdateVisual}
              onMove={handleUpdateVisual}
              onDeselect={() => setSelectedId(null)}
              onVisualContextMenu={(x, y, visualId) => { if (view === 'canvas') { setVisualMenu({ visualId, x, y }); } }}
              onToggleVisualMenu={(event, visualId) => toggleMenu(event, { visualId })}
              openMenuId={visualMenu?.visualId}
              onZoomChange={changeZoom}
              viewportRef={canvasViewportRef}
              zoom={zoom}
              onSelect={(id) => { if (view === 'canvas') { setSelectedId(id); } }}
              presentation={view === 'canvas' ? preview.presentation : historicalPresentation!}
              proposalPreview={Boolean(proposal)}
              runtime={canvasRuntime}
              analyze={canvasAnalyze}
              images={canvasImages}
              selectedId={selectedId}
            />
            </>
          )}
          {view === 'changes' && (remoteMode && comparisonSelector && !comparison
            ? historyState.error
              ? <p role="status">{tr('Comparación no disponible.', 'Comparison not available.')}</p>
              : <PaneSkeleton className="dv-ws" label={tr('Cargando comparación…', 'Loading comparison…')} rows={5} />
            : <ChangesView currentDiff={currentDiff} canonicalChanges={canonicalChanges} />)}
          {view === 'history' && (!remoteMode || !historical) && <HistoryView canRevert={canRevert} document={doc} headNumber={head.number} onRollback={handleRollback}
            remote={remoteMode ? { state: historyState, published: remotePublished, ready: remoteState === 'ready', onMore: () => { void history?.more(); }, onRefresh: () => { void reloadRemoteProject(); }, onSelect: (row) => { setHistoricalPageId(null); setHistorySelection(row); void history?.inspect(row); } } : undefined} />}
          </Suspense>
        </div>

        {drawer && <button aria-hidden="true" className="dv-drawer-backdrop" onClick={() => setDrawer(null)} tabIndex={-1} type="button" />}
        <div
          aria-label={drawer ? paneNames[drawer] : undefined}
          aria-modal={drawer ? true : undefined}
          className="dv-right-panes"
          ref={panes}
          role={drawer ? 'dialog' : undefined}
          style={{
            '--w-agent': `${paneWidths.agent}px`,
            '--w-data': `${paneWidths.data}px`,
            '--w-filters': `${paneWidths.filters}px`,
            '--w-visual': `${paneWidths.visual}px`,
          } as React.CSSProperties}
        >
          {narrow && <div className="dv-pane-bar" ref={paneBar}>
            {(['visual', 'filters', 'data', 'agent'] as const).map((key) => (
              <button aria-expanded={drawer === key} aria-haspopup="dialog" key={key} onClick={() => setDrawer(drawer === key ? null : key)} type="button">{paneNames[key]}</button>
            ))}
            {drawer && <button aria-label={lang === 'es' ? 'Cerrar panel' : 'Close panel'} onClick={() => setDrawer(null)} type="button">
              <svg aria-hidden="true" width="18" height="18" viewBox="0 0 18 18" stroke="currentColor" strokeWidth="1.7"><path d="m3 3 12 12M15 3 3 15" /></svg>
            </button>}
          </div>}
          {!narrow && !inspectorCollapsed && <div aria-hidden="true" className="dv-pane-resizer" onPointerDown={(event) => beginPaneResize(event, 'visual')} title={tr('Arrastra para ajustar el ancho', 'Drag to adjust the width')} />}
          {!narrow && inspectorCollapsed ? (
            paneStrip('visual', tr('Expandir visualizaciones', 'Expand visualizations'))
          ) : (
            <InspectorPanel
              canvas={activePresentation.canvas}
              hidden={narrow && drawer !== 'visual'}
              narrow={narrow}
              model={head.model}
              onAddFilter={(filter: Filter) => commit([addFilter(filter)], [], tr(`Crear filtro ${filter.name}`, `Create filter ${filter.name}`))}
              onAddMetric={(metric: Metric) => commit([addMetric(metric)], [], tr(`Crear métrica ${metric.name}`, `Create metric ${metric.name}`))}
              onAddVisual={canAuthor ? handleAddVisual : () => setValidationError(tr('No tienes permiso para crear o modificar este proyecto.', 'You do not have permission to create or change this project.'))}
              onApplyModelOperations={(ops: Operation[], message: string) => { commit(ops, [], message); }}
              onCollapse={() => togglePane('visual', true)}
              onRemoveFilter={(name) => commit([removeFilter(name)], [], tr(`Eliminar filtro ${name}`, `Delete filter ${name}`))}
              onRemoveMetric={(name) => commit([removeMetric(name)], [], tr(`Eliminar métrica ${name}`, `Delete metric ${name}`))}
              onUpdateVisual={handleUpdateVisual}
              isPowerBi={isPowerBi}
              planned={runtimeForTarget?.status === 'ready' ? runtimeForTarget.payload.plan.visuals.find((spec) => spec.name === selected?.id) : undefined}
              selected={selected}
            >
              {remoteMode && selected && <InteractionRules
                interaction={head.interaction_ir}
                isPowerBi={isPowerBi}
                onChange={(interaction, message) => commitPages({ interaction, presentation: head.presentation_ir }, message)}
                pageId={effectivePageId}
                source={selected}
                visuals={activePresentation.visuals}
              />}
            </InspectorPanel>
          )}

          {!narrow && !filtersCollapsed && <div aria-hidden="true" className="dv-pane-resizer" onPointerDown={(event) => beginPaneResize(event, 'filters')} title={tr('Arrastra para ajustar el ancho', 'Drag to adjust the width')} />}
          {!narrow && filtersCollapsed ? (
            paneStrip('filters', tr('Expandir filtros', 'Expand filters'))
          ) : (
            <section aria-label={tr('Filtros', 'Filters')} className="dv-right-pane dv-pane-filters" hidden={filtersCollapsed}>
              <div hidden={narrow} className="dv-pane-header dv-clickable-pane-header" onClick={() => togglePane('filters', true)} title={tr('Minimizar panel de filtros', 'Minimize filters panel')}>
                <span className="dv-pane-title"><span aria-hidden="true" className="dv-pane-icon">▽</span><strong>{t.filters}</strong></span>
                <button aria-expanded="true" aria-label={tr('Minimizar filtros', 'Minimize filters')} data-pane-toggle="filters" className="dv-pane-collapse" title={tr('Minimizar panel', 'Minimize panel')} type="button">»</button>
              </div>
              {FiltersView ? (
                <FiltersView
                  activePageId={effectivePageId}
                  canAuthor={canAuthor && !proposal}
                  draft={filterDraft}
                  model={head.model}
                  onAddFilter={(filter: Filter) => commit([addFilter(filter)], [], tr(`Crear filtro ${filter.name}`, `Create filter ${filter.name}`))}
                  onDraftChange={setFilterDraft}
                  onRemoveFilter={(name) => commit([removeFilter(name)], [], tr(`Eliminar filtro ${name}`, `Delete filter ${name}`))}
                  onUpdateFilter={(filter) => commit([updateFilter(filter)], [], tr(`Actualizar filtro ${filter.name}`, `Update filter ${filter.name}`))}
                  selectedVisualId={selected?.id ?? null}
                />
              ) : filtersLoadFailed ? (
                <div className="dv-right-pane-body" role="alert">
                  <p>{lang === 'es' ? 'No se pudo cargar el panel de filtros.' : 'Could not load the filters panel.'}</p>
                  <button onClick={() => setFiltersLoadAttempt((value) => value + 1)} type="button">{lang === 'es' ? 'Reintentar' : 'Retry'}</button>
                </div>
              ) : (
                <PaneSkeleton label={lang === 'es' ? 'Cargando filtros…' : 'Loading filters…'} rows={4} />
              )}
            </section>
          )}

          {!narrow && !dataPaneCollapsed && <div aria-hidden="true" className="dv-pane-resizer" onPointerDown={(event) => beginPaneResize(event, 'data')} title={tr('Arrastra para ajustar el ancho', 'Drag to adjust the width')} />}
          {!narrow && dataPaneCollapsed ? (
            paneStrip('data', tr('Expandir datos', 'Expand data'))
          ) : (
            <section aria-label={tr('Datos y campos', 'Data and fields')} className="dv-right-pane dv-pane-data" hidden={narrow && drawer !== 'data'}>
              <div hidden={narrow} className="dv-pane-header dv-clickable-pane-header" onClick={() => togglePane('data', true)} title={tr('Minimizar panel de datos', 'Minimize data panel')}>
                <span className="dv-pane-title"><span aria-hidden="true" className="dv-pane-icon">⛁</span><strong>{t.data}</strong></span>
                <button aria-expanded="true" aria-label={tr('Minimizar datos', 'Minimize data')} data-pane-toggle="data" className="dv-pane-collapse" title={tr('Minimizar panel', 'Minimize panel')} type="button">»</button>
              </div>
              <div className="dv-right-pane-body">
                <div className="dv-sidebar-section">
                  <label className="dv-csv-import">
                    <span>{importingCsv ? tr('Importando…', 'Importing…') : tr('Importar CSV local', 'Import local CSV')}</span>
                    <input
                      accept=".csv,text/csv"
                      aria-label={tr('Importar archivo CSV local', 'Import local CSV file')}
                      disabled={importingCsv || remoteMode}
                      onChange={(event) => {
                        void handleCsvImport(event.target.files?.[0]);
                        event.target.value = '';
                      }}
                      type="file"
                    />
                    <small title={csvImportNote}>{csvImportNote}</small>
                  </label>
                  <div className="dv-data-search">
                    <input
                      aria-controls="dv-data-fields-tree dv-data-metrics-list"
                      aria-label={tr('Buscar campos y métricas', 'Search fields and metrics')}
                      onChange={(event) => setDataSearch(event.target.value)}
                      onKeyDown={(event) => {
                        if (!narrow && event.key === 'Escape') {
                          if (dataSearch) {
                            event.preventDefault();
                            setDataSearch('');
                            dataSearchRef.current?.focus();
                          } else {
                            dataSearchRef.current?.blur();
                          }
                        }
                      }}
                      placeholder={tr('Buscar campos y métricas', 'Search fields and metrics')}
                      ref={dataSearchRef}
                      type="search"
                      value={dataSearch}
                    />
                    {dataSearch && <button aria-label={tr('Limpiar búsqueda', 'Clear search')} onClick={() => { setDataSearch(''); dataSearchRef.current?.focus(); }} type="button">{tr('Limpiar', 'Clear')}</button>}
                  </div>
                  <div aria-atomic="true" aria-live="polite" className="dv-sr-only" role="status">
                    {dataSearch.trim() && (matchingFieldsCount > 0 || matchingMetricsCount > 0)
                      ? tr(`${matchingFieldsCount} ${matchingFieldsCount === 1 ? 'campo' : 'campos'} y ${matchingMetricsCount} ${matchingMetricsCount === 1 ? 'métrica' : 'métricas'} encontrados.`, `${matchingFieldsCount} ${matchingFieldsCount === 1 ? 'field' : 'fields'} and ${matchingMetricsCount} ${matchingMetricsCount === 1 ? 'metric' : 'metrics'} found.`)
                      : ''}
                  </div>
                  <div id="dv-data-fields-tree">
                    {visibleData.entities.map((entity) => (
                      <details key={entity.name} open>
                        <summary>{modelLabel(entity)}</summary>
                        <ul>{entity.fields.map((field) => {
                          const typeLabel = fieldTypeLabels()[field.data_type ?? 'unknown'] ?? fieldTypeLabels().unknown;
                          const isNumeric = field.data_type === 'decimal' || field.data_type === 'integer';
                          const isTemporal = field.data_type === 'date' || field.data_type === 'datetime' || field.data_type === 'time';
                          return (
                            <li
                              aria-label={`${modelLabel(field)} (${modelLabel(entity)}, ${typeLabel})`}
                              key={field.name}
                              title={`${modelLabel(entity)}.${modelLabel(field)}`}
                            >
                              <span
                                aria-hidden="true"
                                className={`dv-field-type dv-field-type--${field.data_type}`}
                                title={typeLabel.charAt(0).toUpperCase() + typeLabel.slice(1)}
                              >
                                {isNumeric ? '#' : isTemporal ? '▊' : 'A'}
                              </span>
                              {modelLabel(field)}
                            </li>
                          );
                        })}</ul>
                      </details>
                    ))}
                  </div>
                </div>
                <div className="dv-sidebar-section" hidden={visibleData.metrics.length === 0} id="dv-data-metrics-list">
                  <div className="dv-sidebar-heading"><h2>{tr('Métricas', 'Metrics')}</h2><span>{visibleData.metrics.length}</span></div>
                  <ul className="dv-field-list">{visibleData.metrics.map((metric) => (
                    <li
                      aria-label={tr(`${modelLabel(metric)} (métrica)`, `${modelLabel(metric)} (metric)`)}
                      key={metric.name}
                      title={tr(`Métrica: ${modelLabel(metric)}`, `Metric: ${modelLabel(metric)}`)}
                    >
                      <span aria-hidden="true" className="dv-field-type dv-field-type--metric" title={tr('Métrica', 'Metric')}>ƒ</span>
                      {modelLabel(metric)}
                    </li>
                  ))}</ul>
                </div>
                <p aria-live="polite" className="dv-data-search-empty">{visibleData.entities.length === 0 && visibleData.metrics.length === 0
                  ? tr('No hay campos ni métricas que coincidan.', 'No fields or metrics match.') : ''}</p>
              </div>
            </section>
          )}

          {!narrow && !agentCollapsed && <div aria-hidden="true" className="dv-pane-resizer" onPointerDown={(event) => beginPaneResize(event, 'agent')} title={tr('Arrastra para ajustar el ancho', 'Drag to adjust the width')} />}
          {!narrow && agentCollapsed && (
            paneStrip('agent', tr('Expandir asistente', 'Expand assistant'))
          )}
          <div className={agentCollapsed ? 'dv-hidden-pane' : 'dv-agent-wrap'} hidden={agentCollapsed}>
            {AssistantPanel ? <AssistantPanel
              knowledge={remote && canConsume ? { contextKey: remoteContext, fetchImpl: remoteFetch, projectId: remote.projectId } : undefined}
              narrow={narrow}
              models={agentModels}
              thinkingLevels={agentThinkingLevels}
              busy={agentBusy}
              endpoint={agentEndpoint}
              onApply={handleApplyProposal}
              onClearPrefill={() => setAgentPrefill('')}
              onClearReferencedVisual={() => setReferencedVisualId(null)}
              onCancel={() => {
                agentRequest.current?.abort();
                agentRequest.current = null;
                setAgentBusy(false);
                setAgentResponse(tr('Solicitud cancelada. No se aplicó ningún cambio.', 'Request cancelled. No change was applied.'));
              }}
              onCollapse={() => togglePane('agent', true)}
              onPlan={handlePlan}
              onReject={() => setProposal(null)}
              prefillPrompt={agentPrefill}
              previewError={preview.error}
              proposal={proposal}
              referencedVisual={activePresentation.visuals.find((item) => item.id === referencedVisualId) ?? null}
              response={agentResponse}
              title={assistantTitle ?? t.assistant}
            /> : !agentCollapsed && <section aria-label={tr('Asistente de diseño', 'Design assistant')} className="dv-right-pane dv-agent-pane">
              <div className="dv-pane-header" hidden={narrow}>
                <strong>{assistantTitle ?? t.assistant}</strong>
                <button aria-expanded="true" aria-label={tr('Minimizar asistente', 'Minimize assistant')} data-pane-toggle="agent" className="dv-pane-collapse" onClick={() => togglePane('agent', true)} type="button">»</button>
              </div>
              {assistantLoadFailed ? <div className="dv-right-pane-body" role="alert">
                <p>{lang === 'es' ? 'No se pudo cargar el asistente.' : 'Could not load the assistant.'}</p>
                <button onClick={() => setAssistantLoadAttempt((value) => value + 1)} type="button">{lang === 'es' ? 'Reintentar' : 'Retry'}</button>
              </div> : (
                <PaneSkeleton label={lang === 'es' ? 'Cargando asistente…' : 'Loading assistant…'} rows={4} />
              )}
            </section>}
          </div>
        </div>
      </div>

      <div className="dv-pages-bar" inert={!!drawer}>
        <div className="dv-page-navigation">
          {(pageScroll.previous || pageScroll.next) && <button aria-controls="dv-page-tabs" aria-label={tr('Mostrar páginas anteriores', 'Show previous pages')} className="dv-page-scroll" disabled={!pageScroll.previous} onClick={() => scrollPages(-1)} type="button"><svg aria-hidden="true" fill="none" height="12" stroke="currentColor" strokeWidth="1.8" viewBox="0 0 16 16" width="12"><path d="m10 3-5 5 5 5" /></svg></button>}
          <div aria-label={tr('Páginas del dashboard', 'Dashboard pages')} className="dv-page-tabs" id="dv-page-tabs" onScroll={updatePageScroll} ref={pageTabsRef} role="tablist">
          {currentPages.map((page) => (
            renamingPage?.id === page.page_id ? (
              <input
                aria-label={tr('Nombre de la página', 'Page name')}
                autoFocus
                disabled={importingCsv}
                defaultValue={renamingPage.value}
                key={page.page_id}
                onBlur={(event) => {
                  const value = event.currentTarget.value.trim();
                  if (value && value !== page.display_name) {handleRenamePage(page.page_id, value);}
                  setRenamingPage(null);
                }}
                onKeyDown={(event) => {
                  if (event.nativeEvent.isComposing || !['Enter', 'Escape'].includes(event.key)) {return;}
                  renameReturnFocus.current = page.page_id;
                  if (event.key === 'Enter') {event.currentTarget.blur();}
                  if (event.key === 'Escape') {setRenamingPage(null);}
                }}
                type="text"
              />
            ) : (
              <button
                aria-selected={page.page_id === effectivePageId}
                aria-haspopup={view === 'canvas' ? 'menu' : undefined}
                aria-keyshortcuts={view === 'canvas' ? 'F2 Shift+F10 Control+Shift+ArrowLeft Control+Shift+ArrowRight' : undefined}
                className="dv-page-tab"
                id={`dv-page-tab-${page.page_id}`}
                key={page.page_id}
                onClick={() => { selectPage(page.page_id); setSelectedId(null); }}
                onContextMenu={(event) => { event.preventDefault(); if (view === 'canvas' && !importBusyRef.current) {setPageMenu({ pageId: page.page_id, x: event.clientX, y: event.clientY });} }}
                onDoubleClick={() => { if (view === 'canvas' && !importBusyRef.current) {setRenamingPage({ id: page.page_id, value: page.display_name || page.name });} }}
                onKeyDown={(event) => {
                  if (view === 'canvas' && !importBusyRef.current && (event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10'))) {
                    event.preventDefault();
                    const rect = event.currentTarget.getBoundingClientRect();
                    setPageMenu({ pageId: page.page_id, x: rect.left, y: rect.bottom });
                    return;
                  }
                  if (view === 'canvas' && event.key === 'F2' && !importBusyRef.current) {
                    event.preventDefault();
                    setRenamingPage({ id: page.page_id, value: page.display_name || page.name });
                    return;
                  }
                  if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) {return;}
                  event.preventDefault();
                  if (event.ctrlKey && event.shiftKey && event.key.startsWith('Arrow')) {
                    if (view === 'canvas' && canEditPages) {handleMovePage(page.page_id, event.key === 'ArrowRight' ? 1 : -1);}
                    return;
                  }
                  const index = currentPages.findIndex((item) => item.page_id === page.page_id);
                  const next = currentPages[event.key === 'Home' ? 0 : event.key === 'End' ? currentPages.length - 1 : index + (event.key === 'ArrowRight' ? 1 : -1)];
                  if (!next) {return;}
                  selectPage(next.page_id);
                  setSelectedId(null);
                  document.getElementById(`dv-page-tab-${next.page_id}`)?.focus({ preventScroll: true });
                }}
                role="tab"
                tabIndex={page.page_id === effectivePageId ? 0 : -1}
                title={`${page.is_hidden ? tr('Oculta para los lectores. ', 'Hidden from readers. ') : ''}${tr('Doble clic o F2 para renombrar', 'Double-click or press F2 to rename')}`}
                type="button"
              >{page.is_hidden && <svg aria-hidden="true" fill="none" height="12" stroke="currentColor" strokeWidth="1.4" viewBox="0 0 16 16" width="12"><path d="M1.5 8s2.5-4 6.5-4 6.5 4 6.5 4-2.5 4-6.5 4-6.5-4-6.5-4ZM2.5 13.5l11-11" /></svg>}{pageLabel(page.display_name || page.name || page.page_id)}</button>
            )
          ))}
          </div>
          {(pageScroll.previous || pageScroll.next) && <button aria-controls="dv-page-tabs" aria-label={tr('Mostrar páginas siguientes', 'Show next pages')} className="dv-page-scroll" disabled={!pageScroll.next} onClick={() => scrollPages(1)} type="button"><svg aria-hidden="true" fill="none" height="12" stroke="currentColor" strokeWidth="1.8" viewBox="0 0 16 16" width="12"><path d="m6 3 5 5-5 5" /></svg></button>}
        </div>
          {canAuthor && view === 'canvas' && <button aria-expanded={Boolean(pageMenu)} aria-haspopup="menu" aria-label={tr('Acciones de la página activa', 'Active page actions')} className="dv-page-add" disabled={!canEditPages || Boolean(renamingPage)} id="dv-page-actions" onClick={(event) => toggleMenu(event, { pageId: effectivePageId })} title={tr('Acciones de la página activa', 'Active page actions')} type="button"><MoreIcon /></button>}
          <button aria-label={tr('Agregar página', 'Add page')} className="dv-page-add" disabled={!canEditPages} onClick={handleAddPage} title={tr('Agregar página', 'Add page')} type="button">＋</button>
          <span aria-hidden="true" className="dv-pages-bar-spacer" />
          <div className="dv-zoom-hud">
            <button aria-label={t.fit_zoom} className="dv-zoom-fit" onClick={fitToCanvas} title={t.fit_zoom} type="button">⤢</button>
            <button aria-label={t.zoom_out} className="dv-zoom-step" onClick={() => changeZoom(Math.max(minZoom, zoom - 10))} type="button">−</button>
            <input aria-label={t.canvas_zoom} aria-valuetext={`${zoom}%`} max="200" min={minZoom} onChange={(event) => changeZoom(Number(event.target.value))} type="range" value={zoom} />
            <button aria-label={t.zoom_in} className="dv-zoom-step" onClick={() => changeZoom(Math.min(200, zoom + 10))} type="button">+</button>
            <span className="dv-zoom-value">{zoom}%</span>
          </div>
        </div>

        {pageMenu && (
          <div aria-label={tr('Acciones de página', 'Page actions')} className="dv-context-menu" role="menu" ref={pageMenuRef} style={{ left: pageMenu.x, top: pageMenu.y }}>
            <button role="menuitem" disabled={!canEditPages} onClick={() => {
              if (menuPage) {setRenamingPage({ id: menuPage.page_id, value: menuPage.display_name || menuPage.name });}
              setPageMenu(null);
            }} type="button">{tr('Renombrar página', 'Rename page')}</button>
            <button role="menuitem" disabled={!canEditPages || !pasteId} onClick={() => { if (pasteId) {copyVisualTo(pasteId, pageMenu.pageId);} setPageMenu(null); }} type="button">{tr('Pegar visual', 'Paste visual')}</button>
            <button role="menuitem" disabled={!canEditPages} onClick={() => { handleDuplicatePage(pageMenu.pageId); setPageMenu(null); }} type="button">{tr('Duplicar página', 'Duplicate page')}</button>
            <button role="menuitem" disabled={!canEditPages || !menuPage || (!menuPage.is_hidden && currentPages.filter((page) => !page.is_hidden).length <= 1)} onClick={() => { if (menuPage) {handleTogglePage(menuPage);} setPageMenu(null); }} type="button">{menuPage?.is_hidden ? tr('Mostrar página', 'Show page') : tr('Ocultar página', 'Hide page')}</button>
            <button aria-keyshortcuts="Control+Shift+ArrowLeft" role="menuitem" disabled={!canEditPages || menuPage === currentPages[0]} onClick={() => { handleMovePage(pageMenu.pageId, -1); setPageMenu(null); }} type="button">{tr('Mover a la izquierda', 'Move left')}</button>
            <button aria-keyshortcuts="Control+Shift+ArrowRight" role="menuitem" disabled={!canEditPages || menuPage === currentPages.at(-1)} onClick={() => { handleMovePage(pageMenu.pageId, 1); setPageMenu(null); }} type="button">{tr('Mover a la derecha', 'Move right')}</button>
            <button role="menuitem" disabled={!canEditPages || head.presentation_ir.pages.length <= 1} onClick={() => { handleDeletePage(pageMenu.pageId); setPageMenu(null); }} type="button">{tr('Eliminar página', 'Delete page')}</button>
          </div>
        )}

        {visualMenu && (
          <div aria-label={tr('Acciones del visual', 'Visual actions')} className="dv-context-menu" role="menu" ref={visualMenuRef} style={{ left: visualMenu.x, top: visualMenu.y }}>
            <button role="menuitem" type="button" onClick={() => {
              const visual = activePresentation.visuals.find((item) => item.id === visualMenu.visualId);
              if (visual) {
                setSelectedId(visual.id);
                setReferencedVisualId(visual.id);
                setAgentPrefill(tr(`Ayúdame a modificar el gráfico "${visual.title || visual.name}"`, `Help me change the chart "${visual.title || visual.name}"`));
                if (narrow) {setDrawer('agent');}
                else {setAgentCollapsed(false);}
              }
              setVisualMenu(null);
            }}>{tr('Referenciar al chatbot', 'Reference in the assistant')}</button>
            <button role="menuitem" disabled={!canAuthor || Boolean(proposal)} onClick={() => { handleCopyVisual(visualMenu.visualId); setVisualMenu(null); }} type="button">{tr('Copiar visual', 'Copy visual')}</button>
            <button role="menuitem" disabled={!canAuthor || Boolean(proposal) || !pasteId} onClick={() => { if (pasteId) {copyVisualTo(pasteId, effectivePageId);} setVisualMenu(null); }} type="button">{tr('Pegar visual', 'Paste visual')}</button>
            <button role="menuitem" disabled={!canAuthor || Boolean(proposal)} onClick={() => { copyVisualTo(visualMenu.visualId, effectivePageId); setVisualMenu(null); }} type="button">{tr('Duplicar visual', 'Duplicate visual')}</button>
            <button role="menuitem" disabled={!canAuthor || Boolean(proposal)} onClick={() => { const visual = activePresentation.visuals.find((item) => item.id === visualMenu.visualId); if (visual) {handleRemoveForId(visual.id);} setVisualMenu(null); }} type="button">{tr('Eliminar visual', 'Delete visual')}</button>
          </div>
        )}

      <footer className="dv-studio-footer dv-sr-only">
        <span>{projectName ?? doc.doc_id}</span>
        <span>{tr('Versión de trabajo', 'Working version')} v{head.number} · {versionStatus(head.status)}</span>
        <span>{tr('Versión publicada:', 'Published version:')} {remoteMode && remotePublished !== null ? `v${remotePublished}` : published ? `v${published.number}` : tr('ninguna', 'none')}</span>
        <span>{contentCounts(activePresentation.visuals.length, head.model.metrics.length)} · {counted(head.model.filters.length, ['filtro', 'filtros'], ['filter', 'filters'])}</span>
      </footer>
    </main>
  );
};

function normalizeDataSearch(value: string): string {
  return value.normalize('NFD').replaceAll(/\p{M}/gu, '').toLowerCase();
}

function withInitialVisuals(document: Document, visuals: VisualLayoutSpec[]): Document {
  const head = getHeadVersion(document);
  if (visuals.length === 0 || head.presentation.visuals.length > 0) {return document;}
  return applyOps(document, [], {
    message: tr('Cargar visuales iniciales', 'Load initial visuals'),
    presentation: createPresentation(visuals),
  });
}

function defaultBindingForModel(kind: string, model: Document['versions'][number]['model']): {
  dataRoles: Record<string, string>;
  title: string;
} {
  const entity = model.entities.find((candidate) => !candidate.hidden) ?? model.entities[0];
  const fields = entity?.fields.filter((field) => !field.hidden) ?? [];
  const dimensions = fields.filter((field) => (
    field.data_type === 'string' || field.data_type === 'date'
    || field.data_type === 'datetime' || field.data_type === 'boolean'
  ));
  const dimension = dimensions[0] ?? fields[0];
  const secondDimension = dimensions.find((candidate) => candidate !== dimension) ?? dimension;
  const numericField = fields.find((field) => field.data_type === 'integer' || field.data_type === 'decimal');
  const metrics = model.metrics.filter((candidate) => !candidate.hidden);
  const metric = metrics[0];
  const secondMetric = metrics.find((candidate) => candidate !== metric) ?? metric;
  const valueRef = metric
    ? `measure:${metric.name}`
    : dimension
      ? `field:${dimension.name}`
      : 'measure:Sales';
  const dimensionRef = dimension ? `field:${dimension.name}` : 'field:Region';
  const secondDimensionRef = secondDimension ? `field:${secondDimension.name}` : dimensionRef;
  const secondValueRef = secondMetric
    ? `measure:${secondMetric.name}`
    : numericField
      ? `field:${numericField.name}`
      : valueRef;
  const rawValueRef = numericField ? `field:${numericField.name}` : valueRef;
  const dataRoles: Record<string, string> = (() => {
    switch (kind) {
      case 'card': case 'kpi': case 'gauge': {
        const roles: Record<string, string> = { value: valueRef };
        if (kind === 'gauge') {roles.target_metric = secondValueRef;}
        return roles;
      }
      case 'bullet': {
        return { category: dimensionRef, comparison_metric: secondValueRef, value: valueRef };
      }
      case 'combo': {
        return { category: dimensionRef, comparison_metric: secondValueRef, value: valueRef };
      }
      case 'heatmap': {
        return { column: secondDimensionRef, row: dimensionRef, value: valueRef };
      }
      case 'matrix': {
        return { column: secondDimensionRef, row: dimensionRef, value: valueRef };
      }
      case 'histogram': {
        return { value: rawValueRef };
      }
      case 'box_plot': {
        return { category: dimensionRef, value: rawValueRef };
      }
      case 'stacked_bar': {
        return { category: dimensionRef, series: secondDimensionRef, value: valueRef };
      }
      case 'stacked_column': {
        return { category: dimensionRef, series: secondDimensionRef, value: valueRef };
      }
      case 'percent_stacked_bar': {
        return { category: dimensionRef, series: secondDimensionRef, value: valueRef };
      }
      case 'percent_stacked_column': {
        return { category: dimensionRef, series: secondDimensionRef, value: valueRef };
      }
      case 'stacked_area': {
        return { category: dimensionRef, series: secondDimensionRef, value: valueRef };
      }
      case 'ribbon': {
        return { category: dimensionRef, series: secondDimensionRef, value: valueRef };
      }
      case 'percent_stacked_area': {
        return { category: dimensionRef, series: secondDimensionRef, value: valueRef };
      }
      case 'multi_row_card': {
        return secondValueRef === valueRef ? { value: valueRef } : { value: valueRef, value_2: secondValueRef };
      }
      case 'shape': case 'sankey': case 'sunburst': case 'density': case 'polygon': {
        return rolesForKindChange('bar', kind, { category: dimensionRef, value: valueRef },
          dimensions.map((candidate) => `field:${candidate.name}`),
          fields.filter((field) => field.data_type === 'integer' || field.data_type === 'decimal').map((field) => `field:${field.name}`));
      }
      case 'packed_bubbles': {
        return { category: dimensionRef, value: valueRef };
      }
      case 'gantt': {
        const dateDimension = dimensions.find((candidate) => candidate.data_type === 'date' || candidate.data_type === 'datetime') ?? dimension;
        return {
          category: dimensionRef,
          value: rawValueRef,
          x_axis: dateDimension ? `field:${dateDimension.name}` : dimensionRef,
        };
      }
      case 'slicer': {
        return { category: dimensionRef };
      }
      default: {
        if (isAnalysisKind(kind)) {
          return normalizeAnalysisRoles(kind, { category: dimensionRef, value: valueRef },
            dimensions.map((candidate) => `field:${candidate.name}`));
        }
        return { category: dimensionRef, value: valueRef };
      }
    }
  })();
  return {
    dataRoles,
    title: metric ? modelLabel(metric).replaceAll('_', ' ') : dimension ? modelLabel(dimension).replaceAll('_', ' ') : tr('Nuevo visual', 'New visual'),
  };
}

function viewerHref(
  headNumber: number,
  remote?: RemoteAuthoringConfig,
  remoteDurable?: {
    versionId?: string | null;
    versionNumber?: number | null;
    publishedVersion?: number | null;
  } | null,
  storageKey?: string,
): string {
  const query = new URLSearchParams(typeof window === 'undefined' ? '' : window.location.search);
  query.set('mode', 'viewer');
  if (remote) {
    query.set('project', remote.projectId);
    const durableVersion = remoteDurable?.versionId
      || (remoteDurable?.versionNumber !== undefined && remoteDurable?.versionNumber !== null
        ? String(remoteDurable.versionNumber)
        : String(headNumber));
    query.set('version', durableVersion);
    if (remoteDurable?.publishedVersion !== null && remoteDurable?.publishedVersion !== undefined) {
      query.set('publication', String(remoteDurable.publishedVersion));
      query.set('publishedVersion', String(remoteDurable.publishedVersion));
    }
    if (remote.endpoint) {
      query.set('endpoint', `${remote.endpoint.replace(/\/+$/, '')}/api/versions/${encodeURIComponent(durableVersion)}/runtime`);
    }
    query.delete('localVersion');
    query.delete('localDraft');
  } else if (!query.get('version')?.trim() && !query.get('endpoint')?.trim()) {
    query.set('localVersion', String(headNumber));
    if (storageKey) {query.set('localDraft', storageKey);}
  } else {
    query.delete('localVersion');
  }
  return `?${query.toString()}`;
}

function agentCommitMessage(prompt: string): string {
  const safe = prompt
    .replaceAll(/[\u0000-\u001F\u007F]/g, ' ')
    .replaceAll(/\s+/g, ' ')
    .trim()
    .slice(0, 160);
  return tr(`Agente: ${safe || 'propuesta aplicada'}`, `Agent: ${safe || 'proposal applied'}`);
}

export default VisualAuthoringEditor;

import { DEMO_TEXTS, useDemoLang } from '../demos/demoLang';
import React, { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { name } from '@gdp-ts/core';
import type { Named } from '@gdp-ts/core';
import { loadDeferredAssistant } from './assistantBoundary';
import type { DeferredAssistantProps } from './DeferredAssistant';
import { AuthoringCanvas, MIN_VISUAL_HEIGHT, MIN_VISUAL_WIDTH } from './AuthoringCanvas';
import type { CanvasRuntime } from './AuthoringCanvas';
import type { DataConnectionsPanelProps } from '../connections/DataConnectionsPanel';
import type { PublicationActionsPanelProps } from '../publication/PublicationActionsPanel';
import type { PublicationPrincipal, PublicationRecord } from '../publication/actions';
import { decodeCandidate } from '../publication/candidate';
import { runtimeEndpointFor } from '../runtime/endpoints';
import { fetchRuntime, loadRuntimeClient, requestAnalysis } from '../runtime/deferred';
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
import type { LocalDataset } from './csv';
import { saveLocalDataset } from './datasetStorage';
import { diff, diffCanonicalAuthoring } from './diff';
import { jsonEqual } from './jsonEqual';
import { addFilter, addMetric, removeFilter, removeMetric, updateFilter } from './operations';
import { createVisual } from './seed';
import { saveDraft } from './storage';
import { presentationFromIR } from './presentationBridge';
import { isAnalysisKind, normalizeAnalysisRoles } from './analysisRoles';
import type { RemoteHistory } from './remoteHistory';
import { fetchProject, useRemoteContext } from './remoteSession';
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
  RemoteRollbackRequest,
  RemoteSaveState,
  RemoteVersionMetadata,
  SemanticDiff,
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
  newRemoteIdempotencyKey,
  presentationOpsFromVisualOps,
  remoteBaseFromVersion,
  remoteHeadDocument,
  rollback,
} from './versioning';

export interface RemoteAuthoringConfig {
  endpoint: string;
  projectId: string;
  authToken?: string;
  trustedApiBaseUrl?: string;
  getAccessToken?: () => string | Promise<string>;
  principal?: PublicationPrincipal;
  sessionEpoch?: number;
  fetchImpl?: typeof fetch;
}

export type AuthoringPaneKey = 'agent' | 'data' | 'filters' | 'visual';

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
  initiallyCollapsedPanes?: boolean;
  onDocumentChange?: (doc: Document) => void;
  storageKey?: string;
  permissions?: readonly AuthoringPermission[];
  defaultCollapsedPanes?: readonly AuthoringPaneKey[];
  onRequestPublication?: (version: number) => void;
  onManageConnections?: () => void;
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
const ChangesView = lazy(() => import('./HistoryViews').then((module) => ({ default: module.ChangesView })));

const FIELD_TYPE_LABELS: Record<string, string> = {
  binary: 'binario', boolean: 'booleano', date: 'fecha', datetime: 'fecha y hora',
  decimal: 'número', integer: 'número entero', string: 'texto', time: 'hora',
  unknown: 'tipo desconocido', variant: 'tipo variable',
};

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
  initiallyCollapsedPanes = false,
  onDocumentChange,
  storageKey,
  permissions = ALL_AUTHORING_PERMISSIONS,
  defaultCollapsedPanes = [],
  onRequestPublication,
  onManageConnections,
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
  const [storageError, setStorageError] = useState('');
  const [datasetStorageError, setDatasetStorageError] = useState('');
  const [importingCsv, setImportingCsv] = useState(false);
  const [dataPaneCollapsed, setDataPaneCollapsed] = useState(initiallyCollapsedPanes || defaultCollapsedPanes.includes('data'));
  const [dataSearch, setDataSearch] = useState('');
  const dataSearchRef = useRef<HTMLInputElement | null>(null);
  const [inspectorCollapsed, setInspectorCollapsed] = useState(initiallyCollapsedPanes || defaultCollapsedPanes.includes('visual'));
  const [filtersCollapsed, setFiltersCollapsed] = useState(initiallyCollapsedPanes || defaultCollapsedPanes.includes('filters'));
  const [agentCollapsed, setAgentCollapsed] = useState(defaultCollapsedPanes.includes('agent'));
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
  const [pageMenu, setPageMenu] = useState<{ pageId: string; x: number; y: number } | null>(null);
  const pageMenuRef = useRef<HTMLDivElement | null>(null);
  const visualMenuRef = useRef<HTMLDivElement | null>(null);
  const [visualMenu, setVisualMenu] = useState<{ visualId: string; x: number; y: number } | null>(null);
  const [referencedVisualId, setReferencedVisualId] = useState<string | null>(null);
  const [agentPrefill, setAgentPrefill] = useState('');
  const [zoom, setZoom] = useState(80);
  const [autoFit, setAutoFit] = useState(true);
  const [paneWidths, setPaneWidths] = useState({ agent: 240, data: 240, filters: 240, visual: 280 });
  const [undoStack, setUndoStack] = useState<SessionTransition[]>([]);
  const [redoStack, setRedoStack] = useState<SessionTransition[]>([]);
  const expectedHistoryHead = useRef<number | DurableHead | null>(null);
  const paneResizeCleanup = useRef<(() => void) | null>(null);
  const canvasViewportRef = useRef<HTMLDivElement | null>(null);
  const [renamingPage, setRenamingPage] = useState<{ id: string; value: string } | null>(null);
  const pageTabsRef = useRef<HTMLDivElement | null>(null);
  const [pageScroll, setPageScroll] = useState({ previous: false, next: false });
  const canConsume = hasAuthoringPermission(permissions, 'consume');
  const canAuthor = hasAuthoringPermission(permissions, 'author') && view !== 'history';
  const canRequestPublish = hasAuthoringPermission(permissions, 'request_publish');
  const canRevert = hasAuthoringPermission(permissions, 'revert');
  const canManageConnections = hasAuthoringPermission(permissions, 'manage_connections');
  const importBusyRef = React.useRef(false);

  const [remoteHead, setRemoteHead] = useState<{ version_number: number; checksum: string } | null>(null);
  const [remoteVersionId, setRemoteVersionId] = useState<string | null>(null);
  const [docVersion, setDocVersion] = useState<{ context: symbol; id: string } | null>(null);
  const [runtimeState, setRuntimeState] = useState<(
    | { status: 'loading' }
    | { status: 'unavailable'; message: string }
    | { status: 'ready'; payload: RuntimePayload }
  ) & { context: symbol; versionId: string } | null>(null);
  const [runtimeNonce, setRuntimeNonce] = useState(0);
  const [connectionsFor, setConnectionsFor] = useState<symbol | null>(null);
  const [remoteState, setRemoteState] = useState<RemoteSaveState>(remoteMode ? 'loading' : 'ready');
  const [remoteError, setRemoteError] = useState('');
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

  const recordTransition = (base: number, nextHead: number | DurableHead, intent: HistoryIntent) => {
    const expected = expectedHistoryHead.current;
    const followsSession = (typeof expected === 'number' ? expected : expected?.version_number) === base;
    expectedHistoryHead.current = nextHead;
    if (intent === 'edit') {
      const entry = { after: typeof nextHead === 'number' ? nextHead : nextHead.version_number, before: base };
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
    expectedHistoryHead.current = null;
    setUndoStack([]);
    setRedoStack([]);
  };

  const remoteSaveLabel: Record<RemoteSaveState, string> = {
    loading: 'Cargando proyecto remoto…',
    ready: 'Guardado en el servicio',
    saving: 'Guardando en el servicio…',
    'server-error': 'Error del servicio',
    'stale-conflict': 'Conflicto de versión',
  };

  const remoteFetch = async (path: string, init: RequestInit = {}): Promise<Response> => {
    if (!remote) {throw new Error('modo remoto no configurado');}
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

  const loadRemoteProject = async (conflict: boolean, quiet = false, signal?: AbortSignal, expectedPublished?: number, confirmedHead?: DurableHead): Promise<Document | null> => {
    if (!remoteMode || !remote) {return null;}
    const session = remoteSession.current;
    if (!isCurrentRemoteSession(session) || signal?.aborted) {return null;}
    const load = ++remoteLoad.current;
    if (!conflict && !quiet) {
      setRemoteState('loading');
      setRemoteError('');
    }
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
      if (expectedPublished !== undefined && page.published_version !== expectedPublished) {throw new Error('La publicación canónica no coincide con la activación.');}
      const nextHead = remoteBaseFromVersion(canonicalHead);
      const expected = confirmedHead ?? expectedHistoryHead.current;
      if (expected !== null && !jsonEqual(expected, nextHead)) {clearSessionHistory();}
      reading = false;
      historyClient.current = client;
      setHistorySession({ client, context: remoteContext });
      const loaded = remoteHeadDocument({ head: canonicalHead, history: [], project_id: remote.projectId, published_version: page.published_version });
      setDoc(loaded);
      setRemoteHead(nextHead);
      setRemoteVersionId(canonicalHead.id);
      setDocVersion({ context: remoteContext, id: canonicalHead.id });
      setHistorySelection(null);
      if (!quiet) {
        setSelectedId(null);
        setProposal(null);
        pendingRemote.current = null;
      }
      setRemoteState(conflict ? 'stale-conflict' : 'ready');
      setRemoteNotice(conflict
        ? 'El proyecto cambió en el servicio; se cargó la versión vigente y tus cambios pendientes se descartaron.'
        : '');
      setValidationError('');
      return loaded;
    } catch (error: unknown) {
      if (!isCurrentRemoteSession(session) || load !== remoteLoad.current || signal?.aborted) {return null;}
      setRemoteError(error instanceof Error ? error.message : 'No se pudo cargar el proyecto remoto.');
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
      if (response.ok) {pendingRemote.current = null;}
      const body: unknown = await response.json().catch(() => null);
      if (!isCurrentRemoteSession(session)) {return;}
      if (response.ok) {
        const version = body as RemoteDurableVersion;
        const confirmedHead = remoteBaseFromVersion(version);
        setRemoteHead(confirmedHead);
        setRemoteVersionId(version.id);
        setValidationError('');
        setRemoteError('');
        setRemoteNotice('');
        setRemoteState('saving');
        const canonical = await loadRemoteProject(false, true, undefined, undefined, confirmedHead);
        if (canonical && isCurrentRemoteSession(session)) {
          if (getHeadVersion(canonical).number === version.version_number) {
            const canonicalVersion = historyClient.current?.snapshot().details.get(version.id);
            if (canonicalVersion?.checksum === confirmedHead.checksum) {
              recordTransition(batch.baseVersion, confirmedHead, batch.intent);
            }
          }
          onDocumentChange?.(canonical);
        }
        return;
      }
      const errorCode = body && typeof body === 'object' && 'error' in body
        ? String((body as { error: unknown }).error)
        : '';
      if (response.status === 409) {
        pendingRemote.current = null;
        clearSessionHistory();
        await loadRemoteProject(true);
        return;
      }
      setRemoteError(errorCode
        ? `El servicio rechazó el cambio (${errorCode}).`
        : `El servicio rechazó el cambio (HTTP ${response.status}).`);
      setRemoteState('server-error');
    } catch (error: unknown) {
      if (!isCurrentRemoteSession(session)) {return;}
      setRemoteError(error instanceof Error ? error.message : 'No se pudo contactar el servicio remoto.');
      setRemoteState('server-error');
    }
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
    pendingRemote.current = null;
    const canonical = await loadRemoteProject(false);
    if (canonical && isCurrentRemoteSession(session)) {onDocumentChange?.(canonical);}
  };

  useEffect(() => {
    const session = { context: remoteContext, controller: new AbortController() };
    remoteSession.current = session;
    historyClient.current = null;
    setHistorySession(null);
    pendingRemote.current = null;
    setDoc(remoteMode ? initialDocument : withInitialVisuals(initialDocument, initialVisuals));
    setRemoteHead(null);
    setRemoteVersionId(null);
    setDocVersion(null);
    setRuntimeState(null);
    setConnectionsFor(null);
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
    setValidationError('');
    clearSessionHistory();
    const initialPage = initialHistory?.snapshot().page;
    const initialHead = initialPage?.anchor && initialHistory?.snapshot().details.get(initialPage.anchor.id);
    if (remote && initialHistory && initialHead && initialPage.project_id === remote.projectId) {
      historyClient.current = initialHistory;
      setHistorySession({ client: initialHistory, context: remoteContext });
      setRemoteHead(remoteBaseFromVersion(initialHead));
      setRemoteVersionId(initialHead.id);
      setDocVersion({ context: remoteContext, id: initialHead.id });
      setRemoteState('ready');
    } else if (remoteMode) {void loadRemoteProject(false);}
    else {setRemoteState('ready');}
    return () => {
      session.controller.abort();
      if (remoteSession.current === session) {remoteSession.current = null;}
    };
  }, [remoteContext]);

  const head = getHeadVersion(doc);
  const visibleData = useMemo(() => {
    const query = normalizeDataSearch(dataSearch.trim());
    return {
      entities: head.model.entities.map((entity) => ({
        ...entity,
        fields: entity.fields.filter((field) => !field.hidden
          && normalizeDataSearch(`${entity.name}.${field.name}`).includes(query)),
      })).filter((entity) => entity.fields.length > 0),
      metrics: head.model.metrics.filter((metric) => normalizeDataSearch(metric.name).includes(query)),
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
  const selectPage = previewingHistory ? setHistoricalPageId : setActivePageId;
  const effectivePageId = (selectedPageId && currentPages.some((p) => p.page_id === selectedPageId))
    ? selectedPageId
    : (currentPages[0]?.page_id ?? 'canvas');
  const activePresentation = useMemo(
    () => presentationFromIR(head.presentation_ir, effectivePageId),
    [head.presentation_ir, effectivePageId],
  );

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
      document.querySelector<HTMLButtonElement>(`button[aria-label="Ver versión ${historyReturnFocus.current}"]`)?.focus();
      historyReturnFocus.current = null;
    }
  }, [view, historical]);
  const selected = activePresentation.visuals.find((visual) => visual.id === selectedId) ?? null;
  useEffect(() => {
    if (!agentRequest.current) {return;}
    agentRequest.current.abort();
    agentRequest.current = null;
    setAgentBusy(false);
    setAgentResponse('El dashboard cambió durante la consulta. Vuelve a enviar tu solicitud con la versión actual.');
  }, [head.number, effectivePageId]);
  const preview = useMemo(() => {
    if (!proposal) {return { presentation: activePresentation, error: '' };}
    try {
      return { error: '', presentation: materializeVisuals(activePresentation, proposal.visual_ops) };
    } catch (error: unknown) {
      return {
        error: error instanceof Error ? error.message : 'Error desconocido',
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
        setRuntimeState({ ...stamp, message: error.message, status: 'unavailable' });
      }
    });
    return () => {
      controller.abort();
      session.controller.signal.removeEventListener('abort', abort);
    };
  }, [remoteContext, runtimeTarget, runtimeNonce]);
  const runtimeForTarget = runtimeState && runtimeTarget && runtimeState.context === remoteContext
    && runtimeState.versionId === runtimeTarget ? runtimeState : null;
  const canvasBaseline = view === 'history' ? historicalPresentation?.visuals : activePresentation.visuals;
  const proposalChangesModel = view === 'canvas' && Boolean(proposal?.semantic_ops.length);
  const canvasRuntime = useMemo((): CanvasRuntime | undefined => {
    if (!remoteMode) {return undefined;}
    if (!runtimeForTarget || runtimeForTarget.status === 'loading' || !canvasBaseline) {return { status: 'loading' };}
    if (runtimeForTarget.status === 'unavailable') {return { message: runtimeForTarget.message, status: 'unavailable' };}
    return { baseline: canvasBaseline, modelChanged: proposalChangesModel, payload: runtimeForTarget.payload, status: 'ready' };
  }, [remoteMode, runtimeForTarget, canvasBaseline, proposalChangesModel]);
  const canvasAnalyze = useMemo((): RequestAnalysis | undefined => {
    if (!remote || !runtimeTarget || runtimeForTarget?.status !== 'ready') {return undefined;}
    const target = {
      authToken: remote.authToken,
      baseUrl: remote.trustedApiBaseUrl ?? remote.endpoint,
      fetchImpl: remote.fetchImpl as RuntimeFetch | undefined,
      materializationToken: runtimeForTarget.payload.materialization_token,
      runtimeEndpoint: runtimeEndpointFor(runtimeTarget, remote.endpoint),
    };
    return (request, signal) => requestAnalysis(target, request, signal);
  }, [remote?.authToken, remote?.endpoint, remote?.trustedApiBaseUrl, remote?.fetchImpl, runtimeTarget, runtimeForTarget]);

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
      throw new Error('El proyecto remoto cambió durante la importación.');
    }
    pendingRemote.current = null;
    setProposal(null);
    const canonical = await loadRemoteProject(false, true);
    if (!isCurrentRemoteSession(session)) {throw new Error('El proyecto remoto cambió durante la importación.');}
    if (!canonical || getHeadVersion(canonical).number < version.version_number) {
      setRemoteError(`La versión v${version.version_number} se guardó, pero no se pudo leer su estado canónico. Recarga desde el servicio.`);
      setRemoteState('server-error');
      throw new Error('Lectura canónica no disponible tras la importación.');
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
    const title = head.presentation_ir.title || head.model.name;
    document.title = `${title} · DataVIZ Studio`;
  }, [head.presentation_ir.title, head.model.name]);

  useEffect(() => {
    if (remoteMode || !storageKey || typeof window === 'undefined') {return;}
    try {
      saveDraft(window.localStorage, storageKey, doc);
      setStorageError('');
    } catch (error: unknown) {
      const detail = error instanceof Error ? ` ${error.message}` : '';
      setStorageError(`El cambio sigue abierto, pero no se pudo guardar localmente.${detail}`);
    }
  }, [doc, storageKey, remoteMode]);

  useEffect(() => {
    if (remoteMode || !storageKey || !dataset || typeof window === 'undefined') {return;}
    try {
      saveLocalDataset(window.localStorage, `${storageKey}.dataset`, dataset);
      setDatasetStorageError('');
    } catch (error: unknown) {
      const detail = error instanceof Error ? ` ${error.message}` : '';
      setDatasetStorageError(`Los datos siguen abiertos, pero no se pudieron guardar localmente.${detail}`);
    }
  }, [dataset, storageKey, remoteMode]);

  const commit = (
    semanticOps: Operation[],
    visualOps: VisualOperation[],
    message: string,
    applyingProposal = false,
  ): boolean => {
    if (!canAuthor) {
      setValidationError('No tienes permiso para crear o modificar este proyecto.');
      return false;
    }
    if (proposal && !applyingProposal) {
      setValidationError('Aplica o rechaza la propuesta del agente antes de editar manualmente.');
      return false;
    }
    if (importBusyRef.current) {
      setValidationError('Espera a que termine la importación de datos antes de editar.');
      return false;
    }

    if (remoteMode) {
      if (remoteState !== 'ready' || !isCurrentRemoteSession(remoteSession.current)) {
        setValidationError(
          remoteState === 'saving'
            ? 'Espera a que el servicio confirme el guardado actual.'
            : remoteState === 'loading'
              ? 'El proyecto remoto todavía se está cargando.'
              : remoteState === 'stale-conflict'
                ? 'El proyecto cambió en el servicio; usa la versión vigente antes de editar.'
                : 'Resuelve el error del servicio antes de seguir editando.',
        );
        return false;
      }
      if (!remoteHead) {
        setValidationError('El proyecto remoto no tiene un head durable cargado.');
        return false;
      }
      try {
        const presentation = materializeVisuals(activePresentation, visualOps);
        const next = applyOps(doc, semanticOps, {
          activePageId: effectivePageId,
          message,
          presentation,
        });
        const nextHead = getHeadVersion(next);
        const presentationOps = presentationOpsFromVisualOps(
          nextHead.presentation_ir,
          visualOps,
          effectivePageId,
        );
        const request = buildRemoteDraftRequest({
          checksum: remoteHead.checksum,
          interaction_ops: [],
          message,
          presentation_ops: presentationOps,
          semantic_ops: semanticOps,
          version_number: remoteHead.version_number,
        });
        pendingRemote.current = {
          baseVersion: remoteHead.version_number,
          idempotencyKey: newRemoteIdempotencyKey(),
          intent: 'edit',
          kind: 'draft',
          request,
        };
        setDoc(next);
        setProposal(null);
        setValidationError('');
        setRemoteError('');
        setRemoteState('saving');
        void persistRemoteMutation(pendingRemote.current);
        return true;
      } catch (error: unknown) {
        setValidationError(error instanceof Error ? error.message : String(error));
        return false;
      }
    }

    try {
      const presentation = materializeVisuals(activePresentation, visualOps);
      const next = applyOps(doc, semanticOps, {
        activePageId: effectivePageId,
        message,
        presentation,
      });
      setDoc(next);
      recordTransition(head.number, getHeadVersion(next).number, 'edit');
      setProposal(null);
      setValidationError('');
      onDocumentChange?.(next);
      return true;
    } catch (error: unknown) {
      setValidationError(error instanceof Error ? error.message : String(error));
      return false;
    }
  };

  const handleAddVisual = (kind: string) => {
    const binding = defaultBindingForModel(kind, head.model);
    const visual = createVisual(kind, activePresentation.visuals.length, {
      data_roles: binding.dataRoles,
      id: uniqueVisualId(activePresentation.visuals),
      title: activeDataset ? binding.title : undefined,
    });
    if (commit([], [addVisual(visual)], `Agregar ${visual.title}`)) {
      setSelectedId(visual.id);
      setView('canvas');
      focusVisual(visual.id);
    }
  };

  const handleCsvImport = async (file: File | undefined) => {
    if (!file) {return;}
    if (remoteMode) {
      setValidationError('El import CSV local está desactivado en modo Studio remoto; el modelo del servicio es la autoridad.');
      return;
    }
    if (proposal) {
      setValidationError('Aplica o rechaza la propuesta del agente antes de importar datos.');
      return;
    }
    if (file.size > DEFAULT_CSV_LIMITS.maxBytes) {
      setValidationError(
        `El CSV pesa ${Math.round(file.size / (1024 * 1024))} MiB y supera el límite de 2 MiB.`,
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
      const semanticOps = csv.semanticReplacementOps(head.model, model);
      const visualOps = head.presentation.visuals.map((visual) => removeVisual(visual.id));
      const presentation = materializeVisuals(head.presentation, visualOps);
      const next = applyOps(doc, semanticOps, {
        datasetFingerprint: datasetFingerprint(parsed),
        message: `Importar CSV local ${parsed.source_filename}`,
        modelMetadata: {
          description: model.description,
          name: model.name,
          schema_version: model.schema_version,
        },
        presentation,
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
      setValidationError(error instanceof Error ? error.message : 'No se pudo importar el CSV.');
    } finally {
      importBusyRef.current = false;
      setImportingCsv(false);
    }
  };

  const handleUpdateVisual = (visual: VisualLayoutSpec, message: string) => {
    commit([], [updateVisual(visual)], message);
  };

  const commitPresentationIR = (presentationIR: PresentationIR, message: string): boolean => {
    if (importBusyRef.current) {
      setValidationError('Espera a que termine la importación de datos antes de editar.');
      return false;
    }
    if (!canAuthor) {
      setValidationError('No tienes permiso para crear o modificar este proyecto.');
      return false;
    }
    if (remoteMode) {
      setValidationError('La gestión de páginas aún no se sincroniza con el servicio remoto.');
      return false;
    }
    if (proposal) {
      setValidationError('Aplica o rechaza la propuesta del agente antes de editar manualmente.');
      return false;
    }
    try {
      const next = applyOps(doc, [], { activePageId: effectivePageId, message, presentation_ir: presentationIR });
      setDoc(next);
      recordTransition(head.number, getHeadVersion(next).number, 'edit');
      setProposal(null);
      setValidationError('');
      onDocumentChange?.(next);
      return true;
    } catch (error: unknown) {
      setValidationError(error instanceof Error ? error.message : String(error));
      return false;
    }
  };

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
  const fitZoom = (node: HTMLElement) => {
    const { clientWidth, clientHeight } = node;
    if (clientWidth <= 0 || clientHeight <= 0) {return null;}
    const fit = Math.min((clientWidth - 30) / canvasWidth, (clientHeight - 30) / canvasHeight) * 100;
    return Math.round(Math.min(200, Math.max(30, fit)));
  };
  const fitToCanvas = () => {
    setAutoFit(true);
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
      if (next !== null) {setZoom(next);}
    };
    apply();
    if (typeof ResizeObserver === 'undefined') {return;}
    const observer = new ResizeObserver(apply);
    observer.observe(node);
    return () => observer.disconnect();
  }, [autoFit, canvasWidth, canvasHeight, view]);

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
    const opener = document.activeElement as HTMLElement | null;
    (pageMenu ? pageMenuRef.current : visualMenuRef.current)
      ?.querySelector<HTMLElement>('button[role="menuitem"]:not([disabled])')?.focus();
    const close = () => setPageMenu(null);
    const closeVisual = () => setVisualMenu(null);
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') {return;}
      setPageMenu(null);
      setVisualMenu(null);
    };
    window.addEventListener('click', close);
    window.addEventListener('click', closeVisual);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('resize', position);
      window.removeEventListener('click', close);
      window.removeEventListener('click', closeVisual);
      window.removeEventListener('keydown', onKey);
      opener?.focus?.();
    };
  }, [pageMenu, visualMenu]);

  const handleAddPage = () => {
    const ir = head.presentation_ir;
    const base = ir.pages[ir.pages.length - 1];
    if (!base) {return;}
    const pageId = `page-${crypto.randomUUID()}`;
    const displayName = `Página ${ir.pages.length + 1}`;
    const nextIR: PresentationIR = {
      ...ir,
      pages: [...ir.pages, { ...base, display_name: displayName, name: pageId, page_id: pageId, properties: {}, visuals: [] }],
    };
    if (commitPresentationIR(nextIR, `Agregar página ${displayName}`)) {
      setActivePageId(pageId);
      setSelectedId(null);
    }
  };

  const handleDuplicatePage = (pageId: string) => {
    const ir = head.presentation_ir;
    const source = ir.pages.find((page) => page.page_id === pageId);
    if (!source) {return;}
    const newId = `page-${crypto.randomUUID()}`;
    const nextIR: PresentationIR = {
      ...ir,
      pages: [...ir.pages, { ...source, display_name: `${source.display_name} (copia)`, name: newId, page_id: newId, properties: { ...source.properties } }],
    };
    if (commitPresentationIR(nextIR, `Duplicar página ${source.display_name}`)) {
      setActivePageId(newId);
      setSelectedId(null);
    }
  };

  const handleDeletePage = (pageId: string) => {
    const ir = head.presentation_ir;
    if (ir.pages.length <= 1) {
      setValidationError('Debe quedar al menos una página en el dashboard.');
      return;
    }
    const page = ir.pages.find((item) => item.page_id === pageId);
    const nextIR: PresentationIR = { ...ir, pages: ir.pages.filter((item) => item.page_id !== pageId) };
    if (commitPresentationIR(nextIR, `Eliminar página ${page?.display_name ?? pageId}`)) {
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
    commitPresentationIR(nextIR, `Renombrar página a ${displayName}`);
  };

  const handleDuplicateVisual = (visual: VisualLayoutSpec) => {
    const copy: VisualLayoutSpec = {
      ...visual,
      geometry: {
        ...visual.geometry,
        x: Math.max(0, Math.min(visual.geometry.x + 28, activePresentation.canvas.width - visual.geometry.width)),
        y: Math.max(0, Math.min(visual.geometry.y + 28, activePresentation.canvas.height - visual.geometry.height)),
      },
      id: uniqueVisualId(activePresentation.visuals),
      name: `${visual.name} copia`,
      title: `${visual.title} copia`,
    };
    if (commit([], [addVisual(copy)], `Duplicar ${visual.title}`)) {setSelectedId(copy.id);}
  };

  const handleRemove = () => {
    if (!selected) {return;}
    if (commit([], [removeVisual(selected.id)], `Eliminar ${selected.title}`)) {setSelectedId(null);}
  };

  const handleRemoveForId = (visualId: string) => {
    const visual = activePresentation.visuals.find((item) => item.id === visualId);
    if (!visual) {return;}
    if (commit([], [removeVisual(visual.id)], `Eliminar ${visual.title}`)) {setSelectedId(null);}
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
      }, `Redimensionar ${selected.title}`);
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
    }, `Mover ${selected.title}`);
  };

  const handlePlan: DeferredAssistantProps['onPlan'] = (prompt, selection, localPlanner) => {
    if (agentRequest.current) {return false;}
    if (importBusyRef.current) {
      setValidationError('Espera a que termine la importación de datos antes de pedir propuestas.');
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
        setValidationError('La conexión de IA requiere el editor local y su servicio de asistente.');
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
          if (!controller.signal.aborted) {setValidationError(error instanceof Error ? error.message : 'No se pudo consultar a la IA.');}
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
      return accept(localPlanner(doc, prompt));
    } catch (error: unknown) {
      setValidationError(error instanceof Error ? error.message : 'No se pudo construir la propuesta.');
      return false;
    }
  };

  const handleApplyProposal = () => {
    if (remoteMode) {
      setValidationError('En modo Studio remoto las propuestas del agente se planifican y previsualizan, pero no se aplican directamente.');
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
        setValidationError('Espera a que el modo remoto esté listo para solicitar publicación.');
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
            const errorCode = body && typeof body === 'object' && 'error' in body
              ? String((body as { error: unknown }).error)
              : '';
            setRemoteError(errorCode
              ? `No se pudo solicitar la publicación (${errorCode}).`
              : `No se pudo solicitar la publicación (HTTP ${outcome.status}).`);
            return;
          }
          const candidate = decodeCandidate(body, remote.projectId, targetVersion.value);
          setPublicationCandidate({ context: remoteContext, id: candidate.id, version: candidate.target_version });
          setValidationError('');
          setRemoteNotice(
            `Publicación solicitada para v${candidate.target_version} en el servicio. Candidato ${candidate.id.slice(0, 8)} pendiente de aprobación.`,
          );
        });
      } catch (error: unknown) {
        if (!isCurrentRemoteSession(session)) {return;}
        setRemoteError(error instanceof Error ? error.message : 'No se pudo contactar el servicio remoto.');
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
    const message = intent === 'undo' ? `Deshacer (restaura v${version})`
      : intent === 'redo' ? `Rehacer (restaura v${version})`
      : `Restaurar v${version}`;
    if (remoteMode) {
      if (!remoteHead) {return;}
      if (intent === 'edit' && (!historySelection || historySelection.version_number !== version || !historical)) {
        setValidationError('Carga y revisa el detalle canónico antes de restaurar.');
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
        setValidationError('');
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
  const canUndo = Boolean(proposal) || undoTarget !== null;
  const canRedo = redoTarget !== null;

  const handleUndo = () => {
    if (proposal) {
      setProposal(null);
      return;
    }
    if (undoTarget) {handleRollback(undoTarget.before, 'undo');}
  };

  const handleRedo = () => {
    if (redoTarget) {handleRollback(redoTarget.after, 'redo');}
  };

  const historyShortcuts = useRef({ redo: handleRedo, undo: handleUndo });
  historyShortcuts.current = { redo: handleRedo, undo: handleUndo };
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
      }
    };
    window.addEventListener('keydown', onWindowKeyDown);
    return () => window.removeEventListener('keydown', onWindowKeyDown);
  }, []);

  return (
    <main className="dv-authoring-shell" data-testid="authoring-editor-root" id="authoring-editor-root" onKeyDown={handleKeyDown}>
      <h1 className="dv-sr-only">{head.model.name} · DataVIZ Studio</h1>
      <header className="dv-studio-header">
        <div className="dv-studio-brand">
          <a className="dv-brand-title" href="https://dataviz.matiaschicao.cl/">DataVIZ</a>
        </div>
        <nav className="dv-header-nav" aria-label="Vistas del proyecto">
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
          <strong>{(head.presentation_ir.title || head.model.name).replaceAll('_', ' ')}</strong>
          <span className="dv-save-state" data-testid={remoteMode ? 'remote-save-state' : undefined}><i /> {remoteMode ? remoteSaveLabel[remoteState] : t.saved_locally}</span>
        </div>
        <div className="dv-header-actions">
          {headerNavigation ?? <><nav aria-label="Navegación general" className="dv-nav-links">
            <a aria-current="page" href="/studio">{t.create_dashboards}</a>
            <a href="/dashboard">{t.view_dashboard}</a>
            <a href="/agents">{t.agents}</a>
          </nav>
          <div aria-label={t.switch_lang_aria} className="demo-lang-toggle" role="group">
            <button aria-pressed={lang === 'en'} className={lang === 'en' ? 'is-active' : ''} lang="en" onClick={() => setLang('en')} title="English" type="button">EN</button>
            <button aria-pressed={lang === 'es'} className={lang === 'es' ? 'is-active' : ''} lang="es" onClick={() => setLang('es')} title="Español" type="button">ES</button>
          </div></>}
          {(onRequestPublication || remoteMode)
            ? <button className="dv-button-primary" disabled={!canRequestPublish || Boolean(proposal) || datasetMissing || (remoteMode && (remoteState !== 'ready' || requestingPublication))} onClick={handleRequestPublication} type="button">Solicitar publicación v{head.number}</button>
            : <details className="dv-publication-help">
                <summary>{lang === 'en' ? 'Publishing unavailable' : 'Publicación no disponible'}</summary>
                <p>{lang === 'en' ? 'This draft is saved in your browser. Use Preview to explore it. To share it, open a connected project and request publication.' : 'Este borrador se guarda en tu navegador. Para compartirlo con otras personas, abre un proyecto conectado al servicio y solicita su publicación. «Vista» permite explorarlo aquí.'}</p>
              </details>}
          {(onManageConnections || remoteMode) && <button aria-expanded={remoteMode ? connectionsOpen : undefined} disabled={!canManageConnections} onClick={remoteMode ? () => setConnectionsFor(connectionsOpen ? null : remoteContext) : onManageConnections} type="button">Conexiones</button>}
          {remoteMode && <button aria-expanded={publicationOpen} onClick={() => setPublicationFor(publicationOpen ? null : { candidateId: '', context: remoteContext, version: remoteVersionId })} type="button">{lang === 'es' ? 'Revisar candidato' : 'Review candidate'}</button>}
          {remoteMode && publicationCandidate?.context === remoteContext && publicationCandidate.version === remoteHead?.version_number && <button onClick={() => setPublicationFor({ candidateId: publicationCandidate.id, context: remoteContext, version: remoteVersionId })} type="button">{lang === 'es' ? 'Revisar solicitud' : 'Review request'}</button>}
          {canConsume ? <a className="dv-view-link" href={viewerHref(head.number, remote, { publishedVersion: remotePublished, versionId: remoteVersionId, versionNumber: remoteHead?.version_number }, storageKey)} title={lang === 'en' ? 'Open viewer' : 'Abrir visor'}>{lang === 'en' ? 'Preview' : 'Vista'}</a> : <span aria-disabled="true" className="dv-view-link">{lang === 'en' ? 'Preview' : 'Vista'}</span>}
        </div>
      </header>

      {validationError && <div className="dv-validation-error" role="alert"><strong>No se aplicó el cambio.</strong> {validationError}<button aria-label="Cerrar error" onClick={() => setValidationError('')} type="button">×</button></div>}
      {storageError && <div className="dv-validation-error" role="alert"><strong>Borrador sin guardar.</strong> {storageError}<button aria-label="Cerrar error de guardado" onClick={() => setStorageError('')} type="button">×</button></div>}
      {datasetStorageError && <div className="dv-validation-error" role="alert"><strong>Datos sin guardar.</strong> {datasetStorageError}<button aria-label="Cerrar error de datos" onClick={() => setDatasetStorageError('')} type="button">×</button></div>}
      {datasetMissing && <div className="dv-validation-error" role="alert" data-testid="dataset-missing-banner"><strong>Datos importados no disponibles.</strong> Esta versión se creó desde un CSV que no coincide con los datos cargados; las vistas usan datos de muestra. Reimporta el CSV antes de solicitar publicación.</div>}
      {remoteMode && remoteError && (
        <div className="dv-validation-error" role="alert" data-testid="remote-error-banner">
          <strong>Studio remoto.</strong> {remoteError}
          {remoteState === 'server-error' && (
            <>
              {pendingRemote.current && <>{' '}<button onClick={retryPendingMutation} type="button">Reintentar sincronización</button></>}
              {' '}<button onClick={() => { void reloadRemoteProject(); }} type="button">Recargar desde el servicio</button>
            </>
          )}
          {remoteState !== 'server-error' && <button aria-label="Cerrar error remoto" onClick={() => setRemoteError('')} type="button">×</button>}
        </div>
      )}
      {remoteMode && remoteState === 'stale-conflict' && (
        <div className="dv-validation-error" role="alert" data-testid="remote-stale-banner">
          <strong>Conflicto de versión.</strong> {remoteNotice}
          <button onClick={() => { setRemoteState('ready'); setRemoteNotice(''); }} type="button">Usar versión vigente</button>
        </div>
      )}
      {remoteMode && remoteState === 'ready' && remoteNotice && (
        <div className="dv-validation-error" role="alert" data-testid="remote-notice-banner">
          <strong>Studio remoto.</strong> {remoteNotice}
          <button aria-label="Cerrar aviso remoto" onClick={() => setRemoteNotice('')} type="button">×</button>
        </div>
      )}

      {canvasRuntime?.status === 'unavailable' && (view === 'canvas' || view === 'history') && (
        <div className="dv-validation-error" role="alert" data-testid="remote-runtime-error">
          <strong>Datos del servicio no disponibles.</strong> {canvasRuntime.message}
          <button onClick={() => setRuntimeNonce((value) => value + 1)} type="button">Reintentar datos</button>
        </div>
      )}

      <div className="dv-studio-shell">
        <div className="dv-studio-main">
          {connectionsOpen && remote && canManageConnections && (
            <div className="dv-connections-host">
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
              </div> : <p role="status" aria-busy="true">{lang === 'es' ? 'Cargando conexiones…' : 'Loading connections…'}</p>}
              <button onClick={() => setConnectionsFor(null)} type="button">{lang === 'es' ? 'Cerrar conexiones' : 'Close connections'}</button>
            </div>
          )}
          {publicationOpen && remote && publicationFor && (
            PublicationPanel ? <PublicationPanel key={`${remote.projectId}-${publicationFor.candidateId}`} contextKey={remoteContext} fetchReview={fetchPublicationReview} projectId={remote.projectId} initialCandidateId={publicationFor.candidateId} locale={lang} principal={remote.principal} permissions={{ canRequest: canRequestPublish, canApprove: hasAuthoringPermission(permissions, 'publish'), canActivate: hasAuthoringPermission(permissions, 'publish'), canRollback: canRevert }} onActivated={reloadActivatedPublication} onClose={() => setPublicationFor(null)} />
              : <section><p role={publicationLoadFailed ? 'alert' : 'status'}>{lang === 'es' ? publicationLoadFailed ? 'No se pudo cargar la revisión.' : 'Cargando revisión…' : publicationLoadFailed ? 'Could not load review.' : 'Loading review…'}</p>{publicationLoadFailed && <button onClick={() => setPublicationLoadAttempt((value) => value + 1)} type="button">{lang === 'es' ? 'Reintentar' : 'Retry'}</button>}<button onClick={() => setPublicationFor(null)} type="button">{lang === 'es' ? 'Cerrar revisión' : 'Close review'}</button></section>
          )}
          <Suspense fallback={<p role="status">Cargando historial…</p>}>
          {historyState.error && <div className="dv-validation-error" role="alert">{historyState.error}<button disabled={historyState.loading || historyState.pending.size > 0} onClick={() => historyState.retry?.()} type="button">Reintentar historial</button><button disabled={remoteState !== 'ready'} onClick={() => { void reloadRemoteProject(); }} type="button">Recargar desde el servicio</button></div>}
          {(view === 'canvas' || (view === 'history' && historical && historicalPresentation)) && (
            <>
            {view === 'history' && <HistoryPreviewHeader version={historical!.version_number} canRestore={canRevert && remoteState === 'ready' && historical!.version_number < (remoteHead?.version_number ?? 0)} onClose={() => { historyReturnFocus.current = historical!.version_number; setHistorySelection(null); }} onRestore={() => handleRollback(historical!.version_number)} />}
            <AuthoringCanvas
              canEdit={view === 'canvas' && canAuthor && !proposal}
              dataset={view === 'canvas' ? activeDataset : null}
              model={view === 'canvas' ? head.model : historical!.semantic}
              pageId={effectivePageId}
              onAdd={canAuthor ? handleAddVisual : () => setValidationError('No tienes permiso para crear o modificar este proyecto.')}
              onResize={handleUpdateVisual}
              onMove={handleUpdateVisual}
              onDeselect={() => setSelectedId(null)}
              onVisualContextMenu={(x, y, visualId) => { if (view === 'canvas') { setVisualMenu({ visualId, x, y }); } }}
              onZoomChange={changeZoom}
              viewportRef={canvasViewportRef}
              zoom={zoom}
              onSelect={(id) => { if (view === 'canvas') { setSelectedId(id); } }}
              presentation={view === 'canvas' ? preview.presentation : historicalPresentation!}
              proposalPreview={Boolean(proposal)}
              runtime={canvasRuntime}
              analyze={canvasAnalyze}
              selectedId={selectedId}
            />
            </>
          )}
          {view === 'changes' && (remoteMode && comparisonSelector && !comparison
            ? <p role="status">{historyState.error ? 'Comparación no disponible.' : 'Cargando comparación…'}</p>
            : <ChangesView currentDiff={currentDiff} canonicalChanges={canonicalChanges} />)}
          {view === 'history' && (!remoteMode || !historical) && <HistoryView canRevert={canRevert} document={doc} headNumber={head.number} onRollback={handleRollback}
            remote={remoteMode ? { state: historyState, published: remotePublished, ready: remoteState === 'ready', onMore: () => { void history?.more(); }, onRefresh: () => { void reloadRemoteProject(); }, onSelect: (row) => { setHistoricalPageId(null); setHistorySelection(row); void history?.inspect(row); } } : undefined} />}
          </Suspense>
        </div>

        <div
          className="dv-right-panes"
          style={{
            '--w-agent': `${paneWidths.agent}px`,
            '--w-data': `${paneWidths.data}px`,
            '--w-filters': `${paneWidths.filters}px`,
            '--w-visual': `${paneWidths.visual}px`,
          } as React.CSSProperties}
        >
          {!inspectorCollapsed && <div aria-hidden="true" className="dv-pane-resizer" onPointerDown={(event) => beginPaneResize(event, 'visual')} title="Arrastra para ajustar el ancho" />}
          {inspectorCollapsed ? (
            <div
              aria-label="Expandir visualizaciones"
              className="dv-side-strip"
              onClick={() => setInspectorCollapsed(false)}
              onKeyDown={(event) => { if (event.key === 'Enter' || event.key === ' ') {setInspectorCollapsed(false);} }}
              role="button"
              tabIndex={0}
            >
              <span aria-hidden="true" className="dv-side-strip-label">{t.visualizations}</span>
            </div>
          ) : (
            <InspectorPanel
              canvas={activePresentation.canvas}
              model={head.model}
              onAddFilter={(filter: Filter) => commit([addFilter(filter)], [], `Crear filtro ${filter.name}`)}
              onAddMetric={(metric: Metric) => commit([addMetric(metric)], [], `Crear métrica ${metric.name}`)}
              onAddVisual={canAuthor ? handleAddVisual : () => setValidationError('No tienes permiso para crear o modificar este proyecto.')}
              onApplyModelOperations={(ops: Operation[], message: string) => { commit(ops, [], message); }}
              onCollapse={() => setInspectorCollapsed(true)}
              onRemoveFilter={(name) => commit([removeFilter(name)], [], `Eliminar filtro ${name}`)}
              onRemoveMetric={(name) => commit([removeMetric(name)], [], `Eliminar métrica ${name}`)}
              onUpdateVisual={handleUpdateVisual}
              selected={selected}
            />
          )}

          {!filtersCollapsed && <div aria-hidden="true" className="dv-pane-resizer" onPointerDown={(event) => beginPaneResize(event, 'filters')} title="Arrastra para ajustar el ancho" />}
          {filtersCollapsed ? (
            <div
              aria-label="Expandir filtros"
              className="dv-side-strip"
              onClick={() => setFiltersCollapsed(false)}
              onKeyDown={(event) => { if (event.key === 'Enter' || event.key === ' ') {setFiltersCollapsed(false);} }}
              role="button"
              tabIndex={0}
            >
              <span aria-hidden="true" className="dv-side-strip-label">{t.filters}</span>
            </div>
          ) : (
            <section aria-label="Filtros" className="dv-right-pane dv-pane-filters">
              <div className="dv-pane-header dv-clickable-pane-header" onClick={() => setFiltersCollapsed(true)} title="Minimizar panel de filtros">
                <span className="dv-pane-title"><span aria-hidden="true" className="dv-pane-icon">▽</span><strong>{t.filters}</strong></span>
                <button aria-label="Minimizar filtros" className="dv-pane-collapse" onClick={(event) => { event.stopPropagation(); setFiltersCollapsed(true); }} title="Minimizar panel" type="button">»</button>
              </div>
              {FiltersView ? (
                <FiltersView
                  activePageId={effectivePageId}
                  canAuthor={canAuthor && !proposal}
                  draft={filterDraft}
                  model={head.model}
                  onAddFilter={(filter: Filter) => commit([addFilter(filter)], [], `Crear filtro ${filter.name}`)}
                  onDraftChange={setFilterDraft}
                  onRemoveFilter={(name) => commit([removeFilter(name)], [], `Eliminar filtro ${name}`)}
                  onUpdateFilter={(filter) => commit([updateFilter(filter)], [], `Actualizar filtro ${filter.name}`)}
                  selectedVisualId={selected?.id ?? null}
                />
              ) : filtersLoadFailed ? (
                <div className="dv-right-pane-body" role="alert">
                  <p>{lang === 'es' ? 'No se pudo cargar el panel de filtros.' : 'Could not load the filters panel.'}</p>
                  <button onClick={() => setFiltersLoadAttempt((value) => value + 1)} type="button">{lang === 'es' ? 'Reintentar' : 'Retry'}</button>
                </div>
              ) : (
                <p aria-busy="true" className="dv-right-pane-body" role="status">{lang === 'es' ? 'Cargando filtros…' : 'Loading filters…'}</p>
              )}
            </section>
          )}

          {!dataPaneCollapsed && <div aria-hidden="true" className="dv-pane-resizer" onPointerDown={(event) => beginPaneResize(event, 'data')} title="Arrastra para ajustar el ancho" />}
          {dataPaneCollapsed ? (
            <div
              aria-label="Expandir datos"
              className="dv-side-strip"
              onClick={() => setDataPaneCollapsed(false)}
              onKeyDown={(event) => { if (event.key === 'Enter' || event.key === ' ') {setDataPaneCollapsed(false);} }}
              role="button"
              tabIndex={0}
            >
              <span aria-hidden="true" className="dv-side-strip-label">{t.data}</span>
            </div>
          ) : (
            <section aria-label="Datos y campos" className="dv-right-pane dv-pane-data">
              <div className="dv-pane-header dv-clickable-pane-header" onClick={() => setDataPaneCollapsed(true)} title="Minimizar panel de datos">
                <span className="dv-pane-title"><span aria-hidden="true" className="dv-pane-icon">⛁</span><strong>{t.data}</strong></span>
                <button aria-label="Minimizar datos" className="dv-pane-collapse" onClick={(event) => { event.stopPropagation(); setDataPaneCollapsed(true); }} title="Minimizar panel" type="button">»</button>
              </div>
              <div className="dv-right-pane-body">
                <div className="dv-sidebar-section">
                  <label className="dv-csv-import">
                    <span>{importingCsv ? 'Importando…' : 'Importar CSV local'}</span>
                    <input
                      accept=".csv,text/csv"
                      aria-label="Importar archivo CSV local"
                      disabled={importingCsv || remoteMode}
                      onChange={(event) => {
                        void handleCsvImport(event.target.files?.[0]);
                        event.target.value = '';
                      }}
                      type="file"
                    />
                    <small>{remoteMode
                      ? 'Desactivado en modo Studio remoto: el modelo del servicio es la autoridad.'
                      : activeDataset
                        ? `${activeDataset.source_filename} · ${activeDataset.rows.length} filas`
                        : 'Máximo 2 MiB, 5.000 filas y 100 columnas. No se sube a un servidor.'}</small>
                  </label>
                  <div className="dv-data-search">
                    <input
                      aria-controls="dv-data-fields-tree dv-data-metrics-list"
                      aria-label="Buscar campos y métricas"
                      onChange={(event) => setDataSearch(event.target.value)}
                      onKeyDown={(event) => {
                        if (event.key === 'Escape') {
                          if (dataSearch) {
                            event.preventDefault();
                            setDataSearch('');
                            dataSearchRef.current?.focus();
                          } else {
                            dataSearchRef.current?.blur();
                          }
                        }
                      }}
                      placeholder="Buscar campos y métricas"
                      ref={dataSearchRef}
                      type="search"
                      value={dataSearch}
                    />
                    {dataSearch && <button aria-label="Limpiar búsqueda" onClick={() => { setDataSearch(''); dataSearchRef.current?.focus(); }} type="button">Limpiar</button>}
                  </div>
                  <div aria-atomic="true" aria-live="polite" className="dv-sr-only" role="status">
                    {dataSearch.trim() && (matchingFieldsCount > 0 || matchingMetricsCount > 0)
                      ? `${matchingFieldsCount} ${matchingFieldsCount === 1 ? 'campo' : 'campos'} y ${matchingMetricsCount} ${matchingMetricsCount === 1 ? 'métrica' : 'métricas'} encontrados.`
                      : ''}
                  </div>
                  <div id="dv-data-fields-tree">
                    {visibleData.entities.map((entity) => (
                      <details key={entity.name} open>
                        <summary>{entity.name}</summary>
                        <ul>{entity.fields.map((field) => {
                          const typeLabel = FIELD_TYPE_LABELS[field.data_type ?? 'unknown'] ?? FIELD_TYPE_LABELS.unknown;
                          const isNumeric = field.data_type === 'decimal' || field.data_type === 'integer';
                          const isTemporal = field.data_type === 'date' || field.data_type === 'datetime' || field.data_type === 'time';
                          return (
                            <li
                              aria-label={`${field.name} (${entity.name}, ${typeLabel})`}
                              key={field.name}
                              title={`${entity.name}.${field.name}`}
                            >
                              <span
                                aria-hidden="true"
                                className={`dv-field-type dv-field-type--${field.data_type}`}
                                title={typeLabel.charAt(0).toUpperCase() + typeLabel.slice(1)}
                              >
                                {isNumeric ? '#' : isTemporal ? '▊' : 'A'}
                              </span>
                              {field.name}
                            </li>
                          );
                        })}</ul>
                      </details>
                    ))}
                  </div>
                </div>
                <div className="dv-sidebar-section" hidden={visibleData.metrics.length === 0} id="dv-data-metrics-list">
                  <div className="dv-sidebar-heading"><h2>Métricas</h2><span>{visibleData.metrics.length}</span></div>
                  <ul className="dv-field-list">{visibleData.metrics.map((metric) => (
                    <li
                      aria-label={`${metric.name} (métrica)`}
                      key={metric.name}
                      title={`Métrica: ${metric.name}`}
                    >
                      <span aria-hidden="true" className="dv-field-type dv-field-type--metric" title="Métrica">ƒ</span>
                      {metric.name}
                    </li>
                  ))}</ul>
                </div>
                <p aria-live="polite" className="dv-data-search-empty">{visibleData.entities.length === 0 && visibleData.metrics.length === 0
                  ? 'No hay campos ni métricas que coincidan.' : ''}</p>
              </div>
            </section>
          )}

          {!agentCollapsed && <div aria-hidden="true" className="dv-pane-resizer" onPointerDown={(event) => beginPaneResize(event, 'agent')} title="Arrastra para ajustar el ancho" />}
          {agentCollapsed && (
            <div
              aria-label="Expandir asistente"
              className="dv-side-strip"
              onClick={() => setAgentCollapsed(false)}
              onKeyDown={(event) => { if (event.key === 'Enter' || event.key === ' ') {setAgentCollapsed(false);} }}
              role="button"
              tabIndex={0}
            >
              <span aria-hidden="true" className="dv-side-strip-label">{t.assistant}</span>
            </div>
          )}
          <div className={agentCollapsed ? 'dv-hidden-pane' : 'dv-agent-wrap'}>
            {AssistantPanel ? <AssistantPanel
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
                setAgentResponse('Solicitud cancelada. No se aplicó ningún cambio.');
              }}
              onCollapse={() => setAgentCollapsed(true)}
              onPlan={handlePlan}
              onReject={() => setProposal(null)}
              prefillPrompt={agentPrefill}
              previewError={preview.error}
              proposal={proposal}
              referencedVisual={activePresentation.visuals.find((item) => item.id === referencedVisualId) ?? null}
              response={agentResponse}
              title={assistantTitle ?? t.assistant}
            /> : !agentCollapsed && <section aria-label="Asistente de diseño" className="dv-right-pane dv-agent-pane">
              <div className="dv-pane-header">
                <strong>{assistantTitle ?? t.assistant}</strong>
                <button aria-label="Minimizar asistente" className="dv-pane-collapse" onClick={() => setAgentCollapsed(true)} type="button">»</button>
              </div>
              {assistantLoadFailed ? <div className="dv-right-pane-body" role="alert">
                <p>{lang === 'es' ? 'No se pudo cargar el asistente.' : 'Could not load the assistant.'}</p>
                <button onClick={() => setAssistantLoadAttempt((value) => value + 1)} type="button">{lang === 'es' ? 'Reintentar' : 'Retry'}</button>
              </div> : (
                <p aria-busy="true" className="dv-right-pane-body" role="status">{lang === 'es' ? 'Cargando asistente…' : 'Loading assistant…'}</p>
              )}
            </section>}
          </div>
        </div>
      </div>

      <div className="dv-pages-bar">
        <div className="dv-page-navigation">
          {(pageScroll.previous || pageScroll.next) && <button aria-controls="dv-page-tabs" aria-label="Mostrar páginas anteriores" className="dv-page-scroll" disabled={!pageScroll.previous} onClick={() => scrollPages(-1)} type="button"><svg aria-hidden="true" fill="none" height="12" stroke="currentColor" strokeWidth="1.8" viewBox="0 0 16 16" width="12"><path d="m10 3-5 5 5 5" /></svg></button>}
          <div aria-label="Páginas del dashboard" className="dv-page-tabs" id="dv-page-tabs" onScroll={updatePageScroll} ref={pageTabsRef} role="tablist">
          {currentPages.map((page) => (
            renamingPage?.id === page.page_id ? (
              <input
                aria-label="Nombre de la página"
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
                  if (event.key === 'Enter') {event.currentTarget.blur();}
                  if (event.key === 'Escape') {setRenamingPage(null);}
                }}
                type="text"
              />
            ) : (
              <button
                aria-selected={page.page_id === effectivePageId}
                className="dv-page-tab"
                id={`dv-page-tab-${page.page_id}`}
                key={page.page_id}
                onClick={() => { selectPage(page.page_id); setSelectedId(null); }}
                onContextMenu={(event) => { event.preventDefault(); if (view === 'canvas' && !importBusyRef.current) {setPageMenu({ pageId: page.page_id, x: event.clientX, y: event.clientY });} }}
                onDoubleClick={() => { if (view === 'canvas' && !importBusyRef.current) {setRenamingPage({ id: page.page_id, value: page.display_name || page.name });} }}
                onKeyDown={(event) => {
                  if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) {return;}
                  event.preventDefault();
                  const index = currentPages.findIndex((item) => item.page_id === page.page_id);
                  const next = currentPages[event.key === 'Home' ? 0 : event.key === 'End' ? currentPages.length - 1 : index + (event.key === 'ArrowRight' ? 1 : -1)];
                  if (!next) {return;}
                  selectPage(next.page_id);
                  setSelectedId(null);
                  document.getElementById(`dv-page-tab-${next.page_id}`)?.focus({ preventScroll: true });
                }}
                role="tab"
                tabIndex={page.page_id === effectivePageId ? 0 : -1}
                title="Doble clic para renombrar"
                type="button"
              >{page.display_name || page.name || page.page_id}</button>
            )
          ))}
          </div>
          {(pageScroll.previous || pageScroll.next) && <button aria-controls="dv-page-tabs" aria-label="Mostrar páginas siguientes" className="dv-page-scroll" disabled={!pageScroll.next} onClick={() => scrollPages(1)} type="button"><svg aria-hidden="true" fill="none" height="12" stroke="currentColor" strokeWidth="1.8" viewBox="0 0 16 16" width="12"><path d="m6 3 5 5-5 5" /></svg></button>}
        </div>
          <button aria-label="Agregar página" className="dv-page-add" disabled={remoteMode || !canAuthor || importingCsv || Boolean(proposal)} onClick={handleAddPage} title="Agregar página" type="button">＋</button>
          <span aria-hidden="true" className="dv-pages-bar-spacer" />
          <div className="dv-zoom-hud">
            <button aria-label={t.fit_zoom} className="dv-zoom-fit" onClick={fitToCanvas} title={t.fit_zoom} type="button">⤢</button>
            <button aria-label={t.zoom_out} className="dv-zoom-step" onClick={() => changeZoom(Math.max(30, zoom - 10))} type="button">−</button>
            <input aria-label={t.canvas_zoom} max="200" min="30" onChange={(event) => changeZoom(Number(event.target.value))} type="range" value={zoom} />
            <button aria-label={t.zoom_in} className="dv-zoom-step" onClick={() => changeZoom(Math.min(200, zoom + 10))} type="button">+</button>
            <span className="dv-zoom-value">{zoom}%</span>
          </div>
        </div>

        {pageMenu && (
          <div className="dv-context-menu" role="menu" ref={pageMenuRef} style={{ left: pageMenu.x, top: pageMenu.y }}>
            <button role="menuitem" disabled={importingCsv} onClick={() => { handleDuplicatePage(pageMenu.pageId); setPageMenu(null); }} type="button">Duplicar página</button>
            <button role="menuitem" disabled={importingCsv || head.presentation_ir.pages.length <= 1} onClick={() => { handleDeletePage(pageMenu.pageId); setPageMenu(null); }} type="button">Eliminar página</button>
          </div>
        )}

        {visualMenu && (
          <div className="dv-context-menu" role="menu" ref={visualMenuRef} style={{ left: visualMenu.x, top: visualMenu.y }}>
            <button role="menuitem" type="button" onClick={() => {
              const visual = activePresentation.visuals.find((item) => item.id === visualMenu.visualId);
              if (visual) {
                setSelectedId(visual.id);
                setReferencedVisualId(visual.id);
                setAgentPrefill(`Ayúdame a modificar el gráfico "${visual.title || visual.name}"`);
                setAgentCollapsed(false);
              }
              setVisualMenu(null);
            }}>Referenciar al chatbot</button>
            <button role="menuitem" disabled={!canAuthor || Boolean(proposal)} onClick={() => { const visual = activePresentation.visuals.find((item) => item.id === visualMenu.visualId); if (visual) {handleDuplicateVisual(visual);} setVisualMenu(null); }} type="button">Duplicar visual</button>
            <button role="menuitem" disabled={!canAuthor || Boolean(proposal)} onClick={() => { const visual = activePresentation.visuals.find((item) => item.id === visualMenu.visualId); if (visual) {handleRemoveForId(visual.id);} setVisualMenu(null); }} type="button">Eliminar visual</button>
          </div>
        )}

      <footer className="dv-studio-footer dv-sr-only">
        <span>{doc.doc_id}</span>
        <span>Head v{head.number} · {head.status}</span>
        <span>Versión publicada: {remoteMode && remotePublished !== null ? `v${remotePublished}` : published ? `v${published.number}` : 'ninguna'}</span>
        <span>{activePresentation.visuals.length} visuales · {head.model.metrics.length} métricas · {head.model.filters.length} filtros</span>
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
    message: 'Cargar visuales iniciales',
    presentation: createPresentation(visuals),
  });
}

function uniqueVisualId(visuals: VisualLayoutSpec[]): string {
  let index = visuals.length + 1;
  while (visuals.some((visual) => visual.id === `visual-${index}`)) {index += 1;}
  return `visual-${index}`;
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
    title: metric?.name.replaceAll('_', ' ') ?? dimension?.name.replaceAll('_', ' ') ?? 'Nuevo visual',
  };
}

function focusVisual(id: string): void {
  window.setTimeout(() => document.getElementById(`dv-visual-${id}`)?.focus(), 0);
}

export function viewerHref(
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
      query.set('endpoint', remote.endpoint);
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
  return `Agente: ${safe || 'propuesta aplicada'}`;
}

export default VisualAuthoringEditor;

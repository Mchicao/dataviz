import React, { useEffect, useLayoutEffect, useRef, useState } from 'react';
import './bookmarks.css';
import type { BookmarkSnapshot, BookmarkVisibility, MapViewState, ParameterStateMap } from './types';
import type { ActiveDrill, FilterCondition } from '../../interactions/types';
import { INTERACTION_IR_SCHEMA_VERSION } from '../../interactions/types';
import { tr } from '../../uiText';

export interface BookmarkCaptureExtras {
  analysis?: BookmarkSnapshot['analysis'];
  activeDrills?: Record<string, ActiveDrill>;
  mapViews?: Record<string, MapViewState>;
  slicerValues?: Record<string, string>;
  navigatorSelections?: Record<string, string>;
  navigatorMarkSelections?: Record<string, { fieldRef: string; value: string | number }>;
  scopeKey?: string;
}

export class BookmarkStore {
  private bookmarks = new Map<string, BookmarkSnapshot>();

  constructor(initialBookmarks: BookmarkSnapshot[] = []) {
    this.replaceAll(initialBookmarks);
  }

  public replaceAll(bookmarks: BookmarkSnapshot[] = []): void {
    this.bookmarks.clear();
    for (const bm of bookmarks) {
      this.bookmarks.set(bm.id, structuredClone(bm));
    }
  }

  public capture(
    name: string,
    targetPageId: string,
    activeFilters: Record<string, FilterCondition> = {},
    activeSelections: Record<string, unknown> = {},
    parameterStates: ParameterStateMap = {},
    description?: string,
    extras?: BookmarkCaptureExtras,
  ): BookmarkSnapshot {
    if (!name || !name.trim()) {
      throw new Error('Bookmark name cannot be empty');
    }
    const id = `bm_${Date.now()}_${Math.random().toString(36).slice(2, 7)}`;
    const snapshot: BookmarkSnapshot = {
      activeDrills: extras?.activeDrills ? structuredClone(extras.activeDrills) : {},
      activeFilters: structuredClone(activeFilters),
      activeSelections: structuredClone(activeSelections),
      analysis: structuredClone(extras?.analysis ?? {}),
      createdAt: new Date().toISOString(),
      description,
      id,
      ...(extras?.mapViews && Object.keys(extras.mapViews).length > 0
        ? { mapViews: structuredClone(extras.mapViews) }
        : {}),
      name: name.trim(),
      navigatorMarkSelections: extras?.navigatorMarkSelections
        ? structuredClone(extras.navigatorMarkSelections)
        : {},
      navigatorSelections: extras?.navigatorSelections
        ? { ...extras.navigatorSelections }
        : {},
      parameterStates: structuredClone(parameterStates),
      schemaVersion: INTERACTION_IR_SCHEMA_VERSION,
      ...(extras?.scopeKey ? { scopeKey: extras.scopeKey } : {}),
      slicerValues: extras?.slicerValues ? { ...extras.slicerValues } : {},
      targetPageId,
    };
    this.bookmarks.set(id, snapshot);
    return structuredClone(snapshot);
  }

  public get(id: string): BookmarkSnapshot | undefined {
    const found = this.bookmarks.get(id);
    return found ? structuredClone(found) : undefined;
  }

  public list(): BookmarkSnapshot[] {
    return [...this.bookmarks.values()].map((bm) => structuredClone(bm));
  }

  public remove(id: string): boolean {
    return this.bookmarks.delete(id);
  }

  public clear(): void {
    this.bookmarks.clear();
  }
}

export interface BookmarkManagerProps {
  authoredBookmarks?: readonly BookmarkSnapshot[];
  initialBookmarks?: BookmarkSnapshot[];
  activeBookmarkId?: string | null;
  scopeKey?: string;
  draftName?: string;
  remoteMode?: boolean;
  loading?: boolean;
  error?: string;
  pageTitle?: (pageId: string) => string;
  onRetryLoad?: () => void;
  onDraftNameChange?: (name: string) => void;
  currentAppState: {
    analysis?: BookmarkSnapshot['analysis'];
    currentPageId: string;
    activeFilters: Record<string, FilterCondition>;
    activeSelections: Record<string, unknown>;
    parameterStates: ParameterStateMap;
    activeDrills?: Record<string, ActiveDrill>;
    mapViews?: Record<string, MapViewState>;
    slicerValues?: Record<string, string>;
    navigatorSelections?: Record<string, string>;
    navigatorMarkSelections?: Record<string, { fieldRef: string; value: string | number }>;
  };
  onApplyBookmark: (snapshot: BookmarkSnapshot) => void;
  onCaptured?: (id: string) => void;
  onBookmarkListChange?: (bookmarks: BookmarkSnapshot[]) => void;
  onCreateBookmark?: (draft: BookmarkSnapshot) => Promise<BookmarkSnapshot>;
  onDeleteBookmark?: (id: string) => Promise<void>;
  onShareBookmark?: (
    id: string,
    visibility: BookmarkVisibility,
    sharedWith: readonly string[],
  ) => Promise<BookmarkSnapshot>;
}

function countFilters(bm: BookmarkSnapshot): number {
  return Object.keys(bm.activeFilters).length
    + Object.values(bm.activeSelections).filter((sel) => (
      sel && typeof sel === 'object' && 'selected_values' in sel
        ? Array.isArray((sel as { selected_values?: unknown[] }).selected_values)
          && ((sel as { selected_values: unknown[] }).selected_values.length > 0)
        : Boolean(sel)
    )).length;
}

function visibilitySummary(bm: BookmarkSnapshot): string {
  if (bm.authored) {return tr('Del informe', 'From the report');}
  if (bm.isOwner === false) {
    return bm.ownerPrincipalId ? tr(`Compartido por ${bm.ownerPrincipalId}`, `Shared by ${bm.ownerPrincipalId}`) : tr('Compartido', 'Shared');
  }
  if (bm.visibility === 'version') {return tr('Compartido con lectores', 'Shared with viewers');}
  if (bm.visibility === 'shared') {
    const count = bm.sharedWith?.length ?? 0;
    return tr(`Compartido (${count})`, `Shared (${count})`);
  }
  return tr('Privado', 'Private');
}

export const BookmarkManager: React.FC<BookmarkManagerProps> = ({
  authoredBookmarks = [],
  initialBookmarks = [],
  activeBookmarkId = null,
  scopeKey,
  draftName,
  remoteMode = false,
  loading = false,
  error = '',
  pageTitle,
  onRetryLoad,
  onDraftNameChange,
  currentAppState,
  onApplyBookmark,
  onCaptured,
  onBookmarkListChange,
  onCreateBookmark,
  onDeleteBookmark,
  onShareBookmark,
}) => {
  const [store] = useState(() => new BookmarkStore(initialBookmarks));
  const [bookmarks, setBookmarks] = useState<BookmarkSnapshot[]>(() => store.list());
  const [internalName, setInternalName] = useState(draftName ?? '');
  const [busy, setBusy] = useState(false);
  const [actionError, setActionError] = useState('');
  const [sharingId, setSharingId] = useState<string | null>(null);
  const shareButton = useRef<HTMLButtonElement>(null);
  const visibility = useRef<HTMLSelectElement>(null);
  useLayoutEffect(() => {
    if (sharingId && !busy) {visibility.current?.focus();}
    else if (!busy && shareButton.current) {
      shareButton.current.focus();
      shareButton.current = null;
    }
  }, [sharingId, busy]);
  const [shareVisibility, setShareVisibility] = useState<BookmarkVisibility>('private');
  const [shareRecipients, setShareRecipients] = useState('');
  const newBookmarkName = draftName ?? internalName;

  const updateName = (value: string) => {
    setInternalName(value);
    onDraftNameChange?.(value);
  };

  useEffect(() => {
    store.replaceAll(initialBookmarks);
    setBookmarks(store.list());
  }, [scopeKey, initialBookmarks, store]);

  const buildDraft = (): BookmarkSnapshot => ({
    activeDrills: currentAppState.activeDrills ? structuredClone(currentAppState.activeDrills) : {},
    activeFilters: structuredClone(currentAppState.activeFilters),
    activeSelections: structuredClone(currentAppState.activeSelections),
    analysis: structuredClone(currentAppState.analysis ?? {}),
    createdAt: new Date().toISOString(),
    id: `bm_${Date.now()}_${Math.random().toString(36).slice(2, 7)}`,
    ...(currentAppState.mapViews && Object.keys(currentAppState.mapViews).length > 0
      ? { mapViews: structuredClone(currentAppState.mapViews) }
      : {}),
    name: newBookmarkName.trim(),
    navigatorMarkSelections: currentAppState.navigatorMarkSelections
      ? structuredClone(currentAppState.navigatorMarkSelections)
      : {},
    navigatorSelections: currentAppState.navigatorSelections
      ? { ...currentAppState.navigatorSelections }
      : {},
    parameterStates: structuredClone(currentAppState.parameterStates),
    schemaVersion: INTERACTION_IR_SCHEMA_VERSION,
    ...(scopeKey ? { scopeKey } : {}),
    slicerValues: currentAppState.slicerValues ? { ...currentAppState.slicerValues } : {},
    targetPageId: currentAppState.currentPageId,
  });

  const handleCapture = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newBookmarkName.trim() || busy) {return;}
    setActionError('');

    if (remoteMode && onCreateBookmark) {
      setBusy(true);
      try {
        const created = await onCreateBookmark(buildDraft());
        updateName('');
        onCaptured?.(created.id);
        setBusy(false);
      } catch (error_: unknown) {
        setActionError(error_ instanceof Error ? error_.message : String(error_));
        setBusy(false);
      }
      return;
    }

    const snapshot = store.capture(
      newBookmarkName,
      currentAppState.currentPageId,
      currentAppState.activeFilters,
      currentAppState.activeSelections,
      currentAppState.parameterStates,
      undefined,
      {
        activeDrills: currentAppState.activeDrills,
        analysis: currentAppState.analysis,
        mapViews: currentAppState.mapViews,
        navigatorMarkSelections: currentAppState.navigatorMarkSelections,
        navigatorSelections: currentAppState.navigatorSelections,
        scopeKey,
        slicerValues: currentAppState.slicerValues,
      },
    );
    const updated = store.list();
    setBookmarks(updated);
    updateName('');
    onBookmarkListChange?.(updated);
    onCaptured?.(snapshot.id);
  };

  const handleRemove = async (id: string, e: React.MouseEvent) => {
    e.stopPropagation();
    if (busy) {return;}
    setActionError('');

    if (remoteMode && onDeleteBookmark) {
      setBusy(true);
      try {
        await onDeleteBookmark(id);
        if (sharingId === id) {setSharingId(null);}
        setBusy(false);
      } catch (error_: unknown) {
        setActionError(error_ instanceof Error ? error_.message : String(error_));
        setBusy(false);
      }
      return;
    }

    store.remove(id);
    const updated = store.list();
    setBookmarks(updated);
    onBookmarkListChange?.(updated);
  };

  const openShare = (bm: BookmarkSnapshot, e: React.MouseEvent<HTMLButtonElement>) => {
    shareButton.current = e.currentTarget;
    setActionError('');
    if (sharingId === bm.id) {
      setSharingId(null);
      return;
    }
    setSharingId(bm.id);
    setShareVisibility(bm.visibility ?? 'private');
    setShareRecipients((bm.sharedWith ?? []).join(', '));
  };

  const handleShareSubmit = async (id: string, e: React.FormEvent) => {
    e.preventDefault();
    e.stopPropagation();
    if (!onShareBookmark || busy) {return;}
    setActionError('');
    const recipients = shareVisibility === 'shared'
      ? shareRecipients.split(',').map((item) => item.trim()).filter(Boolean)
      : [];
    if (shareVisibility === 'shared' && recipients.length === 0) {
      setActionError(tr('Indica al menos un usuario autorizado para compartir.', 'Enter at least one authorized user to share with.'));
      return;
    }
    setBusy(true);
    try {
      await onShareBookmark(id, shareVisibility, recipients);
      setSharingId(null);
      setBusy(false);
    } catch (error_: unknown) {
      setActionError(error_ instanceof Error ? error_.message : String(error_));
      setBusy(false);
    }
  };

  const totalCount = bookmarks.length + authoredBookmarks.length;
  const personalBookmarks = bookmarks.filter((bm) => bm.isOwner !== false);
  const sharedBookmarks = bookmarks.filter((bm) => bm.isOwner === false);

  const renderItem = (bm: BookmarkSnapshot) => {
    const isActive = activeBookmarkId === bm.id;
    const filterCount = countFilters(bm);
    const canModify = !bm.authored && bm.isOwner !== false;
    const isSharing = sharingId === bm.id;

    return (
      <li key={bm.id} role="none">
        <div className="dataviz-bookmark-row">
          <div
            role="option"
            aria-selected={isActive}
            tabIndex={0}
            onClick={() => onApplyBookmark(bm)}
            onKeyDown={(event) => {
              if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault();
                onApplyBookmark(bm);
              } else if (['ArrowUp', 'ArrowDown', 'Home', 'End'].includes(event.key)) {
                event.preventDefault();
                const options = [...(event.currentTarget.closest('ul')?.querySelectorAll<HTMLElement>('[role="option"]') ?? [])];
                const index = options.indexOf(event.currentTarget);
                const next = event.key === 'Home' ? 0 : event.key === 'End' ? options.length - 1 : index + (event.key === 'ArrowDown' ? 1 : -1);
                options[next]?.focus();
              }
            }}
          >
            <strong>{bm.name}</strong>
            <small>
              {`${tr('Página', 'Page')}: ${pageTitle?.(bm.targetPageId) ?? bm.targetPageId} | ${tr('Filtros', 'Filters')}: ${filterCount}${remoteMode || bm.authored ? ` | ${visibilitySummary(bm)}` : ''}`}
            </small>
          </div>
          {canModify && (
            <div className="dataviz-bookmark-actions">
              {remoteMode && onShareBookmark && (
                <button
                  type="button"
                  className="dataviz-bookmark-share-btn"
                  aria-expanded={isSharing}
                  aria-haspopup="dialog"
                  aria-label={tr(`Compartir marcador ${bm.name}`, `Share bookmark ${bm.name}`)}
                  disabled={busy}
                  onClick={(e) => openShare(bm, e)}
                >
                  {tr('Compartir', 'Share')}
                </button>
              )}
              <button
                type="button"
                disabled={busy}
                onClick={(e) => { void handleRemove(bm.id, e); }}
                aria-label={tr(`Eliminar marcador ${bm.name}`, `Delete bookmark ${bm.name}`)}
              >
                {tr('Eliminar', 'Delete')}
              </button>
            </div>
          )}
        </div>
        {canModify && isSharing && (
          <form
            role="dialog"
            aria-label={tr(`Compartir ${bm.name}`, `Share ${bm.name}`)}
            className="dataviz-bookmark-share-form"
            onKeyDown={(event) => {
              if (event.key === 'Escape' && !event.nativeEvent.isComposing && !event.defaultPrevented) {
                event.stopPropagation();
                setSharingId(null);
              }
            }}
            onSubmit={(e) => { void handleShareSubmit(bm.id, e); }}
          >
            <label>
              {tr('Visibilidad', 'Visibility')}
              <select
                aria-label={tr('Visibilidad del marcador', 'Bookmark visibility')}
                ref={visibility}
                value={shareVisibility}
                onChange={(e) => setShareVisibility(e.target.value as BookmarkVisibility)}
              >
                <option value="private">{tr('Privado', 'Private')}</option>
                <option value="shared">{tr('Personas específicas', 'Specific people')}</option>
                <option value="version">{tr('Lectores de esta versión', 'Viewers of this version')}</option>
              </select>
            </label>
            {shareVisibility === 'shared' && (
              <label>
                {tr('Usuarios autorizados (IDs separados por coma)', 'Authorized users (comma-separated IDs)')}
                <input
                  type="text"
                  aria-label={tr('Usuarios autorizados', 'Authorized users')}
                  placeholder="user-2, analyst-3"
                  value={shareRecipients}
                  onChange={(e) => setShareRecipients(e.target.value)}
                />
              </label>
            )}
            <div className="dataviz-bookmark-share-controls">
              <button type="submit" disabled={busy}>
                {tr('Guardar uso compartido', 'Save sharing')}
              </button>
              <button type="button" onClick={() => setSharingId(null)}>
                {tr('Cancelar', 'Cancel')}
              </button>
            </div>
          </form>
        )}
      </li>
    );
  };

  return (
    <div
      className="dataviz-bookmark-manager"
      role="region"
      aria-label={tr('Marcadores del informe', 'Report Bookmark Manager')}
    >
      <h4>{tr(`Marcadores (${totalCount})`, `Bookmarks (${totalCount})`)}</h4>

      {error && (
        <div role="alert" className="dataviz-bookmark-error">
          <span>{error}</span>
          {onRetryLoad && (
            <button type="button" onClick={onRetryLoad}>
              {tr('Reintentar', 'Retry')}
            </button>
          )}
        </div>
      )}

      {actionError && (
        <div role="alert" className="dataviz-bookmark-error">
          <span>{actionError}</span>
        </div>
      )}

      <form onSubmit={(e) => { void handleCapture(e); }}>
        <input
          type="text"
          placeholder={tr('Nombre del marcador…', 'New bookmark name...')}
          value={newBookmarkName}
          disabled={busy}
          onChange={(e) => updateName(e.target.value)}
          aria-label={tr('Nombre del marcador nuevo', 'New bookmark name')}
        />
        <button type="submit" disabled={busy || !newBookmarkName.trim()}>
          {tr('Guardar vista', 'Capture')}
        </button>
      </form>

      {loading && <p role="status" aria-busy="true">{tr('Cargando marcadores…', 'Loading bookmarks…')}</p>}

      {!loading && totalCount === 0 ? (
        <p>{tr('Todavía no hay marcadores. Escribe un nombre y elige Guardar vista para conservar la vista actual.', 'No bookmarks saved yet. Enter a name and click Capture to save the current view.')}</p>
      ) : (
        <div className="dataviz-bookmark-sections">
          {authoredBookmarks.length > 0 && (
            <section aria-label={tr('Marcadores del autor', 'Authored Bookmarks')}>
              <h5>{tr('Del informe', 'From the report')}</h5>
              <ul role="listbox" aria-label={tr('Marcadores del autor', 'Authored Bookmarks')}>
                {authoredBookmarks.map(renderItem)}
              </ul>
            </section>
          )}

          {personalBookmarks.length > 0 && (
            <section aria-label={tr('Marcadores guardados', 'Saved Bookmarks')}>
              {(authoredBookmarks.length > 0 || sharedBookmarks.length > 0) && <h5>{tr('Personales', 'Personal')}</h5>}
              <ul role="listbox" aria-label={tr('Marcadores guardados', 'Saved Bookmarks')}>
                {personalBookmarks.map(renderItem)}
              </ul>
            </section>
          )}

          {sharedBookmarks.length > 0 && (
            <section aria-label={tr('Marcadores compartidos', 'Shared Bookmarks')}>
              <h5>{tr('Compartidos conmigo', 'Shared with me')}</h5>
              <ul role="listbox" aria-label={tr('Marcadores compartidos', 'Shared Bookmarks')}>
                {sharedBookmarks.map(renderItem)}
              </ul>
            </section>
          )}
        </div>
      )}
    </div>
  );
};

export default BookmarkManager;

import React, { useEffect, useState } from 'react';
import type { BookmarkSnapshot, BookmarkVisibility, MapViewState, ParameterStateMap } from './types';
import type { ActiveDrill, FilterCondition } from '../../interactions/types';
import { INTERACTION_IR_SCHEMA_VERSION } from '../../interactions/types';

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
  if (bm.authored) {return 'Del informe';}
  if (bm.isOwner === false) {
    return bm.ownerPrincipalId ? `Compartido por ${bm.ownerPrincipalId}` : 'Compartido';
  }
  if (bm.visibility === 'version') {return 'Compartido con lectores';}
  if (bm.visibility === 'shared') {
    const count = bm.sharedWith?.length ?? 0;
    return `Compartido (${count})`;
  }
  return 'Privado';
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

  const openShare = (bm: BookmarkSnapshot, e: React.MouseEvent) => {
    e.stopPropagation();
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
      setActionError('Indica al menos un usuario autorizado para compartir.');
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
      <li
        key={bm.id}
        role="option"
        aria-selected={isActive}
        tabIndex={0}
        onClick={() => onApplyBookmark(bm)}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            onApplyBookmark(bm);
          }
        }}
      >
        <div className="dataviz-bookmark-row">
          <div>
            <strong>{bm.name}</strong>
            <small>
              {`Page: ${bm.targetPageId} | Filters: ${filterCount}${remoteMode || bm.authored ? ` | ${visibilitySummary(bm)}` : ''}`}
            </small>
          </div>
          {canModify && (
            <div className="dataviz-bookmark-actions">
              {remoteMode && onShareBookmark && (
                <button
                  type="button"
                  className="dataviz-bookmark-share-btn"
                  aria-expanded={isSharing}
                  aria-label={`Share bookmark ${bm.name}`}
                  disabled={busy}
                  onClick={(e) => openShare(bm, e)}
                >
                  Compartir
                </button>
              )}
              <button
                type="button"
                disabled={busy}
                onClick={(e) => { void handleRemove(bm.id, e); }}
                aria-label={`Delete bookmark ${bm.name}`}
              >
                Delete
              </button>
            </div>
          )}
        </div>
        {canModify && isSharing && (
          <form
            className="dataviz-bookmark-share-form"
            onClick={(e) => e.stopPropagation()}
            onSubmit={(e) => { void handleShareSubmit(bm.id, e); }}
          >
            <label>
              Visibilidad
              <select
                aria-label="Visibilidad del marcador"
                value={shareVisibility}
                onChange={(e) => setShareVisibility(e.target.value as BookmarkVisibility)}
              >
                <option value="private">Privado</option>
                <option value="shared">Personas específicas</option>
                <option value="version">Lectores de esta versión</option>
              </select>
            </label>
            {shareVisibility === 'shared' && (
              <label>
                Usuarios autorizados (IDs separados por coma)
                <input
                  type="text"
                  aria-label="Usuarios autorizados"
                  placeholder="user-2, analyst-3"
                  value={shareRecipients}
                  onChange={(e) => setShareRecipients(e.target.value)}
                />
              </label>
            )}
            <div className="dataviz-bookmark-share-controls">
              <button type="submit" disabled={busy}>
                Guardar uso compartido
              </button>
              <button type="button" onClick={() => setSharingId(null)}>
                Cancelar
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
      aria-label="Report Bookmark Manager"
    >
      <h4>{`Bookmarks (${totalCount})`}</h4>

      {error && (
        <div role="alert" className="dataviz-bookmark-error">
          <span>{error}</span>
          {onRetryLoad && (
            <button type="button" onClick={onRetryLoad}>
              Reintentar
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
          placeholder="New bookmark name..."
          value={newBookmarkName}
          disabled={busy}
          onChange={(e) => updateName(e.target.value)}
          aria-label="New bookmark name"
        />
        <button type="submit" disabled={busy || !newBookmarkName.trim()}>
          Capture
        </button>
      </form>

      {loading && <p role="status" aria-busy="true">Cargando marcadores…</p>}

      {!loading && totalCount === 0 ? (
        <p>No bookmarks saved yet. Enter a name and click Capture to save the current view.</p>
      ) : (
        <div className="dataviz-bookmark-sections">
          {authoredBookmarks.length > 0 && (
            <section aria-label="Authored Bookmarks">
              <h5>Del informe</h5>
              <ul role="listbox" aria-label="Authored Bookmarks">
                {authoredBookmarks.map(renderItem)}
              </ul>
            </section>
          )}

          {personalBookmarks.length > 0 && (
            <section aria-label="Saved Bookmarks">
              {(authoredBookmarks.length > 0 || sharedBookmarks.length > 0) && <h5>Personales</h5>}
              <ul role="listbox" aria-label="Saved Bookmarks">
                {personalBookmarks.map(renderItem)}
              </ul>
            </section>
          )}

          {sharedBookmarks.length > 0 && (
            <section aria-label="Shared Bookmarks">
              <h5>Compartidos conmigo</h5>
              <ul role="listbox" aria-label="Shared Bookmarks">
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

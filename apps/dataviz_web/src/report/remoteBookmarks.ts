import type { Dispatch, SetStateAction } from 'react';
import type { BookmarkSnapshot, BookmarkVisibility } from '../visuals/advanced/types';
import { bookmarkFromRemote, bookmarkStateToRemotePayload } from './bookmarks';

type Client = typeof import('../runtime/client');

export interface RemoteBookmarkCallbacks {
  readonly getSaved?: () => readonly BookmarkSnapshot[];
  readonly onCreateReverted?: (tempId: string) => void;
  readonly onIdResolved?: (tempId: string, serverId: string) => void;
  readonly onRemoveReverted?: (bookmark: BookmarkSnapshot) => void;
  readonly onRemoved?: (bookmarkId: string) => void;
}

interface ShareState {
  readonly sharedWith: readonly string[];
  readonly updatedAt?: string;
  readonly visibility: BookmarkVisibility;
}

export function remoteBookmarkActions(
  { createRemoteBookmark, deleteRemoteBookmark, describeRuntimeError, listRemoteBookmarks, shareRemoteBookmark }: Client,
  options: Parameters<Client['createRemoteBookmark']>[0],
  scopeKey: string,
  setSaved: Dispatch<SetStateAction<BookmarkSnapshot[]>>,
  callbacks?: RemoteBookmarkCallbacks,
) {
  const aliases = new Map<string, string>();
  const reverseAliases = new Map<string, string>();
  const queues = new Map<string, { running: boolean; tasks: (() => Promise<void>)[] }>();
  const failedCreates = new Set<string>();
  const deletedKeys = new Set<string>();
  const shareSeq = new Map<string, number>();
  const confirmedShare = new Map<string, ShareState>();

  const queueKey = (id: string): string => reverseAliases.get(id) ?? id;
  const currentId = (key: string): string => aliases.get(key) ?? key;

  const drain = (key: string) => {
    const queue = queues.get(key);
    if (!queue || queue.running) {return;}
    const next = queue.tasks.shift();
    if (!next) {
      queues.delete(key);
      return;
    }
    queue.running = true;
    void next().finally(() => {
      queue.running = false;
      drain(key);
    });
  };

  const enqueue = <T,>(key: string, task: () => Promise<T>): Promise<T> => new Promise<T>((resolve, reject) => {
    let queue = queues.get(key);
    if (!queue) {
      queue = { running: false, tasks: [] };
      queues.set(key, queue);
    }
    queue.tasks.push(async () => {
      try {
        resolve(await task());
      } catch (error) {
        reject(error);
      }
    });
    drain(key);
  });

  return {
    create: (draft: BookmarkSnapshot): Promise<BookmarkSnapshot> => {
      const tempId = draft.id;
      const optimistic: BookmarkSnapshot = {
        ...draft,
        isOwner: true,
        sharedWith: draft.sharedWith ? [...draft.sharedWith] : [],
        visibility: draft.visibility ?? 'private',
      };
      confirmedShare.set(tempId, {
        sharedWith: optimistic.sharedWith ?? [],
        visibility: optimistic.visibility ?? 'private',
      });
      setSaved((current) => [optimistic, ...current.filter((item) => item.id !== tempId)]);

      return enqueue(tempId, async () => {
        try {
          const created = await createRemoteBookmark(options, {
            ...(draft.description ? { description: draft.description } : {}),
            name: draft.name,
            state: bookmarkStateToRemotePayload(draft),
            visibility: 'private',
          });
          const mapped = bookmarkFromRemote(created, scopeKey);
          aliases.set(tempId, mapped.id);
          reverseAliases.set(mapped.id, tempId);
          confirmedShare.set(tempId, {
            sharedWith: mapped.sharedWith ?? [],
            updatedAt: mapped.updatedAt,
            visibility: mapped.visibility ?? 'private',
          });
          if (!deletedKeys.has(tempId)) {
            setSaved((current) => current.map((item) => {
              if (item.id !== tempId) {return item;}
              return shareSeq.has(tempId)
                ? { ...mapped, sharedWith: item.sharedWith, visibility: item.visibility }
                : mapped;
            }));
            callbacks?.onIdResolved?.(tempId, mapped.id);
          }
          return mapped;
        } catch (error) {
          failedCreates.add(tempId);
          setSaved((current) => current.filter((item) => item.id !== tempId));
          callbacks?.onCreateReverted?.(tempId);
          throw error;
        }
      });
    },
    list: async (signal: AbortSignal): Promise<BookmarkSnapshot[]> => {
      try {
        return (await listRemoteBookmarks({ ...options, signal })).map((item) => bookmarkFromRemote(item, scopeKey));
      } catch (error) {
        throw new Error(describeRuntimeError(error), { cause: error });
      }
    },
    remove: (bookmarkId: string): Promise<void> => {
      const key = queueKey(bookmarkId);
      const idBefore = currentId(key);
      deletedKeys.add(key);
      const snapshotList = callbacks?.getSaved?.() ?? [];
      let removedIndex = snapshotList.findIndex((item) => item.id === bookmarkId || item.id === idBefore);
      let removed: BookmarkSnapshot | null = removedIndex === -1 ? null : snapshotList[removedIndex];
      setSaved((current) => {
        const index = current.findIndex((item) => item.id === bookmarkId || item.id === idBefore);
        if (index === -1) {return current;}
        if (!removed) {
          removed = current[index];
          removedIndex = index;
        }
        return [...current.slice(0, index), ...current.slice(index + 1)];
      });
      callbacks?.onRemoved?.(idBefore);

      return enqueue(key, async () => {
        if (failedCreates.has(key)) {
          deletedKeys.delete(key);
          return;
        }
        const serverId = currentId(key);
        try {
          await deleteRemoteBookmark(options, serverId);
        } catch (error) {
          deletedKeys.delete(key);
          if (removed) {
            const restored: BookmarkSnapshot = serverId === removed.id ? removed : { ...removed, id: serverId };
            setSaved((current) => {
              if (current.some((item) => item.id === restored.id)) {return current;}
              const copy = [...current];
              copy.splice(Math.min(Math.max(removedIndex, 0), copy.length), 0, restored);
              return copy;
            });
            callbacks?.onRemoveReverted?.(restored);
          }
          throw error;
        }
      });
    },
    share: (bookmarkId: string, visibility: BookmarkVisibility, sharedWith: readonly string[]): Promise<BookmarkSnapshot> => {
      const key = queueKey(bookmarkId);
      const idBefore = currentId(key);
      const seq = (shareSeq.get(key) ?? 0) + 1;
      shareSeq.set(key, seq);
      const existing = (callbacks?.getSaved?.() ?? []).find((item) => item.id === bookmarkId || item.id === idBefore);
      if (existing && !confirmedShare.has(key)) {
        confirmedShare.set(key, {
          sharedWith: [...(existing.sharedWith ?? [])],
          updatedAt: existing.updatedAt,
          visibility: existing.visibility ?? 'private',
        });
      }
      let optimisticSnapshot: BookmarkSnapshot | null = existing
        ? { ...existing, sharedWith: [...sharedWith], visibility }
        : null;
      setSaved((current) => current.map((item) => {
        if (item.id !== bookmarkId && item.id !== idBefore) {return item;}
        if (!confirmedShare.has(key)) {
          confirmedShare.set(key, {
            sharedWith: [...(item.sharedWith ?? [])],
            updatedAt: item.updatedAt,
            visibility: item.visibility ?? 'private',
          });
        }
        optimisticSnapshot = { ...item, sharedWith: [...sharedWith], visibility };
        return optimisticSnapshot;
      }));

      return enqueue(key, async () => {
        if (failedCreates.has(key)) {
          if (optimisticSnapshot) {return optimisticSnapshot;}
          throw new Error('Bookmark could not be saved.');
        }
        const serverId = currentId(key);
        try {
          const mapped = bookmarkFromRemote(
            await shareRemoteBookmark(options, serverId, {
              expected_updated_at: confirmedShare.get(key)?.updatedAt,
              shared_with: sharedWith,
              visibility,
            }),
            scopeKey,
          );
          confirmedShare.set(key, {
            sharedWith: mapped.sharedWith ?? [],
            updatedAt: mapped.updatedAt,
            visibility: mapped.visibility ?? 'private',
          });
          if (shareSeq.get(key) === seq && !deletedKeys.has(key)) {
            setSaved((current) => current.map((item) => (item.id === serverId || item.id === key ? mapped : item)));
          }
          return mapped;
        } catch (error) {
          if (shareSeq.get(key) === seq && !deletedKeys.has(key)) {
            const fallback = confirmedShare.get(key);
            if (fallback) {
              setSaved((current) => current.map((item) => (
                item.id === serverId || item.id === key
                  ? { ...item, ...fallback, sharedWith: [...fallback.sharedWith] }
                  : item
              )));
            }
          }
          throw error;
        }
      });
    },
  };
}

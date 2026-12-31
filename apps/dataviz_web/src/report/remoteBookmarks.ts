import type { Dispatch, SetStateAction } from 'react';
import type { BookmarkSnapshot, BookmarkVisibility } from '../visuals/advanced/types';
import { bookmarkFromRemote, bookmarkStateToRemotePayload } from './bookmarks';

type Client = typeof import('../runtime/client');

export function remoteBookmarkActions(
  { createRemoteBookmark, deleteRemoteBookmark, describeRuntimeError, listRemoteBookmarks, shareRemoteBookmark }: Client,
  options: Parameters<Client['createRemoteBookmark']>[0],
  scopeKey: string,
  setSaved: Dispatch<SetStateAction<BookmarkSnapshot[]>>,
) {
  return {
    create: async (draft: BookmarkSnapshot): Promise<BookmarkSnapshot> => {
      const created = await createRemoteBookmark(options, {
        ...(draft.description ? { description: draft.description } : {}),
        name: draft.name,
        state: bookmarkStateToRemotePayload(draft),
        visibility: 'private',
      });
      const mapped = bookmarkFromRemote(created, scopeKey);
      setSaved((current) => [mapped, ...current.filter((item) => item.id !== mapped.id)]);
      return mapped;
    },
    list: async (signal: AbortSignal): Promise<BookmarkSnapshot[]> => {
      try {
        return (await listRemoteBookmarks({ ...options, signal })).map((item) => bookmarkFromRemote(item, scopeKey));
      } catch (error) {
        throw new Error(describeRuntimeError(error), { cause: error });
      }
    },
    remove: async (bookmarkId: string): Promise<void> => {
      await deleteRemoteBookmark(options, bookmarkId);
      setSaved((current) => current.filter((item) => item.id !== bookmarkId));
    },
    share: async (bookmarkId: string, visibility: BookmarkVisibility, sharedWith: readonly string[], expectedUpdatedAt?: string): Promise<BookmarkSnapshot> => {
      const mapped = bookmarkFromRemote(await shareRemoteBookmark(options, bookmarkId, { expected_updated_at: expectedUpdatedAt, shared_with: sharedWith, visibility }), scopeKey);
      setSaved((current) => current.map((item) => (item.id === mapped.id ? mapped : item)));
      return mapped;
    },
  };
}

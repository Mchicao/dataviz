import type { Dispatch, SetStateAction } from 'react';
import type { BookmarkSnapshot, BookmarkVisibility } from '../visuals/advanced/types';

type Client = typeof import('../runtime/client');
type Codec = typeof import('./bookmarks');

export function remoteBookmarkActions(
  { createRemoteBookmark, deleteRemoteBookmark, shareRemoteBookmark }: Client,
  { bookmarkFromRemote, bookmarkStateToRemotePayload }: Codec,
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
    remove: async (bookmarkId: string): Promise<void> => {
      await deleteRemoteBookmark(options, bookmarkId);
      setSaved((current) => current.filter((item) => item.id !== bookmarkId));
    },
    share: async (bookmarkId: string, visibility: BookmarkVisibility, sharedWith: readonly string[]): Promise<BookmarkSnapshot> => {
      const mapped = bookmarkFromRemote(await shareRemoteBookmark(options, bookmarkId, { shared_with: sharedWith, visibility }), scopeKey);
      setSaved((current) => current.map((item) => (item.id === mapped.id ? mapped : item)));
      return mapped;
    },
  };
}

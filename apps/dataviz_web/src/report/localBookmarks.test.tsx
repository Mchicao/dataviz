import { afterEach, describe, expect, it, vi } from 'vitest';

import { lockDatabase } from '../../tests/fixtures/lockDatabase';
import { INTERACTION_IR_SCHEMA_VERSION } from '../interactions/types';
import {
  loadScopedBookmarks,
  loadScopedBookmarksResult,
  saveScopedBookmarks,
  saveScopedBookmarksLocked,
  saveScopedBookmarksResult,
} from './bookmarks';
import type { BookmarkSnapshot } from '../visuals/advanced/types';

afterEach(() => {
  window.localStorage.clear();
  vi.restoreAllMocks();
});

function bookmark(id: string, name: string): BookmarkSnapshot {
  return {
    activeDrills: {},
    activeFilters: {},
    activeSelections: {},
    createdAt: '2026-12-01T00:00:00Z',
    id,
    name,
    parameterStates: {},
    targetPageId: 'Overview',
  };
}

describe('local bookmark persistence regressions', () => {
  it('merges concurrent adds from another tab instead of overwriting the whole envelope', () => {
    const scope = 'dataviz.report.bookmarks.concurrent-scope';
    const b1 = bookmark('bm_1', 'Base');
    const b2 = bookmark('bm_2', 'Added in Tab B');
    const b3 = bookmark('bm_3', 'Added in Tab A');

    saveScopedBookmarks(scope, [b1]);
    const tabALoaded = loadScopedBookmarks(scope);
    expect(tabALoaded.map((b) => b.id)).toEqual(['bm_1']);

    const raw = JSON.parse(window.localStorage.getItem(scope)!) as {
      bookmarks: BookmarkSnapshot[];
      schemaVersion: string;
      scopeKey: string;
    };
    window.localStorage.setItem(scope, JSON.stringify({ ...raw, bookmarks: [...raw.bookmarks, b2] }));

    const result = saveScopedBookmarksResult(scope, [...tabALoaded, b3], window.localStorage, {
      previousBookmarks: tabALoaded,
    });
    expect(result.ok).toBe(true);
    if (result.ok) {
      expect(result.bookmarks.map((b) => b.id)).toEqual(['bm_1', 'bm_2', 'bm_3']);
    }
    expect(loadScopedBookmarks(scope).map((b) => b.id)).toEqual(['bm_1', 'bm_2', 'bm_3']);
  });

  it('preserves concurrent deletion from another tab while adding a local bookmark', () => {
    const scope = 'dataviz.report.bookmarks.concurrent-delete';
    const b1 = bookmark('bm_1', 'First');
    const b2 = bookmark('bm_2', 'Second');
    const b3 = bookmark('bm_3', 'Added in Tab A');

    saveScopedBookmarks(scope, [b1, b2]);
    const tabABase = loadScopedBookmarks(scope);
    const tabBBase = loadScopedBookmarks(scope);

    const tabBDelete = saveScopedBookmarksResult(scope, [b2], window.localStorage, {
      previousBookmarks: tabBBase,
    });
    expect(tabBDelete.ok).toBe(true);

    const tabAAdd = saveScopedBookmarksResult(scope, [...tabABase, b3], window.localStorage, {
      previousBookmarks: tabABase,
    });
    expect(tabAAdd.ok).toBe(true);
    expect(loadScopedBookmarks(scope).map((b) => b.id)).toEqual(['bm_2', 'bm_3']);
  });

  it('surfaces storage write errors instead of silently swallowing them', () => {
    const scope = 'dataviz.report.bookmarks.quota-scope';
    const failingStorage: Pick<Storage, 'getItem' | 'setItem'> = {
      getItem: () => null,
      setItem: () => {
        throw new DOMException('QuotaExceededError', 'QuotaExceededError');
      },
    };

    const result = saveScopedBookmarksResult(scope, [bookmark('bm_1', 'View')], failingStorage);
    expect(result).toMatchObject({ kind: 'storage', ok: false });
    expect(() => saveScopedBookmarks(scope, [bookmark('bm_1', 'View')], failingStorage)).toThrow(/QuotaExceededError/);
  });

  it('reports corrupt bookmark storage, attempts backup, and refuses silent overwrite', () => {
    const scope = 'dataviz.report.bookmarks.corrupt-scope';
    window.localStorage.setItem(scope, '{corrupt');

    const loaded = loadScopedBookmarksResult(scope);
    expect(loaded).toMatchObject({ backupSaved: true, kind: 'corrupt', status: 'error' });
    expect(window.localStorage.getItem(`${scope}.corrupt`)).toBe('{corrupt');

    const saveAttempt = saveScopedBookmarksResult(scope, [bookmark('bm_1', 'New')]);
    expect(saveAttempt).toMatchObject({ kind: 'corrupt', ok: false });
    expect(window.localStorage.getItem(scope)).toBe('{corrupt');
  });

  it('keeps legacy bookmark envelopes without revision or deletedIds readable', () => {
    const scope = 'dataviz.report.bookmarks.legacy-scope';
    const legacy = {
      bookmarks: [bookmark('bm_legacy', 'Legacy View')],
      schemaVersion: INTERACTION_IR_SCHEMA_VERSION,
      scopeKey: scope,
    };
    window.localStorage.setItem(scope, JSON.stringify(legacy));

    expect(loadScopedBookmarks(scope).map((b) => b.id)).toEqual(['bm_legacy']);
    const loaded = loadScopedBookmarksResult(scope);
    expect(loaded).toMatchObject({ revision: 0, status: 'ok' });
  });

  it('serializes bookmark writes with navigator.locks and skips stale queued writes', async () => {
    const scope = 'dataviz.report.bookmarks.locked-scope';
    const queue: { name: string; run: () => void }[] = [];
    const requestMock = vi.fn((name: string, callback: () => unknown) => new Promise((resolve, reject) => {
      queue.push({
        name,
        run: () => {
          try {
            resolve(callback());
          } catch (error: unknown) {
            reject(error);
          }
        },
      });
    }));
    const originalLocks = navigator.locks;
    Object.defineProperty(navigator, 'locks', {
      configurable: true,
      value: { request: requestMock },
    });

    try {
      const b1 = bookmark('bm_1', 'Base');
      const b2 = bookmark('bm_2', 'Second');
      const b3 = bookmark('bm_3', 'Third');
      saveScopedBookmarks(scope, [b1]);

      let seq = 0;
      const completed: string[][] = [];
      const firstSeq = ++seq;
      saveScopedBookmarksLocked(scope, [b1, b2], {
        isStale: () => seq !== firstSeq,
        onComplete: (result) => {
          if (result.ok) {completed.push(result.bookmarks.map((item) => item.id));}
        },
        previousBookmarks: [b1],
      });

      const secondSeq = ++seq;
      saveScopedBookmarksLocked(scope, [b1, b2, b3], {
        isStale: () => seq !== secondSeq,
        onComplete: (result) => {
          if (result.ok) {completed.push(result.bookmarks.map((item) => item.id));}
        },
        previousBookmarks: [b1],
      });

      expect(queue).toHaveLength(2);
      expect(queue.every((entry) => entry.name === `dataviz.local.bookmarks:${scope}`)).toBe(true);

      queue.shift()!.run();
      await Promise.resolve();
      await Promise.resolve();
      expect(completed).toEqual([]);

      queue.shift()!.run();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      expect(completed).toEqual([['bm_1', 'bm_2', 'bm_3']]);
      expect(loadScopedBookmarks(scope).map((item) => item.id)).toEqual(['bm_1', 'bm_2', 'bm_3']);
    } finally {
      Object.defineProperty(navigator, 'locks', { configurable: true, value: originalLocks });
    }
  });

  it('falls back cleanly when navigator.locks rejects with SecurityError for bookmarks', async () => {
    const scope = 'dataviz.report.bookmarks.restricted-locks';
    vi.stubGlobal('indexedDB', lockDatabase());
    const originalLocks = navigator.locks;
    Object.defineProperty(navigator, 'locks', {
      configurable: true,
      value: {
        request: () => Promise.reject(new DOMException('Locks unavailable', 'SecurityError')),
      },
    });

    try {
      const done = new Promise<boolean>((resolve) => {
        saveScopedBookmarksLocked(scope, [bookmark('bm_1', 'Fallback')], {
          onComplete: (result) => resolve(result.ok),
        });
      });
      await expect(done).resolves.toBe(true);
      expect(loadScopedBookmarks(scope).map((item) => item.id)).toEqual(['bm_1']);
    } finally {
      vi.unstubAllGlobals();
      Object.defineProperty(navigator, 'locks', { configurable: true, value: originalLocks });
    }
  });
});

import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { lockDatabase } from '../../tests/fixtures/lockDatabase';
import { parseLocalCsv } from './csv';
import { loadLocalDataset } from './datasetStorage';
import { readDraft, readDraftResult } from './draftReader';
import LocalProject from './LocalProject';
import { createAuthoringDocument } from './seed';
import { loadDraft, loadLocalProject, saveDraft, saveLocalProject } from './storage';
import { getHeadVersion } from './versioning';
import { VisualAuthoringEditor } from './VisualAuthoringEditor';

beforeEach(() => {
  window.localStorage.setItem('dataviz-demo-lang', 'es');
});

afterEach(() => {
  cleanup();
  window.localStorage.clear();
  vi.restoreAllMocks();
});

function csvFile(text: string, name = 'ventas.csv'): File {
  const file = new File([text], name, { type: 'text/csv' });
  Object.defineProperty(file, 'text', { configurable: true, value: async () => text });
  return file;
}

describe('local editor persistence regressions', () => {
  it('distinguishes empty, storage read error, corrupt with backup, and corrupt when backup fails', () => {
    const key = 'reader-states';
    expect(readDraftResult(window.localStorage, key)).toEqual({ status: 'empty', token: { kind: 'empty' } });

    const blockedStorage = {
      getItem: () => { throw new DOMException('SecurityError', 'SecurityError'); },
      setItem: () => {},
    } as unknown as Storage;
    const blocked = readDraftResult(blockedStorage, key);
    expect(blocked).toMatchObject({ backupSaved: false, kind: 'storage', status: 'error' });
    expect(readDraft(blockedStorage, key)).toBeNull();

    window.localStorage.setItem(key, '{bad-json');
    const corruptWithBackup = readDraftResult(window.localStorage, key);
    expect(corruptWithBackup).toMatchObject({ backupSaved: true, kind: 'corrupt', status: 'error' });
    expect(window.localStorage.getItem(`${key}.corrupt`)).toBe('{bad-json');
    expect(window.localStorage.getItem(key)).toBe('{bad-json');

    const quotaBackupStorage = {
      getItem: () => '{bad-json-2',
      setItem: () => { throw new DOMException('QuotaExceededError', 'QuotaExceededError'); },
    } as unknown as Storage;
    const corruptWithoutBackup = readDraftResult(quotaBackupStorage, key);
    expect(corruptWithoutBackup).toMatchObject({ backupSaved: false, kind: 'corrupt', status: 'error' });
    expect(corruptWithoutBackup.status === 'error' ? corruptWithoutBackup.backupError : '').toContain('QuotaExceededError');
    expect(readDraft(quotaBackupStorage, key)).toBeNull();
  });

  it('does not auto-save the seed draft on mount when storage is empty', () => {
    const key = 'empty-mount';
    render(<LocalProject storageKey={key} />);
    expect(window.localStorage.getItem(key)).toBeNull();
  });

  it('preserves a corrupt draft on mount even when .corrupt backup fails, blocks silent overwrite, and allows explicit overwrite', () => {
    const key = 'corrupt-mount';
    window.localStorage.setItem(key, '{broken-json');
    const originalSetItem = Storage.prototype.setItem;
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(function mockSetItem(this: Storage, k: string, v: string) {
      if (k === `${key}.corrupt`) {
        throw new DOMException('QuotaExceededError', 'QuotaExceededError');
      }
      return originalSetItem.call(this, k, v);
    });

    render(<LocalProject storageKey={key} />);

    expect(window.localStorage.getItem(key)).toBe('{broken-json');
    expect(screen.getByRole('alert').textContent).toContain('.corrupt');
    expect(screen.getAllByRole('status').some((node) => node.textContent?.includes('Sin guardar'))).toBe(true);

    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    expect(window.localStorage.getItem(key)).toBe('{broken-json');

    fireEvent.click(screen.getByRole('button', { name: 'Sobrescribir borrador guardado' }));
    const saved = loadDraft(window.localStorage, key);
    expect(saved).not.toBeNull();
    expect(getHeadVersion(saved!).presentation.visuals).toHaveLength(1);
  });

  it('keeps a damaged bundled dataset intact when the user edits a readable document', () => {
    const key = 'damaged-data';
    const saved = saveLocalProject(localStorage, key, { document: createAuthoringDocument(), dataset: null });
    expect(saved.ok).toBe(true);
    const stored = JSON.parse(localStorage.getItem(key)!);
    stored.__local_envelope.dataset = { damaged: true };
    const raw = JSON.stringify(stored);
    localStorage.setItem(key, raw);
    render(<LocalProject storageKey={key} />);
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    expect(localStorage.getItem(key)).toBe(raw);
    expect(screen.getByRole('button', { name: 'Sobrescribir borrador guardado' })).toBeTruthy();
  });

  it('prevents a stale tab from silently overwriting a newer draft and supports reloading the newer draft', () => {
    const key = 'multi-tab-draft';
    const initial = createAuthoringDocument();
    saveDraft(window.localStorage, key, initial);

    const tabA = render(<LocalProject storageKey={key} />);
    const tabB = render(<LocalProject storageKey={key} />);

    const kpiButtons = screen.getAllByRole('button', { name: 'KPI' });
    fireEvent.click(kpiButtons[1]);
    const savedByB = loadDraft(window.localStorage, key)!;
    expect(getHeadVersion(savedByB).number).toBe(2);

    const barButtons = screen.getAllByRole('button', { name: 'Barras' });
    fireEvent.click(barButtons[0]);

    const afterStaleAttempt = loadDraft(window.localStorage, key)!;
    expect(getHeadVersion(afterStaleAttempt).presentation.visuals[0]?.kind).toBe('card');
    expect(screen.getAllByRole('alert').some((el) => /otra pestaña/i.test(el.textContent ?? ''))).toBe(true);

    fireEvent.click(screen.getByRole('button', { name: 'Recargar borrador' }));
    expect(screen.queryByRole('button', { name: 'Recargar borrador' })).toBeNull();

    tabA.unmount();
    tabB.unmount();
  });

  it('flags a cross-tab StorageEvent conflict when another tab updates the same storage key', () => {
    const key = 'storage-event-tab';
    const doc = createAuthoringDocument();
    const first = saveLocalProject(window.localStorage, key, { dataset: null, document: doc });
    expect(first.ok).toBe(true);

    render(<LocalProject storageKey={key} />);
    const second = saveLocalProject(window.localStorage, key, { dataset: null, document: doc }, { force: true });
    expect(second.ok).toBe(true);

    fireEvent(window, new StorageEvent('storage', {
      key,
      newValue: window.localStorage.getItem(key),
      storageArea: window.localStorage,
    }));

    expect(screen.getByRole('alert').textContent).toMatch(/otra pestaña/i);
  });

  it('saves document and dataset atomically in one storage write without partial writes on quota failure', async () => {
    const key = 'atomic-doc-dataset';
    const setItemSpy = vi.spyOn(Storage.prototype, 'setItem');
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey={key} />);
    setItemSpy.mockClear();

    fireEvent.change(screen.getByLabelText('Importar archivo CSV local'), {
      target: { files: [csvFile('Region,Amount\nNorth,10\nSouth,25')] },
    });

    await screen.findByText('ventas.csv · 2 filas');
    await waitFor(() => expect(loadLocalDataset(window.localStorage, `${key}.dataset`)?.source_filename).toBe('ventas.csv'));

    const projectWrites = setItemSpy.mock.calls.filter(([k]) => k === key || k === `${key}.dataset`);
    expect(projectWrites).toHaveLength(1);
    expect(projectWrites[0][0]).toBe(key);
    expect(readDraft(window.localStorage, key)).not.toBeNull();

    const snapshotBeforeFailure = window.localStorage.getItem(key);
    setItemSpy.mockImplementation(() => {
      throw new DOMException('QuotaExceededError', 'QuotaExceededError');
    });

    fireEvent.change(screen.getByLabelText('Importar archivo CSV local'), {
      target: { files: [csvFile('Region,Amount\nEast,99', 'nuevo.csv')] },
    });

    await screen.findByText('nuevo.csv · 1 filas');
    await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('QuotaExceededError'));
    expect(window.localStorage.getItem(key)).toBe(snapshotBeforeFailure);
    expect(loadLocalDataset(window.localStorage, `${key}.dataset`)?.source_filename).toBe('ventas.csv');
    const loaded = loadLocalProject(window.localStorage, key);
    expect(loaded.status).toBe('ok');
    if (loaded.status === 'ok') {
      expect(loaded.dataset?.source_filename).toBe('ventas.csv');
    }
  });

  it('keeps legacy separate draft and dataset readable', () => {
    const key = 'legacy-compat';
    const doc = createAuthoringDocument();
    const dataset = parseLocalCsv('A,B\nx,1', 'legacy.csv');
    window.localStorage.setItem(key, JSON.stringify(doc));
    window.localStorage.setItem(`${key}.dataset`, JSON.stringify(dataset));

    const restored = readDraft(window.localStorage, key);
    expect(restored !== null && restored !== 'legacy' ? restored.doc_id : null).toBe(doc.doc_id);
    expect(loadLocalDataset(window.localStorage, `${key}.dataset`)?.source_filename).toBe('legacy.csv');
    const loaded = loadLocalProject(window.localStorage, key);
    expect(loaded.status).toBe('ok');
    if (loaded.status === 'ok') {
      expect(loaded.dataset?.source_filename).toBe('legacy.csv');
    }
  });

  it('serializes simultaneous editor autosaves with navigator.locks and skips stale queued writes', async () => {
    const key = 'locked-editor-draft';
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
      const setItemSpy = vi.spyOn(Storage.prototype, 'setItem');
      render(<LocalProject storageKey={key} />);
      setItemSpy.mockClear();

      fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
      fireEvent.click(screen.getByRole('button', { name: 'Barras' }));

      expect(queue).toHaveLength(2);
      expect(queue.every((entry) => entry.name === `dataviz.local.draft:${key}`)).toBe(true);

      queue.shift()!.run();
      await Promise.resolve();
      await Promise.resolve();
      expect(setItemSpy).not.toHaveBeenCalled();

      queue.shift()!.run();
      await waitFor(() => expect(loadDraft(window.localStorage, key)).not.toBeNull());
      const draftWrites = setItemSpy.mock.calls.filter(([k]) => k === key);
      expect(draftWrites).toHaveLength(1);
      expect(getHeadVersion(loadDraft(window.localStorage, key)!).presentation.visuals).toHaveLength(2);
    } finally {
      Object.defineProperty(navigator, 'locks', { configurable: true, value: originalLocks });
    }
  });

  it('falls back cleanly when navigator.locks rejects with SecurityError in restricted environments', async () => {
    const key = 'restricted-locks-draft';
    vi.stubGlobal('indexedDB', lockDatabase());
    const originalLocks = navigator.locks;
    Object.defineProperty(navigator, 'locks', {
      configurable: true,
      value: {
        request: () => Promise.reject(new DOMException('Locks unavailable', 'SecurityError')),
      },
    });

    try {
      render(<LocalProject storageKey={key} />);
      fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
      await waitFor(() => expect(loadDraft(window.localStorage, key)).not.toBeNull());
      expect(getHeadVersion(loadDraft(window.localStorage, key)!).presentation.visuals).toHaveLength(1);
    } finally {
      vi.unstubAllGlobals();
      Object.defineProperty(navigator, 'locks', { configurable: true, value: originalLocks });
    }
  });
});

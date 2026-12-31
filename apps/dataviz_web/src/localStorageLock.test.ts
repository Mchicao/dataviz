import { afterEach, describe, expect, it, vi } from 'vitest';

import { withLocalStorageLock } from './localStorageLock';

const originalLocks = navigator.locks;
const originalIndexedDb = globalThis.indexedDB;

afterEach(() => {
  Object.defineProperty(navigator, 'locks', {
    configurable: true,
    value: originalLocks,
  });
  Object.defineProperty(globalThis, 'indexedDB', {
    configurable: true,
    value: originalIndexedDb,
    writable: true,
  });
  window.localStorage.clear();
  vi.restoreAllMocks();
});

function setLocks(value: LockManager | undefined): void {
  Object.defineProperty(navigator, 'locks', {
    configurable: true,
    value,
  });
}

function setIndexedDb(value: IDBFactory | undefined): void {
  Object.defineProperty(globalThis, 'indexedDB', {
    configurable: true,
    value,
    writable: true,
  });
}

class FakeEventTarget extends EventTarget {
  error: DOMException | null = null;
  result: unknown = null;
}

describe('withLocalStorageLock', () => {
  it('uses navigator.locks without IndexedDB and reports operation results', async () => {
    setIndexedDb(undefined);
    const requestSpy = vi.spyOn(navigator.locks, 'request');
    const done = new Promise<string>((resolve, reject) => {
      withLocalStorageLock('primary-lock', () => 'from-web-locks', resolve, reject);
    });

    await expect(done).resolves.toBe('from-web-locks');
    expect(requestSpy).toHaveBeenCalledOnce();
    expect(requestSpy.mock.calls[0][0]).toBe('primary-lock');
  });

  it('does not fall back when navigator.locks fails because operation threw', async () => {
    setLocks({
      request: async (_name: string, run: () => unknown) => {
        await Promise.resolve();
        return run();
      },
    } as unknown as LockManager);

    setIndexedDb(undefined);
    const operation = vi.fn(() => {
      throw new Error('operation-failed');
    });
    const onComplete = vi.fn();
    const error = await new Promise<unknown>((resolve) => {
      withLocalStorageLock('locks-op-error', operation, onComplete, resolve);
    });

    expect(operation).toHaveBeenCalledOnce();
    expect(onComplete).not.toHaveBeenCalled();
    expect(error).toBeInstanceOf(Error);
    expect((error as Error).message).toBe('operation-failed');
  });

  it('serializes overlapping calls through the same store regardless of Web Locks access', async () => {

    const order: string[] = [];
    const pendingTxs: (() => void)[] = [];
    let txActive = false;

    const drain = () => {
      if (txActive) {return;}
      const next = pendingTxs.shift();
      if (!next) {return;}
      txActive = true;
      next();
    };

    const stores = new Set<string>();
    const dbTarget = new FakeEventTarget();
    const fakeDb = Object.assign(dbTarget, {
      close: vi.fn(),
      createObjectStore: (name: string) => {
        stores.add(name);
        return {};
      },
      objectStoreNames: { contains: (name: string) => stores.has(name) },
      transaction: (storeName: string, mode: string) => {
        expect(storeName).toBe('locks');
        expect(mode).toBe('readwrite');
        const txTarget = new FakeEventTarget();
        let putReq: FakeEventTarget | null = null;
        const tx = Object.assign(txTarget, {
          abort: vi.fn(),
          objectStore: () => ({
            put: () => {
              putReq = new FakeEventTarget();
              return putReq;
            },
          }),
        });
        pendingTxs.push(() => {
          queueMicrotask(() => {
            order.push('tx-start');
            putReq?.dispatchEvent(new Event('success'));
            tx.dispatchEvent(new Event('complete'));
            order.push('tx-end');
            txActive = false;
            drain();
          });
        });
        drain();
        return tx;
      },
    });

    setIndexedDb({
      open: () => {
        const req = new FakeEventTarget();
        req.result = fakeDb;
        queueMicrotask(() => {
          req.dispatchEvent(new Event('upgradeneeded'));
          req.dispatchEvent(new Event('success'));
        });
        return req;
      },
    } as unknown as IDBFactory);

    const first = new Promise<string>((resolve, reject) => {
      withLocalStorageLock(
        'idb-serialized',
        () => {
          order.push('op-1');
          return 'first';
        },
        (value) => {
          order.push('complete-1');
          resolve(value);
        },
        reject,
      );
    });

    setLocks(undefined);
    const second = new Promise<string>((resolve, reject) => {
      withLocalStorageLock(
        'idb-serialized',
        () => {
          order.push('op-2');
          return 'second';
        },
        (value) => {
          order.push('complete-2');
          resolve(value);
        },
        reject,
      );
    });

    await expect(Promise.all([first, second])).resolves.toEqual(['first', 'second']);
    expect(order).toEqual(['tx-start', 'op-1', 'complete-1', 'tx-end', 'tx-start', 'op-2', 'complete-2', 'tx-end']);
  });

  it('does not switch to a different lock when a Web Locks request is rejected', async () => {
    setLocks({
      request: () => Promise.reject(new DOMException('Locks unavailable', 'SecurityError')),
    } as unknown as LockManager);

    setIndexedDb(undefined);
    const write = vi.fn(() => 'unsafe');
    const done = new Promise<string>((resolve, reject) => {
      withLocalStorageLock('locks-rejected-fallback', write, resolve, reject);
    });

    await expect(done).rejects.toThrow('Locks unavailable');
    expect(write).not.toHaveBeenCalled();
  });

  it('aborts the IndexedDB transaction and reports error via onError when operation throws', async () => {
    setLocks(undefined);

    const abortSpy = vi.fn();
    const stores = new Set<string>(['locks']);
    const fakeDb = Object.assign(new FakeEventTarget(), {
      close: vi.fn(),
      createObjectStore: vi.fn(),
      objectStoreNames: { contains: (name: string) => stores.has(name) },
      transaction: () => {
        let aborted = false;
        let putReq: FakeEventTarget | null = null;
        const tx = Object.assign(new FakeEventTarget(), {
          abort: () => {
            aborted = true;
            abortSpy();
          },
          objectStore: () => ({
            put: () => {
              putReq = new FakeEventTarget();
              return putReq;
            },
          }),
        });
        queueMicrotask(() => {
          putReq?.dispatchEvent(new Event('success'));
          tx.dispatchEvent(new Event(aborted ? 'abort' : 'complete'));
        });
        return tx;
      },
    });

    setIndexedDb({
      open: () => {
        const req = new FakeEventTarget();
        req.result = fakeDb;
        queueMicrotask(() => req.dispatchEvent(new Event('success')));
        return req;
      },
    } as unknown as IDBFactory);

    const onComplete = vi.fn();
    const error = await new Promise<unknown>((resolve) => {
      withLocalStorageLock(
        'idb-op-throws',
        () => {
          throw new Error('sync-failure');
        },
        onComplete,
        resolve,
      );
    });

    expect(abortSpy).toHaveBeenCalledOnce();
    expect(onComplete).not.toHaveBeenCalled();
    expect(error).toBeInstanceOf(Error);
    expect((error as Error).message).toBe('sync-failure');
  });

  it('fails closed without running operation when both Web Locks and IndexedDB are unavailable', () => {
    setLocks(undefined);
    setIndexedDb(undefined);

    const operation = vi.fn(() => 'must-not-run');
    const onComplete = vi.fn();
    const onError = vi.fn();

    withLocalStorageLock('no-primitives', operation, onComplete, onError);

    expect(operation).not.toHaveBeenCalled();
    expect(onComplete).not.toHaveBeenCalled();
    expect(onError).toHaveBeenCalledOnce();
    expect(onError.mock.calls[0][0]).toBeInstanceOf(Error);
    expect((onError.mock.calls[0][0] as Error).message).toContain('no-primitives');
  });

  it('reports a blocked storage getter without starting a write', () => {
    setLocks(undefined);
    const denied = new DOMException('Storage denied', 'SecurityError');
    Object.defineProperty(globalThis, 'indexedDB', {
      configurable: true,
      get() { throw denied; },
    });
    const write = vi.fn();
    const fail = vi.fn();
    withLocalStorageLock('blocked-access', write, undefined, fail);
    expect(write).not.toHaveBeenCalled();
    expect(fail).toHaveBeenCalledWith(denied);
  });

  it('retries opening the same factory after a synchronous failure', async () => {
    setLocks(undefined);
    const open = vi.fn(() => { throw new Error('Storage unavailable'); });
    setIndexedDb({ open } as unknown as IDBFactory);
    const write = vi.fn();
    for (let attempt = 0; attempt < 2; attempt++) {
      await expect(new Promise((resolve, reject) => {
        withLocalStorageLock('retry-open', write, resolve, reject);
      })).rejects.toThrow('Storage unavailable');
    }
    expect(open).toHaveBeenCalledTimes(2);
    expect(write).not.toHaveBeenCalled();
  });

  it('fails closed without running operation when IndexedDB open fails', async () => {
    setLocks(undefined);
    setIndexedDb({
      open: () => {
        const req = new FakeEventTarget();
        req.error = new DOMException('IndexedDB blocked', 'SecurityError');
        queueMicrotask(() => req.dispatchEvent(new Event('error')));
        return req;
      },
    } as unknown as IDBFactory);

    const operation = vi.fn(() => 'must-not-run');
    const onComplete = vi.fn();
    const error = await new Promise<unknown>((resolve) => {
      withLocalStorageLock('both-fail', operation, onComplete, resolve);
    });

    expect(operation).not.toHaveBeenCalled();
    expect(onComplete).not.toHaveBeenCalled();
    expect(error).toBeInstanceOf(DOMException);
  });
});

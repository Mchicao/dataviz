const IDB_LOCK_DB_NAME = 'dataviz.localStorageLock';
const IDB_LOCK_DB_VERSION = 1;
const IDB_LOCK_STORE_NAME = 'locks';

let cachedIdbFactory: IDBFactory | null = null;
let cachedDbPromise: Promise<IDBDatabase> | null = null;

function openLockDatabase(idb: IDBFactory): Promise<IDBDatabase> {
  if (cachedIdbFactory === idb && cachedDbPromise !== null) {
    return cachedDbPromise;
  }
  cachedIdbFactory = idb;
  const opened = new Promise<IDBDatabase>((resolve, reject) => {
    let request: IDBOpenDBRequest;
    try {
      request = idb.open(IDB_LOCK_DB_NAME, IDB_LOCK_DB_VERSION);
    } catch (error: unknown) {
      reject(error);
      return;
    }
    request.addEventListener(
      'upgradeneeded',
      () => {
        const db = request.result;
        if (!db.objectStoreNames.contains(IDB_LOCK_STORE_NAME)) {
          db.createObjectStore(IDB_LOCK_STORE_NAME);
        }
      },
      { once: true },
    );
    request.addEventListener(
      'success',
      () => {
        const db = request.result;
        db.addEventListener(
          'versionchange',
          () => {
            if (cachedDbPromise === opened) {
              cachedDbPromise = null;
            }
            db.close();
          },
          { once: true },
        );
        db.addEventListener(
          'close',
          () => {
            if (cachedDbPromise === opened) {
              cachedDbPromise = null;
            }
          },
          { once: true },
        );
        resolve(db);
      },
      { once: true },
    );
    request.addEventListener(
      'error',
      () => {
        if (cachedDbPromise === opened) {
          cachedDbPromise = null;
        }
        reject(request.error ?? new Error('Failed to open IndexedDB lock database.'));
      },
      { once: true },
    );
    request.addEventListener(
      'blocked',
      () => {
        if (cachedDbPromise === opened) {
          cachedDbPromise = null;
        }
        reject(new Error('IndexedDB lock database open was blocked.'));
      },
      { once: true },
    );
  });
  cachedDbPromise = opened;
  void opened.catch(() => {
    if (cachedDbPromise === opened) {
      cachedDbPromise = null;
    }
  });
  return opened;
}

function runWithIndexedDbLock<T>(
  idb: IDBFactory,
  lockName: string,
  operation: () => T,
  onComplete?: (result: T) => void,
  onError?: (error: unknown) => void,
): void {
  void (async () => {
    let db: IDBDatabase;
    try {
      db = await openLockDatabase(idb);
    } catch (error: unknown) {
      onError?.(error);
      return;
    }

    let tx: IDBTransaction;
    let request: IDBRequest;
    try {
      tx = db.transaction(IDB_LOCK_STORE_NAME, 'readwrite');
      request = tx.objectStore(IDB_LOCK_STORE_NAME).put(Date.now(), lockName);
    } catch (error: unknown) {
      cachedDbPromise = null;
      onError?.(error);
      return;
    }

    let settled = false;
    let hasResult = false;
    let result: T | undefined;

    const fail = (error: unknown) => {
      if (settled) {return;}
      settled = true;
      onError?.(error);
    };

    request.addEventListener(
      'success',
      () => {
        try {
          result = operation();
          hasResult = true;
        } catch (error: unknown) {
          settled = true;
          try {
            tx.abort();
          } catch {
            settled = true;
          }
          onError?.(error);
        }
      },
      { once: true },
    );

    request.addEventListener(
      'error',
      () => {
        fail(request.error ?? new Error(`IndexedDB lock request failed for "${lockName}".`));
      },
      { once: true },
    );

    tx.addEventListener(
      'complete',
      () => {
        if (settled) {return;}
        settled = true;
        if (!hasResult) {
          onError?.(new Error(`IndexedDB lock transaction completed without executing "${lockName}".`));
          return;
        }
        try {
          onComplete?.(result as T);
        } catch (error: unknown) {
          onError?.(error);
        }
      },
      { once: true },
    );

    tx.addEventListener(
      'abort',
      () => {
        fail(tx.error ?? new Error(`IndexedDB lock transaction aborted for "${lockName}".`));
      },
      { once: true },
    );

    tx.addEventListener(
      'error',
      () => {
        fail(tx.error ?? new Error(`IndexedDB lock transaction failed for "${lockName}".`));
      },
      { once: true },
    );
  })();
}

export function withLocalStorageLock<T>(
  lockName: string,
  operation: () => T,
  onComplete?: (result: T) => void,
  onError?: (error: unknown) => void,
): void {
  let locks: LockManager | undefined;
  try {
    const idb = globalThis.indexedDB;
    if (idb && typeof idb.open === 'function') {
      runWithIndexedDbLock(idb, lockName, operation, onComplete, onError);
      return;
    }
    locks = globalThis.navigator?.locks;
  } catch (error: unknown) {
    onError?.(error);
    return;
  }
  if (!locks || typeof locks.request !== 'function') {
    onError?.(new Error(`Cross-tab lock unavailable for "${lockName}".`));
    return;
  }
  void (async () => {
    try {
      await locks.request(lockName, () => {
        const result = operation();
        onComplete?.(result);
      });
    } catch (error: unknown) {
      onError?.(error);
    }
  })();
}

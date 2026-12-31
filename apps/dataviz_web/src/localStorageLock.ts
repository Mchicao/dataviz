export function withLocalStorageLock<T>(
  lockName: string,
  operation: () => T,
  onComplete?: (result: T) => void,
  onError?: (error: unknown) => void,
): void {
  const runDirectly = () => {
    try {
      const result = operation();
      onComplete?.(result);
    } catch (error: unknown) {
      onError?.(error);
    }
  };
  const locks = typeof navigator === 'undefined' ? undefined : navigator.locks;
  if (!locks || typeof locks.request !== 'function') {
    runDirectly();
    return;
  }
  let entered = false;
  void (async () => {
    try {
      const result = await locks.request(lockName, () => {
        entered = true;
        return operation();
      });
      onComplete?.(result);
    } catch (error: unknown) {
      if (!entered) {
        runDirectly();
        return;
      }
      onError?.(error);
    }
  })();
}

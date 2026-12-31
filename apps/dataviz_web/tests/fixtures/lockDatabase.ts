export function lockDatabase() {
  const database = Object.assign(new EventTarget(), {
    transaction: (store: string, mode: string) => {
      if (store !== 'locks' || mode !== 'readwrite') {throw new Error('Expected a write lock');}
      const transaction = Object.assign(new EventTarget(), {
        objectStore: () => ({
          put: () => {
            const write = new EventTarget();
            queueMicrotask(() => {
              write.dispatchEvent(new Event('success'));
              transaction.dispatchEvent(new Event('complete'));
            });
            return write;
          },
        }),
      });
      return transaction;
    },
  });
  return {
    open: () => {
      const request = Object.assign(new EventTarget(), { result: database });
      queueMicrotask(() => request.dispatchEvent(new Event('success')));
      return request;
    },
  };
}

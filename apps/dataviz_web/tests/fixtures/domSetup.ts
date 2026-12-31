import { configure } from '@testing-library/react';

configure({ asyncUtilTimeout: 10_000 });

function installSynchronousWebLocksDouble(): void {
  if (typeof navigator === 'undefined' || navigator.locks) {return;}

  const queues = new Map<string, (() => void)[]>();
  const active = new Set<string>();

  const drain = (name: string) => {
    if (active.has(name)) {return;}
    const queue = queues.get(name);
    const next = queue?.shift();
    if (!next) {
      queues.delete(name);
      return;
    }
    next();
  };

  const request = (
    name: string,
    optionsOrCallback: LockOptions | ((lock: Lock | null) => unknown),
    maybeCallback?: (lock: Lock | null) => unknown,
  ): Promise<unknown> => {
    const callback = typeof optionsOrCallback === 'function' ? optionsOrCallback : maybeCallback;
    if (typeof callback !== 'function') {
      return Promise.reject(new TypeError('Lock callback must be a function.'));
    }

    return new Promise((resolve, reject) => {
      const run = () => {
        active.add(name);
        let output: unknown;
        try {
          output = callback({ mode: 'exclusive', name });
        } catch (error: unknown) {
          active.delete(name);
          drain(name);
          reject(error);
          return;
        }
        if (output !== null && (typeof output === 'object' || typeof output === 'function') && 'then' in output) {
          void (async () => {
            try {
              const resolved = await (output as PromiseLike<unknown>);
              active.delete(name);
              drain(name);
              resolve(resolved);
            } catch (error: unknown) {
              active.delete(name);
              drain(name);
              reject(error);
            }
          })();
          return;
        }
        active.delete(name);
        drain(name);
        resolve(output);
      };

      let queue = queues.get(name);
      if (!queue) {
        queue = [];
        queues.set(name, queue);
      }
      queue.push(run);
      drain(name);
    });
  };

  Object.defineProperty(navigator, 'locks', {
    configurable: true,
    value: { request },
  });
}

installSynchronousWebLocksDouble();

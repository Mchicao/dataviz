import { useEffect, useRef, useState } from 'react';

export type StagedUploadStatus = 'idle' | 'uploading' | 'ready' | 'failed';

export interface StagedUploadSnapshot<T> {
  status: StagedUploadStatus;
  file: File | null;
  uploaded: T | null;
  error: unknown;
}

const IDLE: StagedUploadSnapshot<never> = { status: 'idle', file: null, uploaded: null, error: null };

function raceAbort<T>(promise: Promise<T>, signal?: AbortSignal): Promise<T> {
  if (!signal) { return promise; }
  if (signal.aborted) { return Promise.reject(new DOMException('Aborted', 'AbortError')); }
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => reject(new DOMException('Aborted', 'AbortError'));
    signal.addEventListener('abort', onAbort, { once: true });
    void promise
      .then((value) => { signal.removeEventListener('abort', onAbort); resolve(value); })
      .catch((error: unknown) => { signal.removeEventListener('abort', onAbort); reject(error); });
  });
}

export class StagedUpload<T> {
  private readonly uploadImpl: (file: File, signal: AbortSignal) => Promise<T>;
  private readonly removeImpl: (uploaded: T) => void | Promise<void>;
  private readonly onChange?: (snapshot: StagedUploadSnapshot<T>) => void;
  private state: StagedUploadSnapshot<T> = IDLE;
  private controller: AbortController | null = null;
  private inFlight: Promise<T> | null = null;
  private attached = false;
  private seq = 0;

  constructor(
    uploadImpl: (file: File, signal: AbortSignal) => Promise<T>,
    removeImpl: (uploaded: T) => void | Promise<void>,
    onChange?: (snapshot: StagedUploadSnapshot<T>) => void,
  ) {
    this.uploadImpl = uploadImpl;
    this.removeImpl = removeImpl;
    this.onChange = onChange;
  }

  snapshot(): StagedUploadSnapshot<T> {
    return this.state;
  }

  hasPending(): boolean {
    return !this.attached && (this.state.status === 'uploading' || this.state.status === 'ready');
  }

  pick(file: File | null): void {
    this.discard();
    if (!file) { return; }
    this.begin(file);
  }

  private begin(file: File): Promise<T> {
    const seq = ++this.seq;
    const controller = new AbortController();
    this.controller = controller;
    this.attached = false;
    this.emit({ status: 'uploading', file, uploaded: null, error: null });
    const promise = this.uploadImpl(file, controller.signal)
      .then((uploaded) => {
        if (this.seq !== seq) {
          this.safeRemove(uploaded);
          throw new DOMException('Aborted', 'AbortError');
        }
        this.controller = null;
        this.inFlight = null;
        this.emit({ status: 'ready', file, uploaded, error: null });
        return uploaded;
      })
      .catch((error: unknown) => {
        if (this.seq === seq) {
          this.controller = null;
          this.inFlight = null;
          this.emit({ status: 'failed', file, uploaded: null, error });
        }
        throw error;
      });
    void promise.catch(() => null);
    this.inFlight = promise;
    return promise;
  }

  async wait(signal?: AbortSignal): Promise<T> {
    if (this.state.status === 'ready' && this.state.uploaded !== null) {
      return this.state.uploaded;
    }
    if (this.state.status === 'uploading' && this.inFlight) {
      return raceAbort(this.inFlight, signal);
    }
    if (this.state.status === 'failed' && this.state.file) {
      return raceAbort(this.begin(this.state.file), signal);
    }
    throw new Error('No file selected');
  }

  attach(): void {
    this.attached = true;
  }

  detach(): void {
    this.attached = false;
  }

  cancelInFlight(): void {
    if (this.state.status !== 'uploading' || !this.state.file) { return; }
    const file = this.state.file;
    this.seq += 1;
    this.controller?.abort();
    this.controller = null;
    this.inFlight = null;
    this.emit({ status: 'failed', file, uploaded: null, error: new DOMException('Aborted', 'AbortError') });
  }

  invalidate(): void {
    if (!this.state.file) { return; }
    const file = this.state.file;
    this.seq += 1;
    this.controller?.abort();
    this.controller = null;
    this.inFlight = null;
    this.attached = false;
    this.emit({ status: 'failed', file, uploaded: null, error: null });
  }

  release(): void {
    const uploaded = this.state.uploaded;
    this.seq += 1;
    this.controller?.abort();
    this.controller = null;
    this.inFlight = null;
    this.attached = false;
    this.emit(IDLE);
    if (uploaded !== null) {
      this.safeRemove(uploaded);
    }
  }

  discard(): void {
    const uploaded = this.attached ? null : this.state.uploaded;
    this.seq += 1;
    this.controller?.abort();
    this.controller = null;
    this.inFlight = null;
    this.attached = false;
    if (this.state.status !== 'idle') {
      this.emit(IDLE);
    }
    if (uploaded !== null) {
      this.safeRemove(uploaded);
    }
  }

  private safeRemove(uploaded: T): void {
    void Promise.resolve(this.removeImpl(uploaded)).catch(() => null);
  }

  private emit(next: StagedUploadSnapshot<T>): void {
    this.state = next;
    this.onChange?.(next);
  }
}

export function useStagedUpload<T>(
  uploadImpl: (file: File, signal: AbortSignal) => Promise<T>,
  removeImpl: (uploaded: T) => void | Promise<void>,
  resetKey: unknown,
): { staged: StagedUpload<T>; state: StagedUploadSnapshot<T> } {
  const uploadRef = useRef(uploadImpl);
  const removeRef = useRef(removeImpl);
  uploadRef.current = uploadImpl;
  removeRef.current = removeImpl;
  const [state, setState] = useState<StagedUploadSnapshot<T>>(IDLE);
  const ref = useRef<StagedUpload<T> | null>(null);
  if (!ref.current) {
    ref.current = new StagedUpload<T>(
      (file, signal) => uploadRef.current(file, signal),
      (uploaded) => removeRef.current(uploaded),
      (next) => setState(next),
    );
  }
  const staged = ref.current;
  useEffect(() => {
    const onHide = () => { staged.discard(); };
    window.addEventListener('pagehide', onHide);
    return () => {
      window.removeEventListener('pagehide', onHide);
      staged.discard();
    };
  }, [staged, resetKey]);
  return { staged, state };
}

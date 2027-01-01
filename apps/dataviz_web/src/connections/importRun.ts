import type { MigrationJob, UploadApi, UploadedSource } from './upload';
import type { PendingImport, PendingStart } from './pendingImport';
import type { StagedUpload } from './stagedUpload';
import { UploadError, uploadError } from './uploadError';

export type ImportPhase = 'uploading' | 'starting' | 'waiting' | 'running';
export type ImportNotice = 'cancelled' | 'offline' | 'cancelFailed' | 'unknown';
export type ImportOutcome = { status: 'completed' | 'cancelled' | 'unknown' } | { status: 'failed'; code: string; message: string };
export interface ImportListener {
  onPhase: (phase: ImportPhase, ahead: number) => void;
  onNotice: (notice: ImportNotice | null) => void;
  onJob: (id: string | null) => void;
  onStart?: (start: PendingStart) => void;
}

const FIRST_POLL_MS = 1000;
const SLOWEST_POLL_MS = 5000;
const OFFLINE_POLL_MS = 10_000;

export const refused = (status: number) => status >= 400 && status < 500 && status !== 408 && status !== 429;

export class ImportRun {
  private readonly api: UploadApi;
  private readonly subject: File | PendingImport;
  private readonly listener: ImportListener;
  private readonly staged?: StagedUpload<UploadedSource>;
  private attempt: { source?: UploadedSource; key?: string; version?: string } = {};
  private controller: AbortController | null = null;
  private phase: ImportPhase = 'uploading';
  private stopping = false;
  private wake: (() => void) | null = null;

  constructor(api: UploadApi, subject: File | PendingImport, listener: ImportListener, staged?: StagedUpload<UploadedSource>) {
    this.api = api;
    this.subject = subject;
    this.listener = listener;
    this.staged = staged;
  }

  async start(): Promise<ImportOutcome | null> {
    if (this.controller) { return null; }
    const controller = new AbortController();
    this.controller = controller;
    this.stopping = false;
    let outcome: ImportOutcome;
    try { outcome = { status: await this.migrate(controller.signal) }; }
    catch (error) {
      const { code, message } = uploadError(error);
      outcome = controller.signal.aborted || code === 'CANCELLED' ? { status: 'cancelled' } : { status: 'failed', code, message };
    }
    this.controller = null;
    return outcome;
  }

  cancel(): void {
    this.stopping = true;
    if (this.phase === 'uploading') {
      this.staged?.cancelInFlight();
      this.controller?.abort();
    }
    this.wake?.();
  }

  dispose(): void {
    this.controller?.abort();
    this.wake?.();
  }

  private enter(phase: ImportPhase, ahead = 0): void {
    this.phase = phase;
    this.listener.onPhase(phase, ahead);
  }

  private async migrate(signal: AbortSignal): Promise<'completed' | 'cancelled' | 'unknown'> {
    if (!(this.subject instanceof File)) {
      if ('id' in this.subject) { return this.resume(this.subject.id, signal); }
      this.attempt = this.subject.start;
    }
    const ready = Boolean(this.attempt.source || this.staged?.snapshot().status === 'ready');
    this.enter(ready ? 'starting' : 'uploading');
    const source = this.subject instanceof File
      ? this.attempt.source ?? (this.staged ? await this.staged.wait(signal) : await this.api.upload(this.subject, signal))
      : this.subject.start.source;
    this.attempt.source = source;
    this.enter('starting');
    const started = await this.submit(source, signal);
    this.listener.onJob(started.id);
    const job = await this.follow(started, FIRST_POLL_MS, signal);
    this.attempt = job.status === 'CANCELLED' ? { source } : {};
    return this.finish(job);
  }

  private async resume(id: string, signal: AbortSignal): Promise<'completed' | 'cancelled' | 'unknown'> {
    try { return this.finish(await this.follow({ id, status: 'RUNNING', code: '', message: '', ahead: 0 }, 0, signal)); }
    catch (error) {
      const { status } = uploadError(error);
      if (status !== 403 && status !== 404) { throw error; }
      this.listener.onJob(null);
      return 'unknown';
    }
  }

  private finish(job: MigrationJob): 'completed' | 'cancelled' {
    this.listener.onJob(null);
    if (job.status === 'FAILED') { throw new UploadError(job.code || 'INTERNAL_JOB_ERROR', 0, job.message); }
    return job.status === 'COMPLETED' ? 'completed' : 'cancelled';
  }

  private async submit(source: UploadedSource, signal: AbortSignal): Promise<MigrationJob> {
    const { attempt } = this;
    try {
      attempt.version ??= await this.api.currentVersion(signal);
      if (this.stopping) { throw new UploadError('CANCELLED'); }
      attempt.key ??= crypto.randomUUID();
      this.listener.onStart?.({ source, version: attempt.version, key: attempt.key });
      this.staged?.attach();
      return await this.api.start(source, attempt.version, attempt.key, signal);
    } catch (error) {
      const { status } = uploadError(error);
      if (refused(status) || status === 429) { this.listener.onJob(null); }
      if (status === 400 || status === 404) {
        this.attempt = {};
        this.staged?.invalidate();
      } else if (refused(status) || status === 429) {
        this.attempt = { source };
      }
      throw error;
    }
  }

  private async follow(started: MigrationJob, firstDelay: number, signal: AbortSignal): Promise<MigrationJob> {
    let job = started;
    let delay = firstDelay;
    while (job.status === 'PENDING' || job.status === 'RUNNING') {
      this.enter(job.status === 'PENDING' ? 'waiting' : 'running', job.ahead);
      if (!this.stopping) { await this.pause(delay); }
      signal.throwIfAborted();
      const cancelling = this.stopping;
      try {
        job = cancelling ? await this.api.cancel(job.id, signal) : await this.api.job(job.id, signal);
        delay = Math.min(Math.max(delay * 1.5, FIRST_POLL_MS), SLOWEST_POLL_MS);
        if (!cancelling) { this.listener.onNotice(null); }
      } catch (error) {
        signal.throwIfAborted();
        const { code, status } = uploadError(error);
        if (cancelling) {
          this.stopping = false;
          delay = SLOWEST_POLL_MS;
          this.listener.onNotice('cancelFailed');
        } else if (code === 'INVALID_RESPONSE' || refused(status)) { throw error; }
        else {
          delay = OFFLINE_POLL_MS;
          this.listener.onNotice('offline');
        }
      }
    }
    return job;
  }

  private async pause(delay: number): Promise<void> {
    await new Promise<void>((resolve) => {
      const timer = setTimeout(resolve, delay);
      this.wake = () => { clearTimeout(timer); resolve(); };
    });
    this.wake = null;
  }
}

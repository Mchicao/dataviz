export interface RefreshSchedule {
  id: string;
  profile_id: string;
  interval_seconds: number;
  next_due_at: string;
  enabled: boolean;
  last_success_version_id: string | null;
  last_failure_code: string | null;
}
export interface RefreshRun {
  id: string;
  scheduled_for: string;
  status: 'pending' | 'running' | 'succeeded' | 'failed' | 'cancelled' | 'skipped';
  attempt: number;
  draft_version_id: string | null;
  error_code: string | null;
}
export interface RefreshScheduleDraft {
  profile_id: string;
  interval_seconds: number;
  next_due_at?: string;
  missed_run_policy: 'coalesce' | 'skip';
  max_attempts: number;
}

const row = (value: unknown): value is Record<string, unknown> => typeof value === 'object' && value !== null && !Array.isArray(value);
const id = (value: unknown): value is string => typeof value === 'string' && value.length > 0 && value.length <= 200 && value !== '.' && value !== '..';
const date = (value: unknown): value is string => typeof value === 'string' && /T.*(?:Z|[+-]\d{2}:\d{2})$/.test(value) && Number.isFinite(Date.parse(value));
const nullableId = (value: unknown): value is string | null => value === null || id(value);
const code = (value: unknown): value is string | null => value === null || typeof value === 'string' && /^[A-Z][A-Z0-9_]{0,63}$/.test(value);
const invalid = () => new Error('Invalid refresh response');

export function decodeRefreshSchedule(value: unknown, projectId: string): RefreshSchedule {
  if (!row(value) || value.project_id !== projectId || !id(value.id) || !id(value.profile_id)
    || !Number.isSafeInteger(value.interval_seconds) || Number(value.interval_seconds) < 60 || Number(value.interval_seconds) > 604800
    || !date(value.next_due_at) || typeof value.enabled !== 'boolean'
    || !nullableId(value.last_success_version_id) || !code(value.last_failure_code)) { throw invalid(); }
  return { id: value.id, profile_id: value.profile_id, interval_seconds: Number(value.interval_seconds),
    next_due_at: value.next_due_at, enabled: value.enabled, last_success_version_id: value.last_success_version_id, last_failure_code: value.last_failure_code };
}
export function decodeRefreshSchedules(value: unknown, projectId: string): RefreshSchedule[] {
  if (!row(value) || !Array.isArray(value.items) || value.items.length > 50) { throw invalid(); }
  const schedules = value.items.map((item: unknown) => decodeRefreshSchedule(item, projectId));
  if (new Set(schedules.map((item) => item.id)).size !== schedules.length) { throw invalid(); }
  return schedules;
}
export function decodeRefreshRuns(value: unknown, projectId: string, scheduleId: string): RefreshRun[] {
  if (!row(value) || !Array.isArray(value.items) || value.items.length > 20) { throw invalid(); }
  const runs = value.items.map((item: unknown): RefreshRun => {
    if (!row(item) || item.project_id !== projectId || item.schedule_id !== scheduleId || !id(item.id)
      || !date(item.scheduled_for) || !Number.isSafeInteger(item.attempt) || Number(item.attempt) < 0 || Number(item.attempt) > 5
      || !nullableId(item.draft_version_id) || !code(item.error_code)) { throw invalid(); }
    const status = item.status;
    if (status !== 'pending' && status !== 'running' && status !== 'succeeded' && status !== 'failed' && status !== 'cancelled' && status !== 'skipped') { throw invalid(); }
    return { id: item.id, scheduled_for: item.scheduled_for, status, attempt: Number(item.attempt), draft_version_id: item.draft_version_id, error_code: item.error_code };
  });
  if (new Set(runs.map((item) => item.id)).size !== runs.length) { throw invalid(); }
  return runs;
}

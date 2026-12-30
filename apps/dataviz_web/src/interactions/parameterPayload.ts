import type { RuntimePayload } from '../runtime/client';
import type { Scalar } from '../runtime/types';

export function applyParameterUpdatesToPayload(
  current: RuntimePayload | null,
  updates: Record<string, unknown>,
): RuntimePayload | null {
  if (!current) {return current;}
  const changedResults = { ...current.results.visuals };
  for (const visual of current.plan.visuals) {
    const target = visual.data_roles?.value?.startsWith('parameter:') && visual.kind === 'slicer'
      ? visual.data_roles.value : visual.data_roles?.filter_target;
    if (!target?.startsWith('parameter:')) {continue;}
    const parameter = target.slice('parameter:'.length);
    if (parameter in updates) {
      changedResults[visual.name] = {
        ...changedResults[visual.name],
        [target]: updates[parameter] as Scalar | Scalar[],
      };
    }
  }
  return { ...current, results: { ...current.results, visuals: changedResults } };
}

export type EntryMode = 'authoring' | 'viewer' | 'analysis';

export function resolveEntryMode(query: URLSearchParams): EntryMode {
  const requested = query.get('mode');
  if (requested === 'analysis') {return 'analysis';}
  if (requested === 'author' || requested === 'authoring') {return 'authoring';}
  if (requested === 'viewer') {return 'viewer';}
  return query.get('version')?.trim() || query.get('endpoint')?.trim()
    ? 'viewer'
    : 'authoring';
}

export function optionalQueryValue(query: URLSearchParams, name: string): string | undefined {
  return query.get(name)?.trim() || undefined;
}

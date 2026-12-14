export function runtimeEndpointFor(versionId: string, baseUrl = ''): string {
  const trimmedBase = baseUrl.replace(/\/+$/, '');
  return `${trimmedBase}/api/versions/${encodeURIComponent(versionId)}/runtime`;
}

export function isVersionRuntimeEndpoint(endpoint: string): boolean {
  return /\/api\/versions\/[^/]+\/runtime$/.test(endpoint.split(/[?#]/, 1)[0]);
}

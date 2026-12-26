import { createContext } from 'react';

export const CanConnectData = createContext(false);

export function missingTable(data: { readonly status?: unknown; readonly reason?: unknown } | undefined): boolean {
  return data?.status === 'data_unavailable'
    && (data.reason === 'external_datasource_requires_connector' || data.reason === 'decoder_not_configured');
}

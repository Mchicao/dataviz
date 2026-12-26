import { counted, tr } from '../uiText';

export function versionStatus(status: string): string {
  return status === 'published' ? tr('publicada', 'published') : status === 'draft' ? tr('borrador', 'draft')
    : status === 'superseded' || status === 'archived' ? tr('anterior', 'previous') : status;
}

export function contentCounts(visuals: number, metrics: number): string {
  return `${counted(visuals, ['visual', 'visuales'], ['visual', 'visuals'])} · ${counted(metrics, ['métrica', 'métricas'], ['metric', 'metrics'])}`;
}

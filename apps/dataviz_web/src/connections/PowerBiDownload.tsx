import { useEffect, useId, useState } from 'react';
import { errorDetailOf } from '../errorDetail';
import { usePanelFocus } from '../usePanelFocus';
import type { ConnectionsLocale } from './copy';
import type { MigrationWarning } from './migrated';
import { Notes } from './MigrationNotes';
import { UploadApi } from './upload';
import { UploadError, uploadError } from './uploadError';
import './connections.css';

const text = {
  en: {
    heading: 'Download for Power BI', close: 'Close', preparing: 'Preparing the file. It can take a minute…',
    saved: 'The file has the last saved draft.', refresh: 'In Power BI Desktop, press Refresh to load the data.',
    open: 'Open in DataVIZ', notes: 'Different in Power BI', download: 'Download', downloading: 'Downloading…', retry: 'Retry',
    unknown: 'The file could not be prepared.',
    errors: {
      POWER_BI_EXPORT_EMPTY: 'This project has no dashboard yet.',
      POWER_BI_EXPORT_ROW_SECURITY: 'This dashboard limits which rows each person can see. The file would carry every row, so it cannot be downloaded.',
      POWER_BI_EXPORT_DATA_NOT_LOADED: 'Some tables have no data.',
      POWER_BI_EXPORT_TOO_LARGE: 'The dashboard exceeds a limit: 5 million rows, 10 million values, 256 MiB stored, 128 MiB of project files or 10 MiB of compressed data, the most that Power BI Desktop opens.',
      POWER_BI_EXPORT_UNSUPPORTED: 'The dashboard uses a calculation or feature that cannot be exported to Power BI.',
      POWER_BI_EXPORT_BUSY: 'Another Power BI file is being prepared. Try again in a moment.',
      ACCESS_DENIED: 'You do not have permission to download this dashboard.',
      OIDC_TOKEN_INVALID: 'Your session expired. Sign in again.',
      NETWORK: 'Could not reach the service. Check your connection and retry.',
    } as Record<string, string>,
  },
  es: {
    heading: 'Descargar para Power BI', close: 'Cerrar', preparing: 'Preparando el archivo. Puede tardar un minuto…',
    saved: 'El archivo contiene el último borrador guardado.', refresh: 'En Power BI Desktop, pulsa Actualizar para cargar los datos.',
    open: 'Abrir en DataVIZ', notes: 'Diferencias en Power BI', download: 'Descargar', downloading: 'Descargando…', retry: 'Reintentar',
    unknown: 'No se pudo preparar el archivo.',
    errors: {
      POWER_BI_EXPORT_EMPTY: 'Este proyecto aún no tiene un dashboard.',
      POWER_BI_EXPORT_ROW_SECURITY: 'Este dashboard limita las filas que ve cada persona. El archivo llevaría todas las filas, así que no se puede descargar.',
      POWER_BI_EXPORT_DATA_NOT_LOADED: 'Algunas tablas no tienen datos.',
      POWER_BI_EXPORT_TOO_LARGE: 'El dashboard supera un límite: 5 millones de filas, 10 millones de valores, 256 MiB almacenados, 128 MiB de archivos del proyecto o 10 MiB de datos comprimidos, lo máximo que abre Power BI Desktop.',
      POWER_BI_EXPORT_UNSUPPORTED: 'El dashboard usa un cálculo o una función que no se puede exportar a Power BI.',
      POWER_BI_EXPORT_BUSY: 'Se está preparando otro archivo de Power BI. Inténtalo de nuevo en un momento.',
      ACCESS_DENIED: 'No tienes permiso para descargar este dashboard.',
      OIDC_TOKEN_INVALID: 'La sesión caducó. Inicia sesión de nuevo.',
      NETWORK: 'No se pudo conectar con el servicio. Comprueba tu conexión y reintenta.',
    } as Record<string, string>,
  },
};

const changes = new Map([
  ['missing_field', 'Gráficos con campos sin datos'],
  ['aggregation', 'Gráficos con otra agregación'],
  ['color', 'Gráficos sin colores por parámetro o campo lógico'],
  ['measure_color', 'Gráficos sin colores por medida'],
  ['formatting', 'Gráficos con formato condicional que no se conserva completo'],
  ['analytics_line', 'Gráficos que pierden líneas de análisis'],
  ['axis_direction', 'Gráficos con ejes que pierden su dirección invertida'],
  ['line_type', 'Gráficos sin líneas escalonadas'],
  ['axis_start', 'Gráficos con un eje de valores que puede no empezar en cero'],
  ['labels', 'Gráficos sin etiquetas de datos'],
  ['missing_values', 'Gráficos donde Power BI decide cómo mostrar los valores ausentes'],
  ['month_names', 'Gráficos con números en lugar de nombres de mes'],
  ['axis_format', 'Gráficos sin el formato de número propio del eje'],
  ['row_values', 'Gráficos con valores de cada fila que pasan a la información emergente'],
  ['row_order', 'Gráficos que pierden el orden de sus filas'],
  ['label', 'Gráficos sin etiquetas de otro campo'],
  ['visual', 'Gráficos que cambian de tipo'],
  ['unreadable', 'Gráficos con ajustes que no se pudieron leer; sus números pueden cambiar'],
  ['hidden_sort', 'Gráficos que pierden el orden por un campo que no muestran'],
  ['inline_text', 'Textos que pierden valores calculados'],
  ['forecast', 'Gráficos sin pronóstico'],
  ['filter', 'Filtros omitidos'],
  ['formula_blank', 'Campos calculados con parte de la fórmula en blanco'],
  ['formula_approximate', 'Campos con fórmulas aproximadas que pueden cambiar los totales'],
  ['relationship', 'Relaciones omitidas o incompletas que pueden cambiar los totales'],
  ['interaction_cross_filter', 'Gráficos sin acciones de filtro'],
  ['interaction_slicer', 'Segmentaciones que pierden su filtro'],
  ['interaction_drill', 'Páginas sin acciones de exploración'],
  ['interaction_navigation', 'Páginas sin botones de navegación'],
  ['interaction_bookmark', 'Páginas sin botones de marcadores'],
  ['interaction_slicer_button', 'Páginas sin botones para borrar o aplicar segmentaciones'],
  ['interaction_selection', 'Páginas sin acciones de selección'],
  ['interaction_tooltip', 'Páginas sin acciones de información emergente'],
  ['value_action', 'Gráficos sin acciones para cambiar un parámetro o conjunto'],
  ['blend', 'Medidas omitidas por combinar dos fuentes de datos'],
  ['context_filter', 'Gráficos sin filtros de contexto antes de calcular los totales FIXED'],
]);

interface ExportNote extends MigrationWarning {
  params?: { kind: string; count: number; names: string[]; more: number };
}

function spanishNote(item: ExportNote) {
  const p = item.params;
  const label = p && changes.get(p.kind);
  if (item.code !== 'POWER_BI_EXPORT_NOTE' || !label || !p || !Array.isArray(p.names)
    || !p.names.every((name) => typeof name === 'string') || !Number.isSafeInteger(p.count) || !Number.isSafeInteger(p.more)) { return item; }
  const names = p.names.join(', ') + (p.more ? ` y ${p.more} más` : '');
  return { ...item, localized: `${label}: ${p.count} (${names}).` };
}

interface Summary { file_name: string; notices: ExportNote[] }
interface Prepared { summary: Summary; url: string }

const FINAL = new Set(['EMPTY', 'ROW_SECURITY', 'DATA_NOT_LOADED', 'TOO_LARGE', 'UNSUPPORTED'].map((reason) => `POWER_BI_EXPORT_${reason}`));

async function request(fetchImpl: typeof fetch, url: string, signal: AbortSignal): Promise<Response> {
  const response = await fetchImpl(url, { signal });
  if (response.ok) { return response; }
  const body = await response.json().catch(() => null) as { error?: string } | null;
  throw new UploadError(body?.error ?? '', response.status, errorDetailOf(body));
}

export default function PowerBiDownload({ apiBaseUrl, projectId, projectHref, fetchImpl, locale, onClose }: {
  apiBaseUrl: string; projectId: string; projectHref?: string; fetchImpl: typeof fetch; locale: ConnectionsLocale; onClose: () => void;
}) {
  const copy = text[locale];
  const id = useId();
  const panel = usePanelFocus<HTMLElement>(true, 'h2');
  const [attempt, setAttempt] = useState(0);
  const [prepared, setPrepared] = useState<Prepared | null>(null);
  const [saving, setSaving] = useState<AbortController | null>(null);
  const [problem, setProblem] = useState<UploadError | null>(null);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    const prepare = async () => {
      const version = await new UploadApi(fetchImpl, apiBaseUrl, projectId).currentVersion(signal);
      const url = `${apiBaseUrl.replace(/\/$/, '')}/api/projects/${encodeURIComponent(projectId)}/versions/${encodeURIComponent(version)}/power-bi`;
      const summary = await (await request(fetchImpl, url, signal)).json() as Summary;
      if (!signal.aborted) { setPrepared({ summary, url: `${url}/file` }); }
    };
    prepare().catch((error: unknown) => { if (!signal.aborted) { setProblem(uploadError(error)); } });
    return () => controller.abort();
  }, [apiBaseUrl, fetchImpl, projectId, attempt]);
  useEffect(() => () => saving?.abort(), [saving]);

  const download = async ({ summary, url }: Prepared) => {
    const controller = new AbortController();
    setSaving(controller);
    setProblem(null);
    try {
      const blob = await (await request(fetchImpl, url, controller.signal)).blob();
      if (controller.signal.aborted) { return; }
      const link = document.createElement('a');
      link.href = URL.createObjectURL(blob);
      link.download = summary.file_name;
      link.click();
      window.setTimeout(() => URL.revokeObjectURL(link.href), 0);
    } catch (error) {
      if (!controller.signal.aborted) { setProblem(uploadError(error)); }
    }
    if (!controller.signal.aborted) { setSaving(null); }
  };

  const known = problem ? copy.errors[problem.code] : undefined;
  const isNamed = problem?.code === 'POWER_BI_EXPORT_DATA_NOT_LOADED'
    || (problem?.code === 'POWER_BI_EXPORT_UNSUPPORTED' && problem.message.includes('Power BI: '));
  const detail = !known || isNamed ? problem?.message : '';
  return <section className="dv-connections dv-import" role="dialog" ref={panel} aria-labelledby={`${id}-title`}
    onKeyDown={(event) => { if (event.key === 'Escape' && !event.defaultPrevented) { event.stopPropagation(); onClose(); } }}>
    <div className="dv-connections-heading">
      <h2 id={`${id}-title`} tabIndex={-1}>{copy.heading}</h2>
      <button type="button" className="dv-button-secondary" onClick={onClose}>{copy.close}</button>
    </div>
    <p role="status">{saving ? copy.downloading : prepared ? prepared.summary.file_name : !problem && copy.preparing}</p>
    {prepared && <>
      <p>{copy.saved} {copy.refresh}</p>
      <Notes title={copy.notes} items={locale === 'es' ? prepared.summary.notices.map(spanishNote) : prepared.summary.notices} locale={locale} />
    </>}
    {problem && <div role="alert"><p>{known ?? copy.unknown}</p>{detail && <p lang="en">{detail}</p>}</div>}
    {prepared
      ? <button type="button" className="dv-button-primary" aria-disabled={saving !== null} onClick={() => { if (!saving) { void download(prepared); } }}>{copy.download}</button>
      : problem && !FINAL.has(problem.code) && <button type="button" className="dv-button-primary" onClick={() => { setProblem(null); setAttempt((value) => value + 1); }}>{copy.retry}</button>}
    {projectHref && <p><a href={projectHref}>{copy.open}</a></p>}
  </section>;
}

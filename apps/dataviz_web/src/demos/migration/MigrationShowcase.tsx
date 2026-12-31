import { useEffect, useMemo, useState } from 'react';
import type { CSSProperties } from 'react';
import { renderPlan } from '../../visuals/base/registry';
import { ZoomableViewport } from '../../runtime/ZoomableViewport';
import { useDemoLang } from '../demoLang';
import { parseMigrationShowcase } from './artifact';
import type { MigrationExample, MigrationShowcaseArtifact } from './artifact';
import { syntheticMigrationFixture } from './fixture';
import { MigrationBodySkeleton } from './MigrationSkeleton';
import './migration.css';

const COPY = {
  en: {
    title: 'Power BI & Tableau → DataVIZ', intro: 'Compare source and destination. Review the metrics, filters and evidence.',
    studio: 'Studio', dashboard: 'Dashboard', agents: 'Agents', nav: 'DataVIZ demos', language: 'Demo language',
    source: 'Source', destination: 'DataVIZ destination', mock: 'Illustrative source view, not a vendor screenshot',
    page: 'Report page', reset: 'Reset filters', compare: 'Source & destination', focus: 'Destination only', view: 'Comparison view',
    fixture: 'Synthetic interaction demo · not a verified migration', artifact: 'Migration artifact · supplied evidence, not independently certified',
    fetching: 'Loading the synthetic migration…',
    loading: 'Validating the showcase artifact…', invalid: 'The showcase artifact could not be validated. No migration result is shown.',
    recovery: 'Use synthetic demo', evidence: 'Evidence & review', evidenceNote: 'Each dimension stands on its own. Rendering a dashboard does not prove numerical or visual fidelity, or hosted SaaS readiness.',
    mappings: 'Metrics, fields & filters', mappingNote: 'Fixture bindings illustrate the intended contract; they are not migration coverage claims.',
    mappingArtifact: 'Bindings supplied by this artifact. Review their evidence independently.',
    original: 'Source definition', canonical: 'DataVIZ reference', meaning: 'Meaning / scope', dimension: 'Validation', verdict: 'Supplied verdict', detail: 'Evidence / remaining work',
    noEvidence: 'No evidence attached', scope: 'Read-only public / synthetic showcase. No uploads, account connections or publishing.',
    total: 'Selected total', records: 'Source values', render: 'Canonical render plan + query results',
    structural: 'Structure', numerical: 'Numbers', runtime: 'Runtime', visual: 'Visual fidelity', operational: 'Operations',
    not_run: 'Not run', partial: 'Partial', passed: 'Passed (reported)', failed: 'Failed', requires_manual_review: 'Manual review required', blocked: 'Blocked',
    metric: 'Metric', field: 'Field', filter: 'Filter', sourceRef: 'Source artifact', hash: 'SHA-256', timestamp: 'Recorded at',
  },
  es: {
    title: 'Power BI y Tableau → DataVIZ', intro: 'Compara origen y destino. Revisa las métricas, los filtros y la evidencia.',
    studio: 'Estudio', dashboard: 'Dashboard', agents: 'Agentes', nav: 'Demos de DataVIZ', language: 'Idioma de la demo',
    source: 'Origen', destination: 'Destino DataVIZ', mock: 'Vista de origen ilustrativa, no es una captura del proveedor',
    page: 'Página del informe', reset: 'Restablecer filtros', compare: 'Origen y destino', focus: 'Solo destino', view: 'Vista de comparación',
    fixture: 'Demo de interacción sintética · no es una migración verificada', artifact: 'Artefacto de migración · evidencia aportada, sin certificación independiente',
    fetching: 'Cargando la migración sintética…',
    loading: 'Validando el artefacto de demostración…', invalid: 'No se pudo validar el artefacto. No se muestra ningún resultado de migración.',
    recovery: 'Usar demo sintética', evidence: 'Evidencia y revisión', evidenceNote: 'Cada dimensión se evalúa por separado. Mostrar un dashboard no prueba fidelidad numérica, visual ni preparación para un SaaS alojado.',
    mappings: 'Métricas, campos y filtros', mappingNote: 'Los enlaces de esta demo ilustran el contrato previsto; no acreditan cobertura de migración.',
    mappingArtifact: 'Enlaces aportados por este artefacto. Revisa su evidencia por separado.',
    original: 'Definición de origen', canonical: 'Referencia DataVIZ', meaning: 'Significado / alcance', dimension: 'Validación', verdict: 'Resultado aportado', detail: 'Evidencia / trabajo pendiente',
    noEvidence: 'Sin evidencia adjunta', scope: 'Demo pública o sintética de solo lectura. Sin cargas, conexiones a cuentas ni publicación.',
    total: 'Total seleccionado', records: 'Valores de origen', render: 'Plan de render y resultados de consulta canónicos',
    structural: 'Estructura', numerical: 'Números', runtime: 'Runtime', visual: 'Fidelidad visual', operational: 'Operación',
    not_run: 'Sin ejecutar', partial: 'Parcial', passed: 'Aprobado (reportado)', failed: 'Fallido', requires_manual_review: 'Requiere revisión manual', blocked: 'Bloqueado',
    metric: 'Métrica', field: 'Campo', filter: 'Filtro', sourceRef: 'Artefacto de origen', hash: 'SHA-256', timestamp: 'Registrado el',
  },
} as const;

export interface MigrationShowcaseProps {
  artifact?: unknown;
  loading?: boolean;
}

function Destination({ variant, width = 1200, height = 760, locale }: {
  variant: MigrationExample['pages'][number]['variants'][number]; width?: number; height?: number; locale: 'en' | 'es';
}) {
  const elements = useMemo(() => renderPlan(variant.runtime.plan, variant.runtime.results), [variant.runtime]);
  return <ZoomableViewport width={width} height={height} locale={locale}>
    <div className="migration-canvas" style={{ width, minHeight: height }}>
      {variant.runtime.plan.visuals.map((visual, index) => {
        const geometry = visual.geometry;
        const hasGeometry = geometry && ['x', 'y', 'width', 'height'].every((key) => Number.isFinite(Number(geometry[key])))
          && Number(geometry.width) > 0 && Number(geometry.height) > 0;
        const style: CSSProperties = hasGeometry ? {
          position: 'absolute', left: Number(geometry.x), top: Number(geometry.y),
          width: Number(geometry.width), height: Number(geometry.height),
        } : { minHeight: 240 };
        return <div key={visual.name} className="migration-visual" data-visual-kind={visual.kind} style={style}>{elements[index]}</div>;
      })}
    </div>
  </ZoomableViewport>;
}

export default function MigrationShowcase({ artifact = syntheticMigrationFixture, loading = false }: MigrationShowcaseProps) {
  const [lang, setLang] = useDemoLang();
  const t = COPY[lang];
  const [fallback, setFallback] = useState(false);
  const input = fallback ? syntheticMigrationFixture : artifact;
  const [loaded, setLoaded] = useState<{ input: unknown; data: MigrationShowcaseArtifact | null; error: boolean }>();
  const [source, setSource] = useState<'power-bi' | 'tableau'>('power-bi');
  const [pageId, setPageId] = useState('');
  const [filter, setFilter] = useState('');
  const [focus, setFocus] = useState(false);

  useEffect(() => {
    if (loading && !fallback) { return; }
    let active = true;
    void parseMigrationShowcase(input).then((data) => {
      if (active) { setLoaded({ input, data, error: false }); }
    }).catch(() => {
      if (active) { setLoaded({ input, data: null, error: true }); }
    });
    return () => { active = false; };
  }, [fallback, input, loading]);

  const awaiting = loading && !fallback;
  const data = !awaiting && loaded && loaded.input === input ? loaded.data : null;
  const failed = !awaiting && loaded && loaded.input === input && loaded.error;
  const example = data?.examples.find((entry) => entry.id === source);
  const page = example?.pages.find((entry) => entry.id === pageId) ?? example?.pages[0];
  const selectedFilter = example?.filter.options.find((option) => option.value === filter)?.value ?? example?.filter.options[0].value;
  const variant = page?.variants.find((entry) => entry.filter === selectedFilter);
  const sourceMaximum = Math.max(1, ...(variant?.sourceValues.map((entry) => Math.abs(entry.value)) ?? []));
  const formatter = useMemo(() => new Intl.NumberFormat(lang === 'es' ? 'es-ES' : 'en-US'), [lang]);

  return <div className="migration-showcase" lang={lang}>
    <a className="migration-skip" href="#migration-content">{t.destination}</a>
    <nav className="migration-nav" aria-label={t.nav}>
      <a className="migration-brand" href="https://dataviz.matiaschicao.cl/">DataVIZ</a>
      <div className="migration-nav-links">
        <a href={`/studio?lang=${lang}`}>{t.studio}</a><a href={`/dashboard?lang=${lang}`}>{t.dashboard}</a><a href={`/agents?lang=${lang}`}>{t.agents}</a>
      </div>
      <div className="migration-language" role="group" aria-label={t.language}>
        <button type="button" aria-pressed={lang === 'en'} onClick={() => setLang('en')}>EN</button>
        <button type="button" aria-pressed={lang === 'es'} onClick={() => setLang('es')}>ES</button>
      </div>
    </nav>
    <header className="migration-heading"><h1>{t.title}</h1><p>{t.intro}</p></header>
    {data === null ? (failed ? <section className="migration-message" role="alert">
      <p>{t.invalid}</p>
      <button type="button" onClick={() => setFallback(true)}>{t.recovery}</button>
    </section> : <MigrationBodySkeleton label={awaiting ? t.fetching : t.loading} />) : example && page && variant && <>
      <p className="migration-disclosure">{data.kind === 'synthetic_fixture' ? t.fixture : t.artifact}</p>
      <div className="migration-toolbar">
        <div className="migration-source-switch" role="group" aria-label={t.source}>
          {(['power-bi', 'tableau'] as const).map((id) => <button type="button" key={id} aria-pressed={source === id}
            onClick={() => { setSource(id); setPageId(''); setFilter(''); }}>{id === 'power-bi' ? 'Power BI' : 'Tableau'}</button>)}
        </div>
        <label>{t.page}<select id="migration-page" aria-label={t.page} value={page.id} onChange={(event) => setPageId(event.target.value)}>
          {example.pages.map((entry) => <option value={entry.id} key={entry.id}>{entry.title[lang]}</option>)}
        </select></label>
        <label>{example.filter.label[lang]}<select id="migration-region" aria-label={example.filter.label[lang]} value={selectedFilter} onChange={(event) => setFilter(event.target.value)}>
          {example.filter.options.map((option) => <option value={option.value} key={option.value}>{option.label[lang]}</option>)}
        </select></label>
        <button type="button" disabled={selectedFilter === example.filter.options[0].value} onClick={() => setFilter(example.filter.options[0].value)}>{t.reset}</button>
        <label className="migration-view-control">{t.view}<select value={focus ? 'destination' : 'compare'} onChange={(event) => setFocus(event.target.value === 'destination')}>
          <option value="compare">{t.compare}</option><option value="destination">{t.focus}</option>
        </select></label>
      </div>
      <main id="migration-content" tabIndex={-1}>
        <div className={`migration-comparison${focus ? ' migration-comparison--focus' : ''}`}>
          {!focus && <section className={`migration-source migration-source--${source}`} aria-labelledby="migration-source-heading">
            <header className="migration-panel-heading"><h2 id="migration-source-heading">{source === 'power-bi' ? 'Power BI' : 'Tableau'} <span>→</span></h2><p>{t.mock}</p></header>
            <div className="migration-source-report">
              <div className="migration-source-menubar">{source === 'power-bi' ? 'Power BI-style' : 'Tableau-style'} / {example.title[lang]}</div>
              <div className="migration-source-sheet">
                <h3>{page.title[lang]}</h3>
                <p className="migration-selection">{example.filter.label[lang]}: {example.filter.options.find((option) => option.value === selectedFilter)?.label[lang]}</p>
                <dl className="migration-source-total"><dt>{t.total}</dt><dd>{variant.sourceValues.length ? formatter.format(variant.sourceValues.reduce((sum, item) => sum + item.value, 0)) : '—'}</dd></dl>
                <table className="migration-source-values"><caption>{t.records}</caption><tbody>
                  {variant.sourceValues.map((item) => <tr key={item.label.en}><th scope="row">{item.label[lang]}</th><td>
                    <span className="migration-source-bar" style={{ width: `${Math.abs(item.value) / sourceMaximum * 100}%` }} />
                    <span>{formatter.format(item.value)}</span>
                  </td></tr>)}
                </tbody></table>
              </div>
              <div className="migration-source-page">{page.title[lang]}</div>
            </div>
          </section>}
          <section className="migration-destination" aria-labelledby="migration-destination-heading">
            <header className="migration-panel-heading"><h2 id="migration-destination-heading">{t.destination}</h2><p>{t.render}</p></header>
            <Destination variant={variant} width={page.width} height={page.height} locale={lang} />
          </section>
        </div>
        <p className="migration-artifact-description">{data.description[lang]}</p>
        <section className="migration-evidence" aria-labelledby="migration-evidence-heading">
          <h2 id="migration-evidence-heading">{t.evidence}</h2><p>{t.evidenceNote}</p>
          <div className="migration-table-scroll"><table><thead><tr><th scope="col">{t.dimension}</th><th scope="col">{t.verdict}</th><th scope="col">{t.detail}</th></tr></thead>
            <tbody>{example.evidence.map((check) => <tr key={check.dimension}>
              <th scope="row">{t[check.dimension]}</th><td data-verdict={check.status}>{t[check.status]}</td>
              <td>{check.detail[lang]}{check.reference ? <details><summary>{t.sourceRef}</summary><dl className="migration-reference">
                <dt>{t.sourceRef}</dt><dd>{check.reference.source}</dd><dt>{t.hash}</dt><dd><code>{check.reference.sha256}</code></dd>
                <dt>{t.timestamp}</dt><dd><time dateTime={check.reference.timestamp}>{check.reference.timestamp}</time></dd>
              </dl></details> : <span className="migration-no-evidence">{t.noEvidence}</span>}</td>
            </tr>)}</tbody>
          </table></div>
        </section>
        <section className="migration-mappings" aria-labelledby="migration-mappings-heading"><h2 id="migration-mappings-heading">{t.mappings}</h2>
          <p>{data.kind === 'synthetic_fixture' ? t.mappingNote : t.mappingArtifact}</p>
          <div className="migration-table-scroll"><table><thead><tr><th scope="col">{t.original}</th><th scope="col">{t.canonical}</th><th scope="col">{t.meaning}</th></tr></thead>
            <tbody>{example.mappings.map((mapping) => <tr key={`${mapping.kind}:${mapping.destination}`}><th scope="row"><span>{t[mapping.kind]}</span><code>{mapping.source}</code></th>
              <td><code>{mapping.destination}</code></td><td>{mapping.note[lang]}</td></tr>)}</tbody></table></div>
        </section>
      </main>
    </>}
    <footer className="migration-footer">{t.scope}</footer>
  </div>;
}

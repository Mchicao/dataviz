import { useEffect, useMemo, useState } from 'react';
import type { CSSProperties } from 'react';
import { renderPlan } from '../../visuals/base/registry';
import { ZoomableViewport } from '../../runtime/ZoomableViewport';
import { DemoNav } from '../DemoNav';
import { useDemoLang } from '../demoLang';
import { parseMigrationShowcase } from './artifact';
import type { MigrationExample, MigrationShowcaseArtifact } from './artifact';
import { syntheticMigrationFixture } from './fixture';
import { MigrationBodySkeleton } from './MigrationSkeleton';
import '../demos.css';
import './migration.css';

const COPY = {
  en: {
    skip: 'Skip to migration example',
    titleLead: 'Migrate from Power BI and Tableau',
    titleAccent: 'without starting over.',
    intro: 'Bring existing reports into DataVIZ or convert Tableau workbooks into Power BI projects—preserving semantic models, formulas, filters, and layout.',
    pathsLabel: 'Supported migration paths',
    paths: [
      {
        from: 'Power BI',
        to: 'DataVIZ',
        formats: '.pbix · .pbit · .pbip',
        detail: 'Imports tables, relationships, DAX measures, security roles, and visuals into an editable DataVIZ project.',
      },
      {
        from: 'Tableau',
        to: 'DataVIZ',
        formats: '.twb · .twbx',
        detail: 'Imports datasets, calculated fields, filters, and multi-page dashboards ready for viewers and agents.',
      },
      {
        from: 'Tableau',
        to: 'Power BI',
        formats: '.twb · .twbx → .pbip',
        detail: 'Converts Tableau workbooks into standard Power BI projects with semantic model, DAX measures, and charts.',
      },
    ],
    exampleHeading: 'Interactive example',
    exampleLead: 'Switch source platform, report page, and region filter to compare the imported report side by side.',
    source: 'Source platform',
    destination: 'DataVIZ',
    page: 'Report page',
    reset: 'Reset filters',
    compare: 'Side by side',
    focus: 'DataVIZ only',
    view: 'Comparison layout',
    fixture: 'Synthetic fallback demo — generated showcase data could not be loaded.',
    fetching: 'Loading migration example…',
    loading: 'Validating migration example…',
    invalid: 'The migration example could not be loaded. No migration output is shown.',
    recovery: 'Load synthetic fallback',
    mappings: 'Metrics, fields & filters',
    mappingsPowerBi: 'Power BI DAX expressions and filters translated into DataVIZ semantic references.',
    mappingsTableau: 'Tableau calculated fields and filters translated into DataVIZ semantic references.',
    sourcePowerBi: 'Power BI (DAX)',
    sourceTableau: 'Tableau',
    canonical: 'DataVIZ',
    meaning: 'Preserved behavior',
    total: 'Selected total',
    records: 'Category breakdown',
    metric: 'Metric',
    field: 'Field',
    filter: 'Filter',
    convertLead: 'Convert Tableau',
    convertAccent: 'to Power BI.',
    convertBody: 'For teams staying in Power BI, DataVIZ converts Tableau workbooks into standard .pbip projects—translating calculated fields into DAX measures alongside semantic models and report layouts.',
    convertTableCaption: 'Formula translation from the retail example',
    convertFrom: 'Tableau',
    convertTo: 'Power BI (DAX)',
    closingHeading: 'Continue in DataVIZ',
    openStudio: 'Open Dashboard Studio',
    viewDashboard: 'Explore live dashboards',
    backLanding: 'Read full migration overview',
    landingUrl: 'https://dataviz.matiaschicao.cl/migration/',
  },
  es: {
    skip: 'Ir al ejemplo de migración',
    titleLead: 'Migra desde Power BI y Tableau',
    titleAccent: 'sin empezar de cero.',
    intro: 'Lleva tus informes actuales a DataVIZ o convierte libros de Tableau en proyectos de Power BI, conservando modelos semánticos, fórmulas, filtros y diseño.',
    pathsLabel: 'Rutas de migración soportadas',
    paths: [
      {
        from: 'Power BI',
        to: 'DataVIZ',
        formats: '.pbix · .pbit · .pbip',
        detail: 'Importa tablas, relaciones, medidas DAX, roles de seguridad y visuales en un proyecto editable de DataVIZ.',
      },
      {
        from: 'Tableau',
        to: 'DataVIZ',
        formats: '.twb · .twbx',
        detail: 'Importa datos, campos calculados, filtros y dashboards multipágina listos para personas y agentes.',
      },
      {
        from: 'Tableau',
        to: 'Power BI',
        formats: '.twb · .twbx → .pbip',
        detail: 'Convierte libros de Tableau en proyectos estándar de Power BI con modelo semántico, medidas DAX y gráficos.',
      },
    ],
    exampleHeading: 'Ejemplo interactivo',
    exampleLead: 'Cambia la plataforma de origen, la página y el filtro de región para comparar el informe importado lado a lado.',
    source: 'Plataforma de origen',
    destination: 'DataVIZ',
    page: 'Página del informe',
    reset: 'Restablecer filtros',
    compare: 'Lado a lado',
    focus: 'Solo DataVIZ',
    view: 'Vista de comparación',
    fixture: 'Demo sintética de respaldo — no se pudo cargar el ejemplo generado.',
    fetching: 'Cargando ejemplo de migración…',
    loading: 'Validando ejemplo de migración…',
    invalid: 'No se pudo cargar el ejemplo de migración. No se muestra ningún resultado.',
    recovery: 'Cargar demo sintética',
    mappings: 'Métricas, campos y filtros',
    mappingsPowerBi: 'Medidas DAX y filtros de Power BI traducidos a referencias semánticas de DataVIZ.',
    mappingsTableau: 'Campos calculados y filtros de Tableau traducidos a referencias semánticas de DataVIZ.',
    sourcePowerBi: 'Power BI (DAX)',
    sourceTableau: 'Tableau',
    canonical: 'DataVIZ',
    meaning: 'Comportamiento conservado',
    total: 'Total seleccionado',
    records: 'Desglose por categoría',
    metric: 'Métrica',
    field: 'Campo',
    filter: 'Filtro',
    convertLead: 'Convierte Tableau',
    convertAccent: 'a Power BI.',
    convertBody: 'Para equipos que continúan en Power BI, DataVIZ convierte libros de Tableau en proyectos estándar .pbip, traduciendo campos calculados a medidas DAX junto con el modelo semántico y los gráficos.',
    convertTableCaption: 'Traducción de fórmulas del ejemplo comercial',
    convertFrom: 'Tableau',
    convertTo: 'Power BI (DAX)',
    closingHeading: 'Continúa en DataVIZ',
    openStudio: 'Abrir creador de dashboards',
    viewDashboard: 'Explorar dashboards',
    backLanding: 'Ver resumen completo de migración',
    landingUrl: 'https://dataviz.matiaschicao.cl/es/migracion/',
  },
} as const;

export interface MigrationShowcaseProps {
  artifact?: unknown;
  loading?: boolean;
}

function ArrowIcon({ className }: { className?: string }) {
  return (
    <svg className={className} viewBox="0 0 20 20" fill="none" aria-hidden="true">
      <path d="M4 10h11m-4-4 4 4-4 4" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

function Destination({ variant, width = 1200, height = 760, locale }: {
  variant: MigrationExample['pages'][number]['variants'][number]; width?: number; height?: number; locale: 'en' | 'es';
}) {
  const elements = useMemo(() => renderPlan(variant.runtime.plan, variant.runtime.results), [variant.runtime]);
  return (
    <ZoomableViewport width={width} height={height} locale={locale}>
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
    </ZoomableViewport>
  );
}

export default function MigrationShowcase({ artifact = syntheticMigrationFixture, loading = false }: MigrationShowcaseProps) {
  const [lang] = useDemoLang();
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
  const formatter = useMemo(() => new Intl.NumberFormat(lang === 'es' ? 'es-CL' : 'en-US'), [lang]);

  const tableauToPowerBi = useMemo(() => {
    const tableau = data?.examples.find((entry) => entry.id === 'tableau');
    const powerBi = data?.examples.find((entry) => entry.id === 'power-bi');
    if (!tableau || !powerBi) { return []; }
    const powerBiByDestination = new Map(powerBi.mappings.map((item) => [item.destination, item]));
    return tableau.mappings.flatMap((item) => {
      const match = powerBiByDestination.get(item.destination);
      return match ? [{ kind: item.kind, destination: item.destination, tableau: item.source, powerBi: match.source, note: item.note }] : [];
    });
  }, [data]);

  const selectedFilterLabel = example?.filter.options.find((option) => option.value === selectedFilter)?.label[lang];

  return (
    <div className="migration-showcase" lang={lang}>
      <a className="migration-skip" href="#migration-content">{t.skip}</a>
      <DemoNav current="migration" />

      <header className="migration-hero">
        <div className="migration-container migration-hero-grid">
          <div className="migration-hero-copy">
            <h1>
              {t.titleLead}
              <span className="migration-serif">{t.titleAccent}</span>
            </h1>
            <p className="migration-lede">{t.intro}</p>
          </div>
          <ul className="migration-paths" aria-label={t.pathsLabel}>
            {t.paths.map((path) => (
              <li key={`${path.from}-${path.to}`} className="migration-path">
                <div className="migration-path-head">
                  <h2>
                    <span>{path.from}</span>
                    <ArrowIcon className="migration-inline-arrow" />
                    <span>{path.to}</span>
                  </h2>
                  <span className="migration-formats">{path.formats}</span>
                </div>
                <p>{path.detail}</p>
              </li>
            ))}
          </ul>
        </div>
      </header>

      {data === null ? (
        failed ? (
          <section className="migration-container migration-message" role="alert">
            <p>{t.invalid}</p>
            <button type="button" className="migration-btn-primary" onClick={() => setFallback(true)}>{t.recovery}</button>
          </section>
        ) : (
          <MigrationBodySkeleton label={awaiting ? t.fetching : t.loading} />
        )
      ) : example && page && variant && (
        <main id="migration-content" tabIndex={-1}>
          <section className="migration-container migration-demo-section" aria-labelledby="migration-example-heading">
            <div className="migration-section-head">
              <div>
                <h2 id="migration-example-heading">{t.exampleHeading}</h2>
                <p>{t.exampleLead}</p>
              </div>
              {data.kind === 'synthetic_fixture' && (
                <p className="migration-fallback-note" role="status">{t.fixture}</p>
              )}
            </div>

            <div className="migration-toolbar">
              <div className="migration-segment" role="group" aria-label={t.source}>
                {(['power-bi', 'tableau'] as const).map((id) => (
                  <button
                    type="button"
                    key={id}
                    aria-pressed={source === id}
                    onClick={() => { setSource(id); setPageId(''); setFilter(''); }}
                  >
                    {id === 'power-bi' ? 'Power BI' : 'Tableau'}
                  </button>
                ))}
              </div>

              <div className="migration-select-group">
                <label className="migration-select-field">
                  <span>{t.page}</span>
                  <select id="migration-page" aria-label={t.page} value={page.id} onChange={(event) => setPageId(event.target.value)}>
                    {example.pages.map((entry) => <option value={entry.id} key={entry.id}>{entry.title[lang]}</option>)}
                  </select>
                </label>

                <label className="migration-select-field">
                  <span>{example.filter.label[lang]}</span>
                  <select id="migration-region" aria-label={example.filter.label[lang]} value={selectedFilter} onChange={(event) => setFilter(event.target.value)}>
                    {example.filter.options.map((option) => <option value={option.value} key={option.value}>{option.label[lang]}</option>)}
                  </select>
                </label>

                <button
                  type="button"
                  className="migration-reset-btn"
                  disabled={selectedFilter === example.filter.options[0].value}
                  onClick={() => setFilter(example.filter.options[0].value)}
                >
                  {t.reset}
                </button>
              </div>

              <div className="migration-segment migration-view-toggle" role="group" aria-label={t.view}>
                <button type="button" aria-pressed={!focus} onClick={() => setFocus(false)}>{t.compare}</button>
                <button type="button" aria-pressed={focus} onClick={() => setFocus(true)}>{t.focus}</button>
              </div>
            </div>

            <div className={`migration-comparison${focus ? ' migration-comparison--focus' : ''}`}>
              {!focus && (
                <section className={`migration-panel migration-source migration-source--${source}`} aria-labelledby="migration-source-heading">
                  <header className="migration-panel-heading">
                    <h3 id="migration-source-heading">{source === 'power-bi' ? 'Power BI' : 'Tableau'}</h3>
                    <span className="migration-panel-format">{source === 'power-bi' ? '.pbip' : '.twb'}</span>
                  </header>
                  <div className="migration-source-report">
                    <div className="migration-source-menubar">{example.title[lang]}</div>
                    <div className="migration-source-sheet">
                      <div className="migration-source-sheet-head">
                        <h4>{page.title[lang]}</h4>
                        <p className="migration-selection">{example.filter.label[lang]}: <strong>{selectedFilterLabel}</strong></p>
                      </div>
                      <dl className="migration-source-total">
                        <dt>{t.total}</dt>
                        <dd>{variant.sourceValues.length ? formatter.format(variant.sourceValues.reduce((sum, item) => sum + item.value, 0)) : '—'}</dd>
                      </dl>
                      <table className="migration-source-values">
                        <caption>{t.records}</caption>
                        <tbody>
                          {variant.sourceValues.map((item) => (
                            <tr key={item.label.en}>
                              <th scope="row">{item.label[lang]}</th>
                              <td>
                                <span className="migration-source-bar" style={{ width: `${Math.abs(item.value) / sourceMaximum * 100}%` }} />
                                <span>{formatter.format(item.value)}</span>
                              </td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                    <div className="migration-source-page">{page.title[lang]}</div>
                  </div>
                </section>
              )}

              <section className="migration-panel migration-destination" aria-labelledby="migration-destination-heading">
                <header className="migration-panel-heading">
                  <h3 id="migration-destination-heading">{t.destination}</h3>
                </header>
                <Destination variant={variant} width={page.width} height={page.height} locale={lang} />
              </section>
            </div>
          </section>

          <section className="migration-container migration-mappings" aria-labelledby="migration-mappings-heading">
            <div className="migration-section-head">
              <div>
                <h2 id="migration-mappings-heading">{t.mappings}</h2>
                <p>{source === 'power-bi' ? t.mappingsPowerBi : t.mappingsTableau}</p>
              </div>
            </div>
            <div className="migration-table-scroll">
              <table className="migration-translation-table">
                <thead>
                  <tr>
                    <th scope="col">{source === 'power-bi' ? t.sourcePowerBi : t.sourceTableau}</th>
                    <th scope="col" className="migration-arrow-col" aria-hidden="true" />
                    <th scope="col">{t.canonical}</th>
                    <th scope="col">{t.meaning}</th>
                  </tr>
                </thead>
                <tbody>
                  {example.mappings.map((mapping) => (
                    <tr key={`${mapping.kind}:${mapping.destination}`}>
                      <th scope="row">
                        <span className="migration-kind-label">{t[mapping.kind]}</span>
                        <code className="migration-code migration-code--source">{mapping.source}</code>
                      </th>
                      <td className="migration-arrow-col" aria-hidden="true">
                        <ArrowIcon className="migration-table-arrow" />
                      </td>
                      <td>
                        <code className="migration-code migration-code--dest">{mapping.destination}</code>
                      </td>
                      <td className="migration-note-col">{mapping.note[lang]}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </section>

          {tableauToPowerBi.length > 0 && (
            <section className="migration-convert-band" aria-labelledby="migration-convert-heading">
              <div className="migration-container migration-convert-grid">
                <div className="migration-convert-copy">
                  <h2 id="migration-convert-heading">
                    {t.convertLead}
                    <em className="migration-serif">{t.convertAccent}</em>
                  </h2>
                  <p>{t.convertBody}</p>
                  <div className="migration-convert-flow" aria-hidden="true">
                    <span className="migration-file-pill">Tableau <b>.twb / .twbx</b></span>
                    <ArrowIcon className="migration-flow-arrow" />
                    <span className="migration-file-pill migration-file-pill--out">Power BI <b>.pbip</b></span>
                  </div>
                </div>
                <div className="migration-convert-table-wrap">
                  <table className="migration-convert-table">
                    <caption>{t.convertTableCaption}</caption>
                    <thead>
                      <tr>
                        <th scope="col">{t.convertFrom}</th>
                        <th scope="col" className="migration-arrow-col" aria-hidden="true" />
                        <th scope="col">{t.convertTo}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {tableauToPowerBi.map((row) => (
                        <tr key={row.destination}>
                          <th scope="row">
                            <span className="migration-kind-label">{t[row.kind]}</span>
                            <code className="migration-code migration-code--dark-source">{row.tableau}</code>
                          </th>
                          <td className="migration-arrow-col" aria-hidden="true">
                            <ArrowIcon className="migration-table-arrow" />
                          </td>
                          <td>
                            <code className="migration-code migration-code--dark-dest">{row.powerBi}</code>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </div>
            </section>
          )}
        </main>
      )}

      <footer className="migration-footer">
        <div className="migration-container migration-footer-inner">
          <h2>{t.closingHeading}</h2>
          <div className="migration-footer-actions">
            <a className="migration-btn-primary" href={`/studio?lang=${lang}`}>{t.openStudio}</a>
            <a className="migration-btn-quiet" href={`/dashboard?lang=${lang}`}>{t.viewDashboard}</a>
            <a className="migration-footer-link" href={t.landingUrl}>{t.backLanding}</a>
          </div>
        </div>
      </footer>
    </div>
  );
}

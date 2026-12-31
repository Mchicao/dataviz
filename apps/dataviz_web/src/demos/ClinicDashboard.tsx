import { useEffect, useMemo, useState, useSyncExternalStore } from 'react';
import type { MouseEvent } from 'react';
import App from '../app';
import renderer from '../report/renderer';
import { ZoomableViewport } from '../runtime/ZoomableViewport';
import { canZoom, ChartZoom } from './ChartZoom';
import type { ZoomTarget } from './ChartZoom';
import { createClinicShowcase } from './clinicShowcase';
import { clinicLabels, MONTHS } from './clinicData';
import type { ClinicLang } from './clinicData';
import { DemoNav } from './DemoNav';
import { useDemoLang, DEMO_TEXTS } from './demoLang';
import { createFinanceShowcase, financeFilters } from './financeShowcase';
import { createLogisticsShowcase, logisticsFilters } from './logisticsShowcase';
import { createProcurementShowcase, procurementFilters } from './procurementShowcase';
import { SHOWCASE_CANVAS } from './showcaseSheet';
import './demos.css';
import './clinicDashboard.css';

const narrow = window.matchMedia('(max-width: 700px)');
function subscribeToWidth(change: () => void) {
  narrow.addEventListener('change', change);
  return () => narrow.removeEventListener('change', change);
}

const monthLabels = (lang: ClinicLang) => DEMO_TEXTS[lang].months.map((name) => `${name} 2026`);
const executiveFilters = (lang: ClinicLang) => [
  { all: DEMO_TEXTS[lang].all_branches, icon: 'pin', label: DEMO_TEXTS[lang].branch_label, options: clinicLabels(lang).branches },
  { all: DEMO_TEXTS[lang].all_period, icon: 'calendar', label: DEMO_TEXTS[lang].period_label, options: monthLabels(lang) },
] as const;

const VIEWS = {
  executive: {
    create: (lang: ClinicLang, [branch, month]: readonly string[], compact: boolean) => createClinicShowcase(lang, {
      branch: branch && clinicLabels(lang).branches[Number(branch)], compact, month: month && MONTHS[Number(month)],
    }),
    filters: executiveFilters,
    period: (lang: ClinicLang, [, month]: readonly string[]) => month ? monthLabels(lang)[Number(month)] : DEMO_TEXTS[lang].full_period,
  },
  finance: { create: createFinanceShowcase, filters: financeFilters, period: (lang: ClinicLang) => DEMO_TEXTS[lang].finance_period },
  logistics: { create: createLogisticsShowcase, filters: logisticsFilters, period: (lang: ClinicLang) => DEMO_TEXTS[lang].logistics_period },
  procurement: { create: createProcurementShowcase, filters: procurementFilters, period: (lang: ClinicLang) => DEMO_TEXTS[lang].procurement_period },
};
type ViewName = keyof typeof VIEWS;
const VIEW_NAMES = Object.keys(VIEWS) as ViewName[];

const ICONS = {
  calendar: <><rect x="3" y="5" width="18" height="16" rx="3" /><path d="M3 10h18M8 3v4m8-4v4" /></>,
  layers: <path d="m12 3 9 5-9 5-9-5 9-5Zm-9 9.5 9 5 9-5M3 17l9 5 9-5" />,
  people: <><circle cx="9" cy="8" r="3.5" /><path d="M2.5 20a6.5 6.5 0 0 1 13 0M16 4.8a3.5 3.5 0 0 1 0 6.4M18 14.2a6.5 6.5 0 0 1 3.5 5.8" /></>,
  pin: <><path d="M20 10c0 5-8 12-8 12S4 15 4 10a8 8 0 1 1 16 0Z" /><circle cx="12" cy="10" r="2.75" /></>,
  tag: <><path d="M3 12V4a1 1 0 0 1 1-1h8l9 9-9 9-9-9Z" /><circle cx="8" cy="8" r="1.5" /></>,
};

const requestedView = () => {
  const query = new URL(window.location.href).searchParams;
  return { embedded: query.has('embed'), name: VIEW_NAMES.find((view) => view === query.get('view')) ?? 'executive' };
};

export default function ClinicDashboard() {
  const [lang] = useDemoLang();
  const t = DEMO_TEXTS[lang];
  const [{ embedded, name }, setView] = useState(requestedView);
  const view = VIEWS[name];
  const [selected, setSelected] = useState<readonly string[]>(['', '']);
  const [zoomed, setZoomed] = useState<ZoomTarget>();
  const show = (next: ViewName) => {
    setView({ embedded, name: next });
    setSelected(['', '']);
  };
  const openTab = (event: MouseEvent, next: ViewName) => {
    if (!embedded || event.ctrlKey || event.metaKey || event.shiftKey) {return;}
    event.preventDefault();
    show(next);
  };
  const zoomInto = ({ clientX, clientY, target }: MouseEvent) => {
    const chart = target instanceof Element ? target.closest<HTMLElement>('article[data-visual]') : null;
    if (!chart?.dataset.visual || !canZoom(chart.dataset.visualKind)) {return;}
    const box = chart.getBoundingClientRect();
    setZoomed({ across: (clientX - box.left) / box.width, down: (clientY - box.top) / box.height, name: chart.dataset.visual });
    if (embedded) {window.parent.postMessage('dataviz-dashboard-zoomed', '*');}
  };
  useEffect(() => {
    if (!embedded) {return;}
    const move = ({ data, source }: MessageEvent) => {
      const offset = data === 'dataviz-dashboard-next' ? 1 : data === 'dataviz-dashboard-previous' ? -1 : 0;
      if (!offset || source !== window.parent) {return;}
      setView((view) => ({ ...view, name: VIEW_NAMES[(VIEW_NAMES.indexOf(view.name) + offset + VIEW_NAMES.length) % VIEW_NAMES.length] }));
      setSelected(['', '']);
      setZoomed(undefined);
    };
    window.addEventListener('message', move);
    window.parent.postMessage('dataviz-dashboard-ready', '*');
    return () => window.removeEventListener('message', move);
  }, [embedded]);
  const compact = useSyncExternalStore(subscribeToWidth, () => narrow.matches);
  const payload = useMemo(() => view.create(lang, selected, compact), [lang, view, selected, compact]);

  return (
    <div className={`demo-dashboard clinic-report${embedded ? ' report-embed' : ''}`} data-view={name}>
      {!embedded && <DemoNav current="dashboard" />}
      <header className="demo-dashboard-heading">
        <div>
          <div className="report-title">
            <h1>{t.clinic_title}</h1>
            <nav aria-label={t.views_label}>
              {VIEW_NAMES.map((item) => <a aria-current={item === name ? 'page' : undefined} href={`/dashboard?view=${item}`} key={item} onClick={(event) => openTab(event, item)}>{t.views[item]}</a>)}
            </nav>
          </div>
          <p>{t.view_subtitles[name]}<span>{view.period(lang, selected)}</span></p>
        </div>
        <div className="demo-filters">
          {view.filters(lang).map(({ all, icon, label, options }, index) => (
            <label key={label}>
              <svg viewBox="0 0 24 24" aria-hidden="true">{ICONS[icon]}</svg>
              <select aria-label={label} value={selected[index]} onChange={(event) => setSelected(selected.map((value, position) => (position === index ? event.target.value : value)))}>
                <option value="">{all}</option>
                {options.map((option, value) => <option key={option} value={value}>{option}</option>)}
              </select>
            </label>
          ))}
        </div>
      </header>
      <main className="demo-dashboard-body" onClick={zoomInto}>
        <ZoomableViewport {...SHOWCASE_CANVAS} locale={lang}>
          <App key={name} initialPayload={payload} locale={lang} renderer={renderer} />
        </ZoomableViewport>
      </main>
      {zoomed && <ChartZoom lang={lang} onClose={() => setZoomed(undefined)} payload={payload} target={zoomed} />}
    </div>
  );
}

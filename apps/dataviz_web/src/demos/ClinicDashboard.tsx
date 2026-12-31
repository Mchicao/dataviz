import { useMemo, useState, useSyncExternalStore } from 'react';
import App from '../app';
import renderer from '../report/renderer';
import { ZoomableViewport } from '../runtime/ZoomableViewport';
import { createClinicShowcase, SHOWCASE_CANVAS } from './clinicShowcase';
import { clinicLabels, MONTHS } from './clinicData';
import { DemoNav } from './DemoNav';
import { useDemoLang, DEMO_TEXTS } from './demoLang';
import './demos.css';
import './clinicDashboard.css';

const narrow = window.matchMedia('(max-width: 700px)');
function subscribeToWidth(change: () => void) {
  narrow.addEventListener('change', change);
  return () => narrow.removeEventListener('change', change);
}

export default function ClinicDashboard() {
  const [lang] = useDemoLang();
  const t = DEMO_TEXTS[lang];
  const [branch, setBranch] = useState('');
  const [month, setMonth] = useState('');
  const compact = useSyncExternalStore(subscribeToWidth, () => narrow.matches);
  const labels = clinicLabels(lang);
  const payload = useMemo(() => createClinicShowcase(lang, { branch: branch && labels.branches[Number(branch)], compact, month }), [lang, labels, branch, compact, month]);
  const months = MONTHS.map((key, index) => ({ key, label: `${t.months[index]} 2026` }));
  const period = months.find(({ key }) => key === month)?.label ?? t.full_period;

  return (
    <div className="demo-dashboard clinic-report">
      <DemoNav current="dashboard" />
      <header className="demo-dashboard-heading">
        <div>
          <h1>{t.clinic_title}</h1>
          <p>{t.dashboard_subtitle}<span>{period}</span></p>
        </div>
        <div className="demo-filters">
          <label>
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <path d="M20 10c0 5-8 12-8 12S4 15 4 10a8 8 0 1 1 16 0Z" />
              <circle cx="12" cy="10" r="2.75" />
            </svg>
            <select aria-label={t.branch_label} value={branch} onChange={(event) => setBranch(event.target.value)}>
              <option value="">{t.all_branches}</option>
              {labels.branches.map((name, index) => <option key={name} value={index}>{name}</option>)}
            </select>
          </label>
          <label>
            <svg viewBox="0 0 24 24" aria-hidden="true">
              <rect x="3" y="5" width="18" height="16" rx="3" />
              <path d="M3 10h18M8 3v4m8-4v4" />
            </svg>
            <select aria-label={t.period_label} value={month} onChange={(event) => setMonth(event.target.value)}>
              <option value="">{t.all_period}</option>
              {months.map(({ key, label }) => <option key={key} value={key}>{label}</option>)}
            </select>
          </label>
        </div>
      </header>
      <main className="demo-dashboard-body">
        <ZoomableViewport {...SHOWCASE_CANVAS} locale={lang}>
          <App initialPayload={payload} locale={lang} renderer={renderer} />
        </ZoomableViewport>
      </main>
    </div>
  );
}

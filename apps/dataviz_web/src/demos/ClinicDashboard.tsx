import { useMemo, useState } from 'react';
import { RENDER_PLAN_SCHEMA_VERSION } from '../runtime/types';
import type { RuntimePayload } from '../runtime/client';
import App from '../app';
import renderer from '../report/renderer';
import { ZoomableViewport } from '../runtime/ZoomableViewport';
import { createClinicDemo } from '../authoring/clinicDemo';
import { previewResultsFor } from '../authoring/preview';
import { renderPlanForPresentation } from '../authoring/presentationPlan';
import { clinicLabels, MONTHS, DEMO_VERSION } from './clinicData';
import { DemoNav } from './DemoNav';
import { useDemoLang, DEMO_TEXTS } from './demoLang';
import './demos.css';

export default function ClinicDashboard() {
  const [lang] = useDemoLang();
  const t = DEMO_TEXTS[lang];
  const [branch, setBranch] = useState('');
  const [month, setMonth] = useState('');
  const labels = clinicLabels(lang);
  const demo = useMemo(() => createClinicDemo(lang), [lang]);
  const payload = useMemo<RuntimePayload>(() => {
    const dataset = { ...demo.dataset, rows: demo.dataset.rows.filter((row) => (branch === '' || row[labels.fields.branch] === labels.branches[Number(branch)])
      && (!month || String(row[labels.fields.date]).startsWith(month))) };
    const version = demo.document.versions[0];
    return { plan: { ...renderPlanForPresentation(version.presentation, version.model), schema_version: RENDER_PLAN_SCHEMA_VERSION },
      results: previewResultsFor(version.presentation.visuals, dataset, version.model, version.presentation_ir.pages[0]?.page_id) };
  }, [demo, labels, branch, month]);

  return (
    <div className="demo-dashboard">
      <DemoNav current="dashboard" />
      <header className="demo-dashboard-heading">
        <div>
          <h1>{t.clinic_title}</h1>
          <p>{t.dashboard_subtitle}</p>
        </div>
        <div className="demo-filters">
          <label>
            {t.branch_label}
            <select value={branch} onChange={(event) => setBranch(event.target.value)}>
              <option value="">{t.all_branches}</option>
              {labels.branches.map((name, index) => <option key={name} value={index}>{name}</option>)}
            </select>
          </label>
          <label>
            {t.period_label}
            <select value={month} onChange={(event) => setMonth(event.target.value)}>
              <option value="">{t.all_period}</option>
              {MONTHS.map((name, index) => (
                <option key={name} value={name}>{t.months[index]}</option>
              ))}
            </select>
          </label>
        </div>
      </header>
      <main className="demo-dashboard-body">
        <ZoomableViewport {...demo.document.versions[0].presentation.canvas} locale={lang}>
          <App initialPayload={payload} locale={lang} renderer={renderer} />
        </ZoomableViewport>
      </main>
      <footer className="demo-dashboard-footer">
        <p>{t.snapshot_tag} v{DEMO_VERSION} · {t.snapshot_note}</p>
      </footer>
    </div>
  );
}

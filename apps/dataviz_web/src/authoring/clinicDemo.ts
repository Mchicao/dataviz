import { datasetFingerprint } from './dataset';
import { semanticModelForDataset } from './csv';
import { clinicLabels, createClinicDataset } from '../demos/clinicData';
import type { ClinicLang } from '../demos/clinicData';
import { createVisual } from './seed';
import { initDocument } from './versioning';

export const CLINIC_STORAGE_KEY = 'dataviz.clinic-x.v3';
export const clinicStorageKey = (lang: ClinicLang) => `dataviz.clinic-x.v5.${lang}`;

const COPY = {
  en: {
    title: 'Demo Clinic', description: 'Demo Clinic: fictional operations generated from scratch, with no personal or client data.', message: 'Fictional Demo Clinic demo',
    names: ['Visits', 'Cancellations', 'Revenue', 'Specialties', 'Branches', 'Trend', 'Distribution'],
    attended: 'Attended', cancelled: 'Cancelled', revenue: 'Simulated revenue (USD)', bySpecialty: 'Visits by specialty', byBranch: 'Visits by branch', daily: 'Daily visits',
  },
  es: {
    title: 'Clínica Demo', description: 'Clínica Demo: operaciones ficticias generadas desde cero, sin datos personales ni de clientes.', message: 'Demo ficticia de Clínica Demo',
    names: ['Atenciones', 'Cancelaciones', 'Ingresos', 'Especialidades', 'Sedes', 'Evolucion', 'Distribucion'],
    attended: 'Atenciones', cancelled: 'Cancelaciones', revenue: 'Ingresos ficticios (USD)', bySpecialty: 'Atenciones por especialidad', byBranch: 'Atenciones por sede', daily: 'Atenciones diarias',
  },
} as const;

export function createClinicDemo(lang: ClinicLang = 'es') {
  const dataset = createClinicDataset(lang);
  const f = clinicLabels(lang).fields;
  const c = COPY[lang];
  const attended = `measure:Sum_${f.attended}`;
  const model = semanticModelForDataset(dataset);
  model.description = c.description;
  const visuals = [
    createVisual('card', 0, { name: c.names[0], title: c.attended,
      data_roles: { value: attended },
      geometry: { x: 24, y: 24, width: 368, height: 130 } }),
    createVisual('card', 1, { name: c.names[1], title: c.cancelled,
      data_roles: { value: `measure:Sum_${f.cancelled}` },
      geometry: { x: 416, y: 24, width: 368, height: 130 } }),
    createVisual('card', 2, { name: c.names[2], title: c.revenue,
      data_roles: { value: `measure:Sum_${f.revenue}` },
      geometry: { x: 808, y: 24, width: 368, height: 130 } }),
    createVisual('bar', 3, { name: c.names[3], title: c.bySpecialty,
      data_roles: { category: `field:${f.specialty}`, value: attended },
      geometry: { x: 24, y: 178, width: 564, height: 260 } }),
    createVisual('column', 4, { name: c.names[4], title: c.byBranch,
      data_roles: { category: `field:${f.branch}`, value: attended },
      geometry: { x: 612, y: 178, width: 564, height: 260 } }),
    createVisual('line', 5, { name: c.names[5], title: c.daily,
      data_roles: { category: `field:${f.date}`, value: attended },
      geometry: { x: 24, y: 462, width: 740, height: 274 } }),
    createVisual('donut', 6, { name: c.names[6], title: c.byBranch,
      data_roles: { category: `field:${f.branch}`, value: attended },
      geometry: { x: 788, y: 462, width: 388, height: 274 } }),
  ];
  const document = initDocument(model, {
    doc_id: 'clinica-x', message: c.message, visuals,
  });
  document.versions[0].dataset_fingerprint = datasetFingerprint(dataset);
  document.versions[0].presentation_ir.title = c.title;
  return { dataset, document };
}

import { parseLocalCsv } from '../authoring/csv';

export const DEMO_PERIOD = "2026-01-01 / 2026-03-31";
export const DEMO_VERSION = "demo-clinic-2026-q1-v4";
export const BRANCHES = ["Norte", "Centro", "Sur"] as const;
export const MONTHS = ["2026-01", "2026-02", "2026-03"] as const;

export type ClinicLang = 'en' | 'es';
const CLINIC_LABELS = {
  en: {
    fields: { date: 'Date', branch: 'Branch', specialty: 'Specialty', capacity: 'Capacity', scheduled: 'Scheduled', attended: 'Attended', cancelled: 'Cancelled', revenue: 'Revenue' },
    branches: ['North', 'Central', 'South'], specialties: ['General medicine', 'Cardiology', 'Dermatology', 'Ophthalmology'],
  },
  es: {
    fields: { date: 'Fecha', branch: 'Sede', specialty: 'Especialidad', capacity: 'Capacidad', scheduled: 'Agendadas', attended: 'Atendidas', cancelled: 'Canceladas', revenue: 'Ingresos' },
    branches: ['Norte', 'Centro', 'Sur'], specialties: ['Medicina general', 'Cardiología', 'Dermatología', 'Oftalmología'],
  },
} as const;
export const clinicLabels = (lang: ClinicLang) => CLINIC_LABELS[lang];

export function createSeededRandom(seed: number) {
  let s = seed;
  return () => {
    s += 0x6D2B79F5;
    let t = Math.imul(s ^ (s >>> 15), s | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export function createClinicDataset(lang: ClinicLang = 'es') {
  const labels = clinicLabels(lang);
  const f = labels.fields;
  const rng = createSeededRandom(20260101);
  const rows = [[f.date, f.branch, f.specialty, f.capacity, f.scheduled, f.attended, f.cancelled, f.revenue].join(',')];
  const specialties = labels.specialties;
  const branchWeights = [0.95, 1.6, 0.55];
  const specialtyWeights = [1.6, 1.05, 0.75, 0.6];
  const tariffs = [45, 110, 85, 78];
  const weekdayDemand = [
    [0.04, 1.2, 1.1, 1.02, 0.98, 0.92, 0.42],
    [0, 1.12, 1.2, 1.06, 1.1, 0.8, 0.12],
    [0, 0.86, 0.98, 1.16, 1.02, 1.14, 0.48],
    [0, 1.02, 0.84, 1.18, 0.92, 1.04, 0.2],
  ];
  const weeklySeason = [0.7, 0.8, 0.9, 0.95, 0.91, 0.84, 0.78, 0.82, 0.93, 1.02, 1.07, 1.03, 1.1, 1.08];

  for (let day = 0; day < 90; day += 1) {
    const date = new Date(Date.UTC(2026, 0, day + 1)).toISOString().slice(0, 10);
    const dow = (day + 4) % 7;
    const week = Math.floor(day / 7);
    const season = weeklySeason[week] + (weeklySeason[week + 1] - weeklySeason[week]) * (day % 7) / 7;
    const dayDemand = (day === 0 ? 0 : day === 1 ? 0.6 : 1) * season * (0.86 + rng() * 0.28);

    for (let branch = 0; branch < 3; branch += 1) {
      for (let specialty = 0; specialty < specialties.length; specialty += 1) {
        const baseSlots = 48;
        const capacity = Math.max(12, Math.round(baseSlots * branchWeights[branch] * specialtyWeights[specialty]));
        const slotNoise = 0.88 + rng() * 0.24;
        const demand = capacity * 0.66 * weekdayDemand[specialty][dow] * dayDemand * slotNoise;
        const scheduled = Math.min(capacity, Math.max(0, Math.round(demand)));
        const cancelRate = 0.06 + rng() * 0.05;
        const cancelled = Math.min(scheduled, Math.round(scheduled * cancelRate));
        const attended = scheduled - cancelled;
        const income = attended * tariffs[specialty];

        rows.push([date, labels.branches[branch], specialties[specialty], capacity, scheduled,
          attended, cancelled, income].join(","));
      }
    }
  }
  const dataset = parseLocalCsv(rows.join("\n"), "demo_clinic.csv");
  dataset.imported_at = "2026-01-01T00:00:00.000Z";
  return dataset;
}

export function createEmergencyRows() {
  return Array.from({ length: 90 * 3 * 3 }, (_, index) => {
    const day = Math.floor(index / 9);
    const branch = Math.floor(index % 9 / 3);
    const priority = index % 3;
    const visits = 12 + (day * 7 + branch * 5 + priority * 3) % 24;
    const wait = 8 + priority * 18 + (day + branch) % 12;
    return { date: new Date(Date.UTC(2026, 0, day + 1)).toISOString().slice(0, 10),
      branch: BRANCHES[branch], priority: ["Alta", "Media", "Baja"][priority],
      visits, wait_minutes_total: visits * wait, admitted: Math.floor(visits / (8 + priority * 4)) };
  });
}

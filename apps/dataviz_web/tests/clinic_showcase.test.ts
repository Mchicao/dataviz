import { expect, test } from 'vitest';
import { clinicLabels, createClinicDataset } from '../src/demos/clinicData';
import { createClinicShowcase } from '../src/demos/clinicShowcase';
import type { ClinicFilter } from '../src/demos/clinicShowcase';

const totalOf = (values: unknown) => (values as (number | null)[]).reduce<number>((total, value) => total + (value ?? 0), 0);

function expectedTotals(lang: 'en' | 'es', { branch, month }: ClinicFilter) {
  const { fields } = clinicLabels(lang);
  const rows = createClinicDataset(lang).rows.filter((row) => (!branch || row[fields.branch] === branch) && (!month || String(row[fields.date]).startsWith(month)));
  const sum = (field: string) => rows.reduce((total, row) => total + Number(row[field]), 0);
  return { attended: sum(fields.attended), cancelled: sum(fields.cancelled), capacity: sum(fields.capacity), revenue: sum(fields.revenue), scheduled: sum(fields.scheduled) };
}

test.each([
  ['en', {}, 'measure:Visits', 'measure:Revenue, US dollars'],
  ['es', {}, 'measure:Atenciones', 'measure:Ingresos, dólares'],
  ['en', { branch: 'South' }, 'measure:Visits', 'measure:Revenue, US dollars'],
  ['en', { month: '2026-02' }, 'measure:Visits', 'measure:Revenue, US dollars'],
  ['es', { branch: 'Norte', month: '2026-03' }, 'measure:Atenciones', 'measure:Ingresos, dólares'],
] as const)('every clinic dashboard visual adds up to the filtered data (%s, %j)', (lang, filter, visits, revenue) => {
  const { visuals } = createClinicShowcase(lang, filter).results;
  const revenueByField = `measure:${clinicLabels(lang).fields.revenue}`;
  const expected = expectedTotals(lang, filter);
  expect(visuals['kpi-0'][revenue]).toBe(expected.revenue);
  expect(visuals['kpi-1'][visits]).toBe(expected.attended);
  expect(Object.values(visuals['kpi-2'])[0]).toBe(expected.attended / expected.capacity);
  expect(Object.values(visuals['kpi-3'])[0]).toBe(expected.cancelled / expected.scheduled);
  expect(totalOf(visuals.trend[visits])).toBe(expected.attended);
  expect(totalOf(visuals.mix[revenueByField])).toBe(expected.revenue);
  expect(totalOf(visuals.months[revenue])).toBe(expected.revenue);
});

test('capacity used is read from the matching weekday', () => {
  const { fields } = clinicLabels('en');
  const { load } = createClinicShowcase('en', { month: '2026-03' }).results.visuals;
  const mondays = ['2026-03-02', '2026-03-09', '2026-03-16', '2026-03-23', '2026-03-30'];
  const rows = createClinicDataset('en').rows.filter((row) => mondays.includes(String(row[fields.date])));
  const sum = (field: string) => rows.reduce((total, row) => total + Number(row[field]), 0);
  expect((load['field:Weekday'] as string[])[0]).toBe('Mon');
  expect((load['measure:Capacity used'] as number[])[0]).toBe(sum(fields.attended) / sum(fields.capacity));
});

test('narrow screens shorten the specialty names without changing the visits', () => {
  const wide = createClinicShowcase('en').results.visuals.trend;
  const narrow = createClinicShowcase('en', { compact: true }).results.visuals.trend;
  expect(narrow['measure:Visits']).toEqual(wide['measure:Visits']);
  expect(new Set(narrow['field:Specialty'] as string[])).toEqual(new Set(['General', 'Cardio.', 'Derm.', 'Ophth.']));
});

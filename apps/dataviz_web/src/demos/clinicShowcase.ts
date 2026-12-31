import type { RuntimePayload } from '../runtime/client';
import type { Row } from '../runtime/types';
import { clinicLabels, createClinicDataset } from './clinicData';
import type { ClinicLang } from './clinicData';
import { createSheet, field, measure, palette } from './showcaseSheet';

const SPECIALTY_COLORS = ['#e88b4d', '#3a1a12', '#a8431c', '#f6c9a3'];
const BRANCH_COLORS = ['#64748b', '#1e293b', '#b3bfce'];

const COPY = {
  en: {
    attended: 'Visits', revenue: 'Revenue, US dollars', usage: 'Capacity used', cancelled: 'Cancellation rate',
    trend: 'Daily visits by specialty', mix: 'Revenue by specialty (USD)', load: 'Capacity used by weekday', months: 'Revenue by month and branch (USD)',
    shortNames: ['General', 'Cardio.', 'Derm.', 'Ophth.'],
    month: 'Month', monthNames: ['January', 'February', 'March'],
    weekday: 'Weekday', weekdays: ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'],
  },
  es: {
    attended: 'Atenciones', revenue: 'Ingresos, dólares', usage: 'Capacidad utilizada', cancelled: 'Tasa de cancelación',
    trend: 'Atenciones diarias por especialidad', mix: 'Ingresos por especialidad (USD)', load: 'Capacidad utilizada por día', months: 'Ingresos por mes y sede (USD)',
    shortNames: ['General', 'Cardio.', 'Derm.', 'Oftal.'],
    month: 'Mes', monthNames: ['Enero', 'Febrero', 'Marzo'],
    weekday: 'Día de semana', weekdays: ['Lun', 'Mar', 'Mié', 'Jue', 'Vie', 'Sáb', 'Dom'],
  },
} as const;

export interface ClinicFilter { branch?: string; compact?: boolean; month?: string }

export function createClinicShowcase(lang: ClinicLang, { branch = '', compact = false, month = '' }: ClinicFilter = {}): RuntimePayload {
  const copy = COPY[lang];
  const labels = clinicLabels(lang);
  const { fields, specialties } = labels;
  const rows = createClinicDataset(lang).rows.filter((row) => (!branch || row[fields.branch] === branch) && String(row[fields.date]).startsWith(month));
  const sum = (name: string, among: readonly Row[] = rows) => among.reduce((total, row) => total + Number(row[name]), 0);
  const ofSpecialty = (name: string, among: readonly Row[] = rows) => among.filter((row) => row[fields.specialty] === name);
  const byDate = new Map<string, Row[]>();
  for (const row of rows) {
    const date = String(row[fields.date]);
    const group = byDate.get(date) ?? [];
    group.push(row);
    byDate.set(date, group);
  }
  const dateFormat = new Intl.DateTimeFormat(lang, { day: 'numeric', month: 'short', timeZone: 'UTC' });
  const days = [...byDate].map(([date, among]) => ({
    among, label: dateFormat.format(new Date(date)).replace('.', ''), weekday: (new Date(date).getUTCDay() + 6) % 7,
  }));

  const { add, card, payload } = createSheet();
  const kpis = [
    [copy.revenue, sum(fields.revenue), '$#,##0', [0, 0, 560, 110]],
    [copy.attended, sum(fields.attended), '#,##0', [744, 0, 232, 110]],
    [copy.usage, sum(fields.attended) / sum(fields.capacity), '0.0%', [976, 0, 232, 110]],
    [copy.cancelled, sum(fields.cancelled) / sum(fields.scheduled), '0.0%', [1208, 0, 232, 110]],
  ] as const;
  for (const [index, [title, value, format, box]] of kpis.entries()) {
    card(index, title, value, format, box);
  }

  const series = compact ? copy.shortNames : specialties;
  add('trend', 'stacked_column', copy.trend, [0, 116, 1440, 306], { category: field(fields.date), series: field(fields.specialty), value: measure(copy.attended) }, {
    [field(fields.date)]: specialties.flatMap(() => days.map(({ label }) => label)),
    [field(fields.specialty)]: series.flatMap((name) => days.map(() => name)),
    [measure(copy.attended)]: specialties.flatMap((name) => days.map(({ among }) => sum(fields.attended, ofSpecialty(name, among)))),
  }, '#,##0', { series_colors: palette(series, SPECIALTY_COLORS) });

  add('mix-title', 'text_box', copy.mix, [0, 422, 480, 48], {}, {}, '');
  add('mix', 'donut', copy.mix, [0, 422, 480, 254], { category: field(fields.specialty), value: measure(fields.revenue) }, {
    [field(fields.specialty)]: [...specialties],
    [measure(fields.revenue)]: specialties.map((name) => sum(fields.revenue, ofSpecialty(name))),
  }, '$#,##0', { category_colors: palette(specialties, SPECIALTY_COLORS) });

  const usage = copy.weekdays.map((_, index) => {
    const among = days.filter(({ weekday }) => weekday === index).flatMap((day) => day.among);
    return sum(fields.attended, among) / sum(fields.capacity, among);
  });
  const busiest = Math.max(...usage);
  add('load', 'column', copy.load, [520, 422, 440, 254], { category: field(copy.weekday), value: measure(copy.usage) }, {
    [field(copy.weekday)]: [...copy.weekdays],
    [measure(copy.usage)]: usage,
  }, '0%', {
    axis_ranges: { value: { end: 1, start: 0 } },
    category_colors: palette(copy.weekdays, usage.map((value) => (value === busiest ? '#a8431c' : '#e88b4d'))),
  });

  const months = copy.monthNames.map((name, index) => [name, `2026-0${index + 1}`] as const).filter(([, key]) => key.startsWith(month));
  const cells = labels.branches.filter((name) => !branch || name === branch).flatMap((name) => months.map(([label, key]) => [name, label, key] as const));
  add('months', 'stacked_column', copy.months, [1000, 422, 440, 254], { category: field(copy.month), series: field(fields.branch), value: measure(copy.revenue) }, {
    [field(copy.month)]: cells.map(([, label]) => label),
    [field(fields.branch)]: cells.map(([name]) => name),
    [measure(copy.revenue)]: cells.map(([name, , key]) => sum(fields.revenue, rows.filter((row) => row[fields.branch] === name && String(row[fields.date]).startsWith(key)))),
  }, '$#,##0', { series_colors: palette(labels.branches, BRANCH_COLORS) });

  return payload();
}

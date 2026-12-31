import type { RuntimePayload } from '../runtime/client';
import { createSeededRandom } from './clinicData';
import type { ClinicLang } from './clinicData';
import { createSheet, field, measure, palette, total } from './showcaseSheet';

const COHORTS = 15;
const LAST_AGE = 12;
const MONTHLY_BILLING = 4_600_000;
const SEASON = [0.93, 0.8, 0.98, 0.95, 1, 0.92, 1.05, 1.04, 0.95, 1.07, 1.03, 0.97, 1.04, 0.89, 1.12];
const COHORT_PACE = [0.97, 0.9, 1, 1.03, 0.98, 0.84, 0.88, 0.99, 1.06, 1.02, 1.09, 0.93, 1.04, 1.12, 1.08];
const PAYERS = [
  { first: 0.11, limit: 0.968, pace: 0.6, share: 0.43 },
  { first: 0.03, limit: 0.935, pace: 0.33, share: 0.18 },
  { first: 0.61, limit: 0.905, pace: 0.36, share: 0.23 },
  { first: 0.17, limit: 0.952, pace: 0.44, share: 0.1 },
  { first: 0.02, limit: 0.88, pace: 0.2, share: 0.06 },
];
const SERVICES = [
  { quality: 1, share: 0.29 }, { quality: 0.99, share: 0.25 }, { quality: 0.9, share: 0.13 },
  { quality: 1.01, share: 0.13 }, { quality: 1.015, share: 0.08 }, { quality: 0.96, share: 0.12 },
];
const PAYER_COLORS = ['#17324d', '#5f86ab', '#d4703a', '#a9bccf', '#7a5a4a'];
const STATE_COLORS = ['#17324d', '#e9b48f', '#a8431c'];

const COPY = {
  en: {
    payers: ['Private plan', 'Public plan', 'Self-pay', 'Employers', 'Government'],
    services: ['Surgery', 'Hospitalization', 'Emergency', 'Imaging', 'Laboratory', 'Outpatient'],
    months: ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'],
    outstanding: 'Outstanding, US dollars', billed: 'Billed', early: 'Collected in 90 days', collected: 'Collected to date', writtenOff: 'Written off',
    cohort: 'Billing month', age: 'Months since billing', share: 'Collected',
    cohorts: 'Share collected, by billing month and months since billing', curves: 'Collection curve by payer', states: 'Billed amount by service and status (USD)',
    payer: 'Payer', service: 'Service', state: 'Status', amount: 'Amount', names: ['Collected', 'Outstanding', 'Written off'],
  },
  es: {
    payers: ['Privado', 'Público', 'Particular', 'Empresas', 'Hospitales'],
    services: ['Cirugía', 'Hospitalización', 'Urgencias', 'Imágenes', 'Laboratorio', 'Ambulatorio'],
    months: ['Ene', 'Feb', 'Mar', 'Abr', 'May', 'Jun', 'Jul', 'Ago', 'Sep', 'Oct', 'Nov', 'Dic'],
    outstanding: 'Por cobrar, dólares', billed: 'Facturado', early: 'Cobrado en 90 días', collected: 'Cobrado a la fecha', writtenOff: 'Castigado',
    cohort: 'Mes de facturación', age: 'Meses desde la facturación', share: 'Cobrado',
    cohorts: 'Porcentaje cobrado, por mes de facturación y antigüedad', curves: 'Curva de cobro por pagador', states: 'Monto facturado por servicio y estado (USD)',
    payer: 'Pagador', service: 'Servicio', state: 'Estado', amount: 'Monto', names: ['Cobrado', 'Por cobrar', 'Castigado'],
  },
} as const;

export interface Claim { billed: number; cohort: number; collected: readonly number[]; payer: number; service: number; writtenOff: number }

export function createClaims(): Claim[] {
  const random = createSeededRandom(20_260_331);
  const claims: Claim[] = [];
  for (let cohort = 0; cohort < COHORTS; cohort += 1) {
    const observed = Math.min(LAST_AGE, COHORTS - 1 - cohort);
    for (const [payer, { first, limit, pace, share }] of PAYERS.entries()) {
      const drift = COHORT_PACE[cohort] * (0.92 + random() * 0.16);
      for (const [service, { quality, share: weight }] of SERVICES.entries()) {
        const billed = Math.round(MONTHLY_BILLING * SEASON[cohort] * share * weight * (0.84 + random() * 0.32));
        const top = Math.min(0.985, limit * quality);
        const start = Math.min(top * 0.8, first * drift * (0.9 + random() * 0.2));
        const speed = pace * drift;
        const collected = Array.from({ length: observed + 1 }, (_, age) => Math.round(billed * (top - (top - start) * Math.exp(-age * speed))));
        const writtenOff = Math.round((billed - (collected.at(-1) ?? 0)) * Math.max(0, observed - 7) * 0.09);
        claims.push({ billed, cohort, collected, payer, service, writtenOff });
      }
    }
  }
  return claims;
}

const reached = (claims: readonly Claim[], age: number) => {
  const old = claims.filter(({ collected }) => collected.length > age);
  return total(old, ({ collected }) => collected[age]) / total(old, ({ billed }) => billed);
};

export const financeFilters = (lang: ClinicLang) => [
  { all: lang === 'en' ? 'All payers' : 'Todos los pagadores', icon: 'people', label: COPY[lang].payer, options: COPY[lang].payers },
  { all: lang === 'en' ? 'All services' : 'Todos los servicios', icon: 'layers', label: COPY[lang].service, options: COPY[lang].services },
] as const;

export function createFinanceShowcase(lang: ClinicLang, [payer, service]: readonly string[] = []): RuntimePayload {
  const copy = COPY[lang];
  const claims = createClaims().filter((claim) => (!payer || claim.payer === Number(payer)) && (!service || claim.service === Number(service)));
  const billed = total(claims, (claim) => claim.billed);
  const collected = total(claims, (claim) => claim.collected.at(-1) ?? 0);
  const writtenOff = total(claims, (claim) => claim.writtenOff);
  const { add, card, payload } = createSheet();

  card(0, copy.outstanding, billed - collected - writtenOff, '$#,##0', [0, 0, 540, 110]);
  card(1, copy.billed, billed, '$#,##0.0,,"M"', [560, 0, 212, 110]);
  card(2, copy.early, reached(claims, 2), '0.0%', [780, 0, 212, 110]);
  card(3, copy.collected, collected / billed, '0.0%', [1000, 0, 212, 110]);
  card(4, copy.writtenOff, writtenOff / billed, '0.0%', [1220, 0, 212, 110]);

  const cohortName = (cohort: number) => `${copy.months[cohort % 12]} ${25 + Math.floor(cohort / 12)}`;
  const cells = Array.from({ length: COHORTS }, (_, cohort) => claims.filter((claim) => claim.cohort === cohort))
    .flatMap((group, cohort) => group[0].collected.map((_, age) => ({ age, name: cohortName(cohort), value: reached(group, age) })));
  add('cohorts', 'heatmap', copy.cohorts, [0, 116, 840, 560], { column: field(copy.age), row: field(copy.cohort), value: measure(copy.share) }, {
    [field(copy.cohort)]: cells.map(({ name }) => name),
    [field(copy.age)]: cells.map(({ age }) => String(age)),
    [measure(copy.share)]: cells.map(({ value }) => value),
  }, '0%', { color_scale: { max_color: '#17324d', mid_color: '#7fa0c0', min_color: '#f6e6d8' } });

  const curves = copy.payers.flatMap((name, index) => {
    const group = claims.filter((claim) => claim.payer === index);
    return group.length ? Array.from({ length: LAST_AGE + 1 }, (_, age) => ({ age, name, value: reached(group, age) })) : [];
  });
  add('curves', 'line', copy.curves, [880, 116, 560, 276], { category: field(copy.age), series: field(copy.payer), value: measure(copy.share) }, {
    [field(copy.age)]: curves.map(({ age }) => String(age)),
    [field(copy.payer)]: curves.map(({ name }) => name),
    [measure(copy.share)]: curves.map(({ value }) => value),
  }, '0%', { axis_ranges: { value: { end: 1, start: 0 } }, series_colors: palette(copy.payers, PAYER_COLORS) });

  const states = copy.services.flatMap((name, index) => {
    const group = claims.filter((claim) => claim.service === index);
    const paid = total(group, (claim) => claim.collected.at(-1) ?? 0);
    const lost = total(group, (claim) => claim.writtenOff);
    return group.length ? [paid, total(group, (claim) => claim.billed) - paid - lost, lost].map((value, state) => ({ name, state: copy.names[state], value })) : [];
  });
  add('states', 'stacked_bar', copy.states, [880, 404, 560, 272], { category: field(copy.service), series: field(copy.state), value: measure(copy.amount) }, {
    [field(copy.service)]: states.map(({ name }) => name),
    [field(copy.state)]: states.map(({ state }) => state),
    [measure(copy.amount)]: states.map(({ value }) => value),
  }, '$#,##0', { series_colors: palette(copy.names, STATE_COLORS) });
  return payload();
}

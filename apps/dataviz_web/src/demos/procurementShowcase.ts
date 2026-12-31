import type { RuntimePayload } from '../runtime/client';
import { createSeededRandom } from './clinicData';
import type { ClinicLang } from './clinicData';
import { createSheet, field, measure, palette, total } from './showcaseSheet';

const MONTHS = 12;
const TARGET = 0.9;
const SUPPLIERS = [
  ['Norvanta', 0.955, 1.7], ['Quilmar Labs', 0.79, 1.5], ['Vadelis', 0.93, 1.35], ['Ostrela Medical', 0.88, 1.2], ['Brenwick', 0.97, 1.05],
  ['Tarsen Pharma', 0.72, 0.95], ['Lumaris', 0.915, 0.9], ['Corvida', 0.845, 0.8], ['Halden Supply', 0.965, 0.7], ['Mirexa', 0.9, 0.62],
  ['Pelloran', 0.67, 0.5], ['Zelmira', 0.94, 0.45], ['Ardelis', 0.81, 0.38], ['Fenwola', 0.985, 0.32],
] as const;
const SERVICE = [0.95, 0.975, 1, 0.93, 0.97, 1.005, 0.99, 1.02, 0.96, 1.01, 1.035, 1.045];
const CLASS_SERVICE = [
  [1.02, 1.03, 1.01, 1, 1.03, 1.02, 1.04, 1.01, 1.03, 1.02, 1.02, 1.01],
  [0.99, 0.93, 0.96, 0.94, 0.9, 0.95, 0.92, 0.97, 0.93, 0.98, 0.95, 0.99],
  [0.9, 0.96, 1.02, 0.86, 0.93, 0.89, 0.97, 0.95, 0.84, 0.91, 0.97, 0.94],
];
const PRESSURE = [0.8, 0.95, 0.7, 1.5, 1.25, 0.75, 0.9, 0.6, 1.4, 1.05, 0.65, 0.8];
const VOLUME = [1.02, 0.97, 0.95, 1.08, 1.04, 0.96, 1.07, 0.98, 1.12, 1.03, 0.86, 1.1];
const TYPES = [
  { extra: 0, share: 0.755 }, { extra: 0.045, share: 0.165 }, { extra: 0.19, share: 0.05 }, { extra: 0.13, share: 0.03 },
];

const COPY = {
  en: {
    types: ['Contract', 'Direct purchase', 'Stockout', 'Supplier blocked'], groups: ['Medicines', 'Supplies', 'Laboratory'],
    months: ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'],
    otif: 'On time and in full', lines: 'Order lines', spend: 'Purchases', outside: 'Bought outside contract', extra: 'Extra cost vs contract',
    ranking: 'On time and in full, by supplier (target 90%)', delivery: 'On time and in full, by class', cost: 'Extra cost vs contract, by month (USD)', mix: 'Purchases by type (USD)',
    supplier: 'Supplier', month: 'Month', type: 'Type', group: 'Class', target: 'Target',
  },
  es: {
    types: ['Contrato', 'Compra directa', 'Quiebre de stock', 'Proveedor bloqueado'], groups: ['Medicamentos', 'Insumos', 'Laboratorio'],
    months: ['Ene', 'Feb', 'Mar', 'Abr', 'May', 'Jun', 'Jul', 'Ago', 'Sep', 'Oct', 'Nov', 'Dic'],
    otif: 'A tiempo y completo', lines: 'Líneas de pedido', spend: 'Compras', outside: 'Compras fuera de contrato', extra: 'Sobrecosto vs contrato',
    ranking: 'A tiempo y completo, por proveedor (meta 90 %)', delivery: 'A tiempo y completo, por clase', cost: 'Sobrecosto vs contrato, por mes (USD)', mix: 'Compras por tipo (USD)',
    supplier: 'Proveedor', month: 'Mes', type: 'Tipo', group: 'Clase', target: 'Meta',
  },
} as const;

export interface PurchaseGroup { extra: number; group: number; lines: number; month: number; outcomes: readonly [number, number, number]; spend: number; supplier: number; type: number }

export function createPurchases(): PurchaseGroup[] {
  const random = createSeededRandom(20_260_401);
  const purchases: PurchaseGroup[] = [];
  for (let month = 0; month < MONTHS; month += 1) {
    for (const [supplier, [, quality, weight]] of SUPPLIERS.entries()) {
      for (let group = 0; group < 3; group += 1) {
        for (const [type, { extra, share }] of TYPES.entries()) {
          const lines = Math.round(190 * weight * share * VOLUME[month] * [0.42, 0.4, 0.18][group] * (0.7 + random() * 0.6));
          const rate = Math.min(0.995, Math.max(0.3, quality * SERVICE[month] * CLASS_SERVICE[group][month] * (0.95 + random() * 0.1) * (type > 1 ? 0.86 : 1)));
          const good = Math.round(lines * rate);
          const partial = Math.round((lines - good) * (0.08 + random() * 0.16));
          const base = lines * [810, 380, 530][group] * (0.8 + random() * 0.4);
          purchases.push({ extra: Math.round(base * extra * PRESSURE[month] * (0.6 + random() * 0.8)), group, lines, month, outcomes: [good, lines - good - partial, partial], spend: Math.round(base), supplier, type });
        }
      }
    }
  }
  return purchases;
}

const otif = (purchases: readonly PurchaseGroup[]) => total(purchases, ({ outcomes }) => outcomes[0]) / total(purchases, ({ lines }) => lines);

export const procurementFilters = (lang: ClinicLang) => [
  { all: lang === 'en' ? 'All classes' : 'Todas las clases', icon: 'layers', label: COPY[lang].group, options: COPY[lang].groups },
  { all: lang === 'en' ? 'All purchase types' : 'Todos los tipos de compra', icon: 'tag', label: COPY[lang].type, options: COPY[lang].types },
] as const;

export function createProcurementShowcase(lang: ClinicLang, [group, type]: readonly string[] = []): RuntimePayload {
  const copy = COPY[lang];
  const purchases = createPurchases().filter((item) => (!group || item.group === Number(group)) && (!type || item.type === Number(type)));
  const spendOf = (items: readonly PurchaseGroup[]) => total(items, ({ extra, spend }) => spend + extra);
  const spend = spendOf(purchases);
  const { add, card, payload } = createSheet();

  card(0, copy.otif, otif(purchases), '0.0%', [0, 0, 420, 110]);
  card(1, copy.lines, total(purchases, ({ lines }) => lines), '#,##0', [500, 0, 212, 110]);
  card(2, copy.spend, spend, '$#,##0.0,,"M"', [720, 0, 212, 110]);
  card(3, copy.outside, spendOf(purchases.filter((item) => item.type > 0)) / spend, '0.0%', [940, 0, 230, 110]);
  card(4, copy.extra, total(purchases, ({ extra }) => extra), '$#,##0', [1190, 0, 240, 110]);

  const ranking = SUPPLIERS.map(([name], index) => ({ name, value: otif(purchases.filter(({ supplier }) => supplier === index)) }))
    .filter(({ value }) => Number.isFinite(value)).sort((left, right) => right.value - left.value);
  add('ranking', 'bar', copy.ranking, [0, 116, 500, 560], { category: field(copy.supplier), value: measure(copy.otif) }, {
    [field(copy.supplier)]: ranking.map(({ name }) => name),
    [measure(copy.otif)]: ranking.map(({ value }) => value),
  }, '0%', {
    axis_ranges: { value: { end: 1, start: 0 } },
    category_colors: Object.fromEntries(ranking.map(({ name, value }) => [name, value >= TARGET ? '#4a2545' : value >= 0.8 ? '#b995b0' : '#d4703a'])),
  }, { show_data_labels: true });

  const monthNames = Array.from({ length: MONTHS }, (_, index) => `${copy.months[(index + 3) % 12]} ${index < 9 ? 25 : 26}`);
  const service = copy.groups.flatMap((name, index) => {
    const items = purchases.filter((item) => item.group === index);
    return items.length ? monthNames.map((month, position) => ({ month, name, value: otif(items.filter((item) => item.month === position)) })) : [];
  });
  add('delivery', 'line', copy.delivery, [540, 116, 900, 290], { category: field(copy.month), series: field(copy.group), value: measure(copy.otif) }, {
    [field(copy.month)]: service.map(({ month }) => month),
    [field(copy.group)]: service.map(({ name }) => name),
    [measure(copy.otif)]: service.map(({ value }) => value),
  }, '0%', {
    axis_ranges: { value: { end: 1, start: 0.6 } }, series_colors: palette(copy.groups, ['#4a2545', '#d4703a', '#b995b0']),
    reference_lines: [{ color: '#5b6475', compute: 'constant', label: copy.target, style: 'dashed', value: TARGET }],
  });

  const types = copy.types.map((name, index) => ({ name, value: spendOf(purchases.filter((item) => item.type === index)) })).filter(({ value }) => value > 0);
  add('mix-title', 'text_box', copy.mix, [540, 420, 460, 48], {}, {}, '');
  add('mix', 'donut', copy.mix, [540, 420, 460, 256], { category: field(copy.type), value: measure(copy.spend) }, {
    [field(copy.type)]: types.map(({ name }) => name),
    [measure(copy.spend)]: types.map(({ value }) => value),
  }, '$#,##0', { category_colors: palette(copy.types, ['#4a2545', '#c9a9c1', '#d4703a', '#f0c3a2']) });

  add('cost', 'column', copy.cost, [1030, 420, 410, 256], { category: field(copy.month), value: measure(copy.extra) }, {
    [field(copy.month)]: monthNames.map((month) => month.slice(0, 3)),
    [measure(copy.extra)]: monthNames.map((_, index) => total(purchases.filter((item) => item.month === index), ({ extra }) => extra)),
  }, '$#,##0', { category_colors: palette(copy.months, ['#d4703a']) }, { show_data_labels: false });
  return payload();
}

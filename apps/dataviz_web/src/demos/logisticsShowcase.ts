import type { RuntimePayload } from '../runtime/client';
import { createSeededRandom } from './clinicData';
import type { ClinicLang } from './clinicData';
import { createSheet, field, measure, palette, total } from './showcaseSheet';

const MONTHS = 15;
const SEASON = [1.1, 1.05, 1.01, 1.03, 1.02, 0.97, 0.96, 0.94, 0.97, 0.98, 0.99, 1.01, 1, 0.98, 1.02];
const STORES = [0.34, 0.24, 0.19, 0.13, 0.1];
const CLASSES = [
  { days: 27, items: 74, median: 3300 }, { days: 36, items: 82, median: 2700 }, { days: 22, items: 14, median: 11_500 },
  { days: 41, items: 34, median: 2500 }, { days: 78, items: 24, median: 5200 }, { days: 55, items: 34, median: 1100 },
];
const COVERAGE = [30, 60, 90, 150, Number.POSITIVE_INFINITY];
const COVERAGE_COLORS = ['#1f4037', '#4f7f6b', '#9dbfae', '#e9b48f', '#a8431c'];

const COPY = {
  en: {
    stores: ['Central warehouse', 'Pharmacy', 'Operating rooms', 'Emergency', 'Outpatient'],
    classes: ['Medicines', 'Surgical', 'High cost', 'Lab', 'Implants', 'General'],
    months: ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'],
    ranges: ['0 to 30 days', '30 to 60', '60 to 90', '90 to 150', 'Over 150'],
    value: 'Inventory, US dollars', days: 'Days on hand', slow: 'Stock over 150 days', short: 'Items under 7 days', losses: 'Losses in the quarter',
    trend: 'Inventory by days on hand (USD)', heat: 'Days on hand by store and class', tree: 'Inventory by class (USD)', flow: 'Movement, January to March (USD)',
    month: 'Month', range: 'Coverage', store: 'Store', group: 'Class', step: 'Movement', steps: ['Opening', 'Receipts', 'Consumption', 'Losses'],
  },
  es: {
    stores: ['Bodega central', 'Farmacia', 'Pabellones', 'Urgencias', 'Ambulatorio'],
    classes: ['Fármacos', 'Quirúrgico', 'Alto costo', 'Lab', 'Implantes', 'General'],
    months: ['Ene', 'Feb', 'Mar', 'Abr', 'May', 'Jun', 'Jul', 'Ago', 'Sep', 'Oct', 'Nov', 'Dic'],
    ranges: ['0 a 30 días', '30 a 60', '60 a 90', '90 a 150', 'Más de 150'],
    value: 'Inventario, dólares', days: 'Días de inventario', slow: 'Stock sobre 150 días', short: 'Ítems bajo 7 días', losses: 'Mermas del trimestre',
    trend: 'Inventario por días de cobertura (USD)', heat: 'Días de inventario por bodega y clase', tree: 'Inventario por clase (USD)', flow: 'Movimiento, enero a marzo (USD)',
    month: 'Mes', range: 'Cobertura', store: 'Bodega', group: 'Clase', step: 'Movimiento', steps: ['Inicial', 'Entradas', 'Consumo', 'Mermas'],
  },
} as const;

export interface StockMonth { closing: number; issued: number; lost: number; opening: number; received: number }
export interface StockItem { group: number; history: readonly StockMonth[]; store: number }

export function createStock(): StockItem[] {
  const random = createSeededRandom(20_260_228);
  const normal = () => Math.sqrt(-2 * Math.log(1 - random())) * Math.cos(2 * Math.PI * random());
  return CLASSES.flatMap(({ days, items, median }, group) => Array.from({ length: items }, () => {
    let pick = random();
    const store = Math.max(0, STORES.findIndex((weight) => (pick -= weight) < 0));
    const level = median * Math.exp(normal() * 0.95);
    const coverage = days * Math.exp(normal() * 0.7) * (store === 0 ? 1.25 : store === 3 ? 0.7 : 1);
    let opening = Math.round(level * SEASON[0]);
    const history = SEASON.map((season) => {
      const issued = Math.round(level / coverage * 30 * (0.86 + random() * 0.28));
      const lost = Math.round(level * 0.004 * random());
      const received = Math.max(0, Math.round(level * season * (0.9 + random() * 0.2)) + issued + lost - opening);
      const month = { closing: opening + received - issued - lost, issued, lost, opening, received };
      opening = month.closing;
      return month;
    });
    return { group, history, store };
  }));
}

const daysOnHand = (items: readonly StockItem[], month: number) => total(items, ({ history }) => history[month].closing) / total(items, ({ history }) => history[month].issued) * 30;

export const logisticsFilters = (lang: ClinicLang) => [
  { all: lang === 'en' ? 'All stores' : 'Todas las bodegas', icon: 'pin', label: COPY[lang].store, options: COPY[lang].stores },
  { all: lang === 'en' ? 'All classes' : 'Todas las clases', icon: 'layers', label: COPY[lang].group, options: COPY[lang].classes },
] as const;

export function createLogisticsShowcase(lang: ClinicLang, [store, group]: readonly string[] = []): RuntimePayload {
  const copy = COPY[lang];
  const items = createStock().filter((item) => (!store || item.store === Number(store)) && (!group || item.group === Number(group)));
  const last = MONTHS - 1;
  const value = total(items, ({ history }) => history[last].closing);
  const rangeOf = (item: StockItem, month: number) => COVERAGE.findIndex((limit) => daysOnHand([item], month) < limit);
  const quarter = items.flatMap(({ history }) => history.slice(-3));
  const { add, card, payload } = createSheet();

  card(0, copy.value, value, '$#,##0', [0, 0, 540, 110]);
  card(1, copy.days, daysOnHand(items, last), '#,##0.0', [560, 0, 212, 110]);
  card(2, copy.slow, total(items.filter((item) => rangeOf(item, last) === 4), ({ history }) => history[last].closing) / value, '0.0%', [780, 0, 212, 110]);
  card(3, copy.short, items.filter((item) => daysOnHand([item], last) < 7).length, '#,##0', [1000, 0, 212, 110]);
  card(4, copy.losses, total(quarter, ({ lost }) => lost), '$#,##0', [1220, 0, 212, 110]);

  const stacks = copy.ranges.flatMap((range, index) => Array.from({ length: MONTHS }, (_, month) => ({
    month: `${copy.months[month % 12]} ${25 + Math.floor(month / 12)}`, range,
    value: total(items.filter((item) => rangeOf(item, month) === index), ({ history }) => history[month].closing),
  })));
  add('trend', 'stacked_column', copy.trend, [0, 116, 860, 290], { category: field(copy.month), series: field(copy.range), value: measure(copy.value) }, {
    [field(copy.month)]: stacks.map(({ month }) => month),
    [field(copy.range)]: stacks.map(({ range }) => range),
    [measure(copy.value)]: stacks.map((cell) => cell.value),
  }, '$#,##0', { series_colors: palette(copy.ranges, COVERAGE_COLORS) });

  const cells = copy.stores.flatMap((name, row) => copy.classes.flatMap((column, index) => {
    const found = items.filter((item) => item.store === row && item.group === index);
    return found.length ? [{ column, name, value: daysOnHand(found, last) }] : [];
  }));
  add('heat', 'heatmap', copy.heat, [900, 116, 540, 290], { column: field(copy.group), row: field(copy.store), value: measure(copy.days) }, {
    [field(copy.store)]: cells.map(({ name }) => name),
    [field(copy.group)]: cells.map(({ column }) => column),
    [measure(copy.days)]: cells.map((cell) => cell.value),
  }, '#,##0', { color_scale: { max_color: '#a8431c', mid_color: '#e9b48f', min_color: '#dfeae2' } });

  const steps = [total(quarter.filter((_, index) => index % 3 === 0), ({ opening }) => opening), total(quarter, ({ received }) => received), -total(quarter, ({ issued }) => issued), -total(quarter, ({ lost }) => lost)];
  add('flow', 'waterfall', copy.flow, [0, 420, 700, 256], { category: field(copy.step), value: measure(copy.value) }, {
    [field(copy.step)]: [...copy.steps],
    [measure(copy.value)]: steps,
  }, '$#,##0', undefined, { show_data_labels: true });

  const groups = copy.classes.map((name, index) => ({ name, value: total(items.filter((item) => item.group === index), ({ history }) => history[last].closing) })).filter((entry) => entry.value > 0);
  add('tree', 'treemap', copy.tree, [740, 420, 700, 256], { category: field(copy.group), value: measure(copy.value) }, {
    [field(copy.group)]: groups.map(({ name }) => name),
    [measure(copy.value)]: groups.map((entry) => entry.value),
  }, '$#,##0', { category_colors: palette(copy.classes, ['#1f4037', '#4f7f6b', '#d98a5b', '#9dbfae', '#e9b48f', '#cbd8cf']) }, { show_data_labels: true });
  return payload();
}

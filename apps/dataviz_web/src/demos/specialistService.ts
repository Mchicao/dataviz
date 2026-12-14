import { allowedSpecialists } from './catalog';
import type { DemoProfile, EvidenceMetric, SpecialistAnswer, SpecialistId } from './catalog';
import { BRANCHES, MONTHS, DEMO_PERIOD, DEMO_VERSION, clinicLabels, createClinicDataset, createEmergencyRows } from './clinicData';

export class SpecialistError extends Error {
  override name = 'SpecialistError';
  status: number;
  constructor(message: string, status = 400) { super(message); this.status = status; }
}
interface Query { agent_id: SpecialistId; profile: DemoProfile; prompt: string; branch: string; month: string; lang?: 'en' | 'es' }
const englishMetrics: Record<string, string> = {
  collected: 'Collected', billed: 'Billed', pending: 'Outstanding', attended: 'Visits', scheduled: 'Scheduled appointments',
  cancelled: 'Cancellations', cancellation_rate: 'Cancellation rate', utilization: 'Capacity utilization',
  visits: 'Emergency visits', mean_wait: 'Average wait time', admitted: 'Hospital admissions',
};
const englishScope = {
  finance: 'Totals by date and branch. Excludes emergency records and identities.',
  revenue: 'Capacity and schedules by date and branch. Excludes financial amounts.',
  emergency: 'Visits and wait times by date, branch and priority. Excludes billing and patient records.',
};
interface ScopedRow { date: string; branch: string; values: Record<string, number | undefined> }
const normalize = (value: string) => value.normalize('NFD').replace(/[\u0300-\u036F]/g, '').toLowerCase();
const record = (value: unknown): value is Record<string, unknown> => typeof value === 'object' && value !== null && !Array.isArray(value);
let outpatient: ReturnType<typeof createClinicDataset>['rows'] | undefined;
let emergency: ReturnType<typeof createEmergencyRows> | undefined;

export function parseSpecialistQuery(value: unknown): Query {
  if (!record(value) || Object.keys(value).some((key) => !['agent_id', 'profile', 'prompt', 'branch', 'month', 'lang'].includes(key))
    || (value.lang !== undefined && value.lang !== 'en' && value.lang !== 'es')
    || typeof value.profile !== 'string' || !['direction', 'operations'].includes(value.profile)
    || typeof value.agent_id !== 'string' || !['finance', 'revenue', 'emergency'].includes(value.agent_id)
    || typeof value.prompt !== 'string' || !value.prompt.trim() || value.prompt.length > 2000
    || typeof value.branch !== 'string' || !['', ...BRANCHES].includes(value.branch)
    || typeof value.month !== 'string' || !['', ...MONTHS].includes(value.month)) {
    throw new SpecialistError('Solicitud inválida. Selecciona un agente, perfil y período válidos.');
  }
  const query = value as unknown as Query;
  const english = query.lang === 'en';
  if (!allowedSpecialists(query.profile).some((agent) => agent.id === query.agent_id)) {
    throw new SpecialistError(english ? 'This demo profile cannot access that agent.' : 'Este perfil de demostración no tiene acceso a ese agente.', 403);
  }
  const prompt = normalize(query.prompt);
  const years = prompt.match(/\b(?:19|20)\d{2}\b/g) ?? [];
  if (years.some((year) => year !== '2026')
    || /\b(april|may|june|july|august|september|october|november|december|today|yesterday|last month|this month|this week|last week)\b|\b(january|february|march)\s+\d{1,2}\b/.test(prompt)
    || /\b(abril|mayo|junio|julio|agosto|septiembre|octubre|noviembre|diciembre|hoy|ayer|actual|actuales)\b|\b(este mes|ultimo mes|ultima semana|esta semana)\b/.test(prompt)
    || /\b\d{1,2}\s+de\s+(enero|febrero|marzo)\b|\b\d{4}-\d{2}-\d{2}\b/.test(prompt)
    || (prompt.match(/\b\d{4}-\d{2}\b/g) ?? []).some((month) => !MONTHS.includes(month as typeof MONTHS[number]))) {
    throw new SpecialistError(english ? 'Choose a month from January through March 2026 or the full quarter.' : 'Este snapshot solo permite consultas mensuales de enero a marzo de 2026. Selecciona uno de esos meses o todo el trimestre.');
  }
  const branches = BRANCHES.filter((branch, index) => new RegExp(`\\b(${normalize(branch)}|${normalize(clinicLabels('en').branches[index])})\\b`).test(prompt));
  const months = [/\b(enero|january|jan)\b/, /\b(febrero|february|feb)\b/, /\b(marzo|march|mar)\b/]
    .flatMap((month, index) => month.test(prompt) || prompt.includes(MONTHS[index]) ? [MONTHS[index]] : []);
  if (branches.length > 1 || months.length === 2 || query.month && months.length > 1) {
    throw new SpecialistError(english ? 'Choose one branch or all branches, and one month or the full quarter.' : 'Selecciona una sede o todas, y un mes o el trimestre completo. No se aplicó una selección parcial ambigua.');
  }
  if (query.branch && branches.length === 1 && query.branch !== branches[0]
    || query.month && months.length === 1 && query.month !== months[0]) {
    throw new SpecialistError(english ? 'The question conflicts with the selected filters.' : 'La pregunta y los filtros no coinciden. Cambia los filtros o reformula la pregunta.');
  }
  return { ...query, branch: query.branch || (branches.length === 1 ? branches[0] : ''),
    month: query.month || (months.length === 1 ? months[0] : '') };
}

function scopedRows(agent: SpecialistId): ScopedRow[] {
  if (agent === 'emergency') {
    emergency ??= createEmergencyRows();
    return emergency.map((row) => ({ date: row.date, branch: row.branch,
      values: { visits: row.visits, wait: row.wait_minutes_total, admitted: row.admitted } }));
  }
  outpatient ??= createClinicDataset().rows;
  return outpatient.map<ScopedRow>((row, index) => ({ date: String(row.Fecha), branch: String(row.Sede), values: agent === 'finance'
    ? { collected: Number(row.Ingresos), billed: Number(row.Ingresos) + (index % 5) * 1000, pending: (index % 5) * 1000 }
    : { capacity: Number(row.Capacidad), scheduled: Number(row.Agendadas), attended: Number(row.Atendidas), cancelled: Number(row.Canceladas) } }));
}

export function answerSpecialist(query: Query): SpecialistAnswer {
  const agent = allowedSpecialists(query.profile).find((item) => item.id === query.agent_id);
  if (!agent) {throw new SpecialistError('Agente fuera del alcance del perfil.', 403);}
  const rows = scopedRows(query.agent_id).filter((row) => (!query.branch || row.branch === query.branch)
    && (!query.month || row.date.startsWith(query.month)));
  const sum = (key: string, selection = rows) => selection.reduce((total, row) => total + (row.values[key] ?? 0), 0);
  const ratio = (numerator: number, denominator: number, scale = 1) => denominator ? numerator / denominator * scale : 0;
  const english = query.lang === 'en';
  const branches: readonly string[] = BRANCHES;
  const branchName = (name: string) => english ? clinicLabels('en').branches[branches.indexOf(name)] ?? name : name;
  const metric = (id: string, label: string, value: number, unit: EvidenceMetric['unit'], formula: string): EvidenceMetric => ({ id, label: english ? englishMetrics[id] : label, value, unit, formula });
  const evidence = query.agent_id === 'finance' ? [
    metric('collected', 'Cobrado', sum('collected'), 'CLP', 'SUM(Cobrado)'),
    metric('billed', 'Facturado', sum('billed'), 'CLP', 'SUM(Facturado)'),
    metric('pending', 'Pendiente de cobro', sum('pending'), 'CLP', 'SUM(Facturado) − SUM(Cobrado)'),
  ] : query.agent_id === 'revenue' ? [
    metric('attended', 'Atenciones', sum('attended'), 'count', 'SUM(Atendidas)'),
    metric('scheduled', 'Citas agendadas', sum('scheduled'), 'count', 'SUM(Agendadas)'),
    metric('cancelled', 'Cancelaciones', sum('cancelled'), 'count', 'SUM(Canceladas)'),
    metric('cancellation_rate', 'Tasa de cancelación', ratio(sum('cancelled'), sum('scheduled'), 100), '%', 'SUM(Canceladas) / SUM(Agendadas) × 100'),
    metric('utilization', 'Utilización de capacidad', ratio(sum('attended'), sum('capacity'), 100), '%', 'SUM(Atendidas) / SUM(Capacidad) × 100'),
  ] : [
    metric('visits', 'Consultas de urgencias', sum('visits'), 'count', 'SUM(Consultas)'),
    metric('mean_wait', 'Espera media', ratio(sum('wait'), sum('visits')), 'min', 'SUM(MinutosEsperaTotal) / SUM(Consultas)'),
    metric('admitted', 'Ingresos hospitalarios', sum('admitted'), 'count', 'SUM(IngresosHospitalarios)'),
  ];
  const prompt = normalize(query.prompt);
  const denied = /paciente|identidad|correo|contrase|api.?key|credencial|patient|identity|email|password|credential/.test(prompt)
    || /\b(profit|cost|expense|margin|budget|forecast|prediction|cause|median|percentile)\b/.test(prompt)
    || query.agent_id !== 'finance' && /billing|billed|collections|outstanding|financial/.test(prompt)
    || query.agent_id !== 'emergency' && /emergency|wait time|hospital admission/.test(prompt)
    || query.agent_id === 'finance' && /cancellation|appointment|capacity|schedule/.test(prompt)
    || /\b(utilidad|beneficio|costo|gasto|margen|ebitda|presupuesto|proyeccion|prediccion|causa|mediana|percentil|p95|p99)\b/.test(prompt)
    || query.agent_id !== 'finance' && /finanza|factur|cobrad|cobro|importe|saldo|ingresos monetarios/.test(prompt)
    || query.agent_id !== 'emergency' && /urgencia|triage|espera media|ingresos hospitalarios/.test(prompt)
    || query.agent_id === 'finance' && /cancelacion|citas|capacidad|agend/.test(prompt);
  const byBranch = /compar|sede|ranking|branch/.test(prompt);
  const groups = new Map<string, ScopedRow[]>();
  for (const row of rows) {
    const key = byBranch ? branchName(row.branch) : row.date.slice(0, 7);
    const group = groups.get(key) ?? []; group.push(row); groups.set(key, group);
  }
  const primary = query.agent_id === 'finance' ? 'collected' : query.agent_id === 'revenue' ? 'attended' : 'visits';
  const series = [...groups].map(([label, group]) => ({ label, value: sum(primary, group) }));
  const fmt = (item: EvidenceMetric) => `${item.label}: ${new Intl.NumberFormat(english ? 'en-US' : 'es-CL', { maximumFractionDigits: item.unit === 'count' || item.unit === 'CLP' ? 0 : 1 }).format(item.value)}${item.unit === 'count' ? '' : ` ${item.unit}`}`;
  return { agent_id: query.agent_id, profile: query.profile, status: denied ? 'out_of_scope' : 'answered',
    message: denied ? (english ? `That information is outside my scope. ${agent.descriptions.en}` : `Esa información no está disponible dentro de mi alcance. Puedo consultar: ${agent.description.toLowerCase()}`)
      : `${evidence.map(fmt).join('. ')}.`,
    mode: 'local', evidence: denied ? [] : evidence, series: denied ? [] : series,
    series_label: `${evidence[0].label} ${english ? (byBranch ? 'by branch' : 'by month') : (byBranch ? 'por sede' : 'por mes')}`,
    source: { name: agent.source, version: DEMO_VERSION, period: DEMO_PERIOD, branch: branchName(query.branch) || (english ? 'All branches' : 'Todas las sedes'),
      month: query.month || (english ? 'Full quarter' : 'Todo el trimestre'), rows: denied ? 0 : rows.length,
      grain: english ? (query.agent_id === 'emergency' ? 'Day × branch × priority' : 'Day × branch × specialty')
        : (query.agent_id === 'emergency' ? 'Día × sede × prioridad' : 'Día × sede × especialidad') },
    access_scope: english ? englishScope[query.agent_id] : agent.scope };
}

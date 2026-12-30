import { addFilter, addMetric } from './operations';
import { createVisual } from './seed';
import type {
  AgentProposal,
  Document,
  Metric,
  Operation,
  PresentationSnapshot,
  SemanticModel,
  VisualLayoutSpec,
  VisualOperation,
  Version,
} from './types';
import { customVisualOpsCostWarnings } from '../visuals/custom/costWarnings';
import type { CustomVisualSpec } from '../visuals/custom/spec';
import { addVisual, previewVisualOperations, updateVisual } from './visualOperations';
import { jsonEqual } from './jsonEqual';
import { getHeadVersion } from './versioning';
import { tr } from '../uiText';

const COMBINED_CUSTOM_SPEC: CustomVisualSpec = {
  layers: [
    { mark: 'bar', x_role: 'x_axis', y_role: 'y_axis' },
    { mark: 'line', x_role: 'x_axis', y_role: 'comparison_metric', show_points: true },
  ],
  max_data_points: 1000,
  schema_version: '1.0.0',
};

export function planAgentProposal(document: Document, prompt: string, presentation?: PresentationSnapshot): AgentProposal {
  const saved = getHeadVersion(document);
  const head = presentation ? { ...saved, presentation } : saved;
  const normalized = normalize(prompt);
  if (!head.model.metrics.some((metric) => metric.name === 'Sales')) {
    return planDatasetProposal(head, prompt, normalized);
  }
  const semanticOps: Operation[] = [];
  const visualOps: VisualOperation[] = [];
  const rationale: string[] = [];
  const warnings = [
    tr('Las instrucciones disponibles usan el modelo de ventas de muestra; revisa que sus campos existan en tu proyecto.', 'The available instructions use the sample sales model; check that its fields exist in your project.'),
    tr('Nada se publica al aplicar la propuesta: se guarda una versión del borrador. Publicar requiere una solicitud y aprobación aparte.', 'Applying the proposal publishes nothing: it saves a draft version. Publishing needs a separate request and approval.'),
  ];

  if (contains(normalized, ['ejecutiv', 'executive', 'resumen', 'overview', 'direccion'])) {
    const existingSalesCard = findBoundVisual(head.presentation, ['card', 'kpi'], {
      value: 'measure:Sales',
    });
    if (existingSalesCard) {
      const aligned = {
        ...existingSalesCard,
        geometry: { height: 164, width: 360, x: 24, y: 24 },
      };
      if (!jsonEqual(aligned, existingSalesCard)) {
        visualOps.push(updateVisual(aligned));
      }
      rationale.push(tr(`Reutiliza el KPI existente «${existingSalesCard.title}» en lugar de duplicarlo.`, `Reuses the existing KPI “${existingSalesCard.title}” instead of duplicating it.`));
    } else {
      addIfMissing(head.presentation, visualOps, createVisual('card', 0, {
        data_roles: { value: 'measure:Sales' }, geometry: { height: 164, width: 360, x: 24, y: 24 }, id: 'agent-sales-kpi', name: 'KPI Ventas', title: tr('Ventas totales', 'Total sales'),
      }));
    }
    addIfMissing(head.presentation, visualOps, createVisual('card', 1, {
      data_roles: { value: 'measure:Profit' }, geometry: { height: 164, width: 360, x: 404, y: 24 }, id: 'agent-profit-kpi', name: 'KPI Utilidad', title: tr('Utilidad', 'Profit'),
    }));
    addIfMissing(head.presentation, visualOps, createVisual('line', 2, {
      data_roles: { category: 'field:OrderDate', value: 'measure:Sales' }, geometry: { height: 280, width: 740, x: 24, y: 212 }, id: 'agent-sales-trend', name: 'Tendencia de ventas', title: tr('Ventas por mes', 'Sales by month'),
    }));
    addIfMissing(head.presentation, visualOps, createVisual('bar', 3, {
      data_roles: { category: 'field:Region', value: 'measure:Sales' }, geometry: { height: 468, width: 392, x: 784, y: 24 }, id: 'agent-region-bars', name: 'Ventas por región', title: tr('Ventas por región', 'Sales by region'),
    }));
    rationale.push(tr('Prioriza dos KPI, una tendencia temporal y una comparación regional.', 'Prioritizes two KPIs, a trend over time and a regional comparison.'));
  } else if (contains(normalized, ['custom', 'personaliza', 'combina', 'superp'])) {
    addIfMissing(head.presentation, visualOps, createVisual('custom_visual', head.presentation.visuals.length, {
      custom_spec: COMBINED_CUSTOM_SPEC,
      data_roles: { comparison_metric: 'measure:Profit', x_axis: 'field:Region', y_axis: 'measure:Sales' },
      geometry: { height: 320, width: 752, x: 24, y: 24 },
      id: nextId(head.presentation, 'custom'),
      name: 'Combinado ventas y utilidad',
      title: tr('Ventas y utilidad por región', 'Sales and profit by region'),
    }));
    rationale.push(tr('Combina barras de ventas y línea de utilidad por región en un único visual declarativo con capas.', 'Combines sales bars and a profit line by region in a single layered visual.'));
  } else if (contains(normalized, ['tendencia', 'trend', 'tiempo', 'mensual', 'linea'])) {
    visualOps.push(addVisual(createVisual('line', head.presentation.visuals.length, {
      data_roles: { category: 'field:OrderDate', value: 'measure:Sales' },
      id: nextId(head.presentation, 'trend'),
      name: 'Tendencia de ventas',
      title: tr('Evolución mensual de ventas', 'Monthly sales trend'),
    })));
    rationale.push(tr('Una línea mantiene el orden temporal y hace visible la dirección del cambio.', 'A line keeps the time order and makes the direction of change visible.'));
  } else if (contains(normalized, ['region', 'compar', 'barra', 'bar'])) {
    visualOps.push(addVisual(createVisual('bar', head.presentation.visuals.length, {
      data_roles: { category: 'field:Region', value: 'measure:Sales' },
      id: nextId(head.presentation, 'regions'),
      name: 'Comparación regional',
      title: tr('Ventas por región', 'Sales by region'),
    })));
    rationale.push(tr('Las barras facilitan comparar magnitudes entre categorías discretas.', 'Bars make it easy to compare values between categories.'));
  } else if (contains(normalized, ['margen', 'margin'])) {
    if (!head.model.metrics.some((metric) => metric.name === 'ProfitMargin')) {
      const metric: Metric = {
        data_type: 'decimal',
        description: tr('Utilidad dividida por ventas.', 'Profit divided by sales.'),
        expression: {
          children: [
            { kind: 'measure_ref', name: 'Profit' },
            { kind: 'measure_ref', name: 'Sales' },
          ], kind: 'binary', op: 'div',
        },
        format_string: '0.0%',
        name: 'ProfitMargin',
      };
      semanticOps.push(addMetric(metric));
    }
    visualOps.push(addVisual(createVisual('card', head.presentation.visuals.length, {
      data_roles: { value: 'measure:ProfitMargin' },
      id: nextId(head.presentation, 'margin'),
      name: 'KPI Margen',
      title: tr('Margen de utilidad', 'Profit margin'),
    })));
    rationale.push(tr('Crea una métrica explícita y la presenta como KPI revisable.', 'Creates an explicit metric and shows it as a KPI you can review.'));
  } else if (contains(normalized, ['filtro', 'filter'])) {
    if (!head.model.filters.some((filter) => filter.name === 'RegionFilter')) {
      semanticOps.push(addFilter({
        description: tr('Filtro regional propuesto por el asistente.', 'Regional filter proposed by the assistant.'),
        name: 'RegionFilter',
        operator: 'in',
        target: { entity: 'sales', kind: 'field_ref', name: 'Region' },
        values: ['Norte', 'Centro', 'Sur', 'Oriente'],
      }));
    }
    rationale.push(tr('Añade un filtro semántico allowlisted sin generar SQL libre.', 'Adds an allowed model filter without generating free SQL.'));
  } else if (contains(normalized, ['orden', 'layout', 'aline', 'limpi', 'simplif'])) {
    head.presentation.visuals.forEach((visual, index) => {
      visualOps.push(updateVisual({
        ...visual,
        geometry: {
          height: visual.kind === 'card' || visual.kind === 'kpi' ? 180 : 244,
          width: 552,
          x: 24 + (index % 2) * 576,
          y: 24 + Math.floor(index / 2) * 268,
        },
      }));
    });
    rationale.push(tr('Alinea el contenido en una retícula de dos columnas sin borrar visuales.', 'Aligns the content in a two-column grid without deleting visuals.'));
  } else if (contains(normalized, ['color', 'accesib', 'contraste', 'marca'])) {
    head.presentation.visuals.forEach((visual) => {
      visualOps.push(updateVisual({
        ...visual,
        format_settings: {
          ...visual.format_settings,
          accent_color: '#0b6bcb',
          background_color: '#ffffff',
          text_color: '#102a43',
        },
      }));
    });
    rationale.push(tr('Propone una paleta contenida con contraste alto para texto y selección.', 'Proposes a restrained palette with high contrast for text and selection.'));
  } else {
    rationale.push(/\b(hola|hello|hi|buenos dias|buenas tardes|buenas noches)\b/.test(normalized)
      ? tr('¡Hola! Puedo proponer un resumen ejecutivo, una tendencia de ventas o una comparación por región. Elige un ejemplo o escribe una de esas instrucciones. No he cambiado tu dashboard.', 'Hello! I can propose an executive summary, a sales trend or a comparison by region. Choose an example or type one of those instructions. I have not changed your dashboard.')
      : tr('No reconozco una instrucción de edición en ese mensaje. Prueba con uno de los ejemplos disponibles. No he cambiado tu dashboard.', 'I do not recognize an editing instruction in that message. Try one of the available examples. I have not changed your dashboard.'));
  }

  warnings.push(...referenceWarnings(head.model, semanticOps, visualOps), ...customVisualOpsCostWarnings(visualOps));
  const visualChanges = previewVisualOperations(head.presentation, visualOps);
  return {
    base_version: head.number,
    prompt,
    proposal_id: `proposal-v${head.number}-${hash(normalized || 'default')}`,
    rationale,
    semantic_ops: semanticOps,
    summary: semanticOps.length || visualOps.length
      ? proposalSummary(semanticOps.length, visualChanges)
      : rationale.join(' ') || tr('No hay cambios pendientes para esa instrucción.', 'There are no pending changes for that instruction.'),
    visual_changes: visualChanges,
    visual_ops: visualOps,
    warnings,
  };
}

function planDatasetProposal(head: Version, prompt: string, normalized: string): AgentProposal {
  const fields = head.model.entities.flatMap((entity) => entity.fields);
  const metricRef = head.presentation.visuals.find((visual) => visual.data_roles.value?.startsWith('measure:'))?.data_roles.value
    ?? (head.model.metrics[0] ? `measure:${head.model.metrics[0].name}` : undefined);
  const category = fields.find((field) => field.data_type === 'string')?.name;
  const date = fields.find((field) => field.data_type === 'date' || field.data_type === 'datetime')?.name;
  const operations: VisualOperation[] = [];
  let summary = tr('Puedo proponer una tendencia, comparar categorías, mejorar el contraste u ordenar los visuales. Los cambios requieren tu aprobación.', 'I can propose a trend, compare categories, improve the contrast or tidy the visuals. Changes need your approval.');
  if (contains(normalized, ['orden', 'layout', 'aline', 'simplif'])) {
    const rows = Math.max(1, Math.ceil(head.presentation.visuals.length / 2));
    const width = (head.presentation.canvas.width - 72) / 2;
    const height = (head.presentation.canvas.height - 24 * (rows + 1)) / rows;
    if (height >= 100) {
      head.presentation.visuals.forEach((visual, index) => operations.push(updateVisual({
        ...visual, geometry: { x: 24 + index % 2 * (width + 24),
          y: 24 + Math.floor(index / 2) * (height + 24), width, height },
      })));
      summary = tr('Propongo ordenar los visuales dentro del lienzo.', 'I propose tidying the visuals on the canvas.');
    } else {summary = tr('Hay demasiados visuales para ordenarlos con un tamaño legible. Elimina algunos o usa otra página.', 'There are too many visuals to arrange at a readable size. Delete some or use another page.');}
  } else if (contains(normalized, ['color', 'contraste', 'accesib'])) {
    head.presentation.visuals.forEach((visual) => operations.push(updateVisual({ ...visual,
      format_settings: { ...visual.format_settings, accent_color: '#0b6bcb', background_color: '#ffffff', text_color: '#102a43' },
    })));
    summary = tr('Propongo mejorar el contraste de los visuales.', 'I propose improving the contrast of the visuals.');
  } else if (metricRef && contains(normalized, ['tendencia', 'trend', 'compar', 'barra', 'bar'])) {
    const trend = contains(normalized, ['tendencia', 'trend']);
    const field = trend ? date : category;
    const existing = head.presentation.visuals.find((visual) => visual.kind === (trend ? 'line' : 'bar'));
    if (field && existing) {
      operations.push(updateVisual({ ...existing, data_roles: { category: `field:${field}`, value: metricRef },
        title: tr(`${metricRef.slice('measure:'.length).replace(/^Sum_/, '')} por ${field}`, `${metricRef.slice('measure:'.length).replace(/^Sum_/, '')} by ${field}`) }));
      summary = tr('Propongo actualizar el gráfico con campos y métricas del documento.', 'I propose updating the chart with fields and metrics from the document.');
    } else {summary = tr('Agrega un gráfico y los campos necesarios desde el inspector para poder proponer esta edición.', 'Add a chart and the fields it needs from the inspector so I can propose this edit.');}
  }
  const visualOps = operations.filter((operation) => !jsonEqual(
    head.presentation.visuals.find((visual) => visual.id === operation.visual_id), operation.payload,
  ));
  return { base_version: head.number, prompt, proposal_id: `proposal-v${head.number}-${hash(normalized)}`,
    rationale: [summary], semantic_ops: [], summary, visual_ops: visualOps,
    visual_changes: previewVisualOperations(head.presentation, visualOps),
    warnings: [tr('Reglas locales: no se consultó un modelo de IA.', 'Local rules: no AI model was used.'), tr('Aplicar guarda un borrador; no publica.', 'Applying saves a draft; it does not publish.')] };
}

function addIfMissing(
  presentation: PresentationSnapshot,
  operations: VisualOperation[],
  visual: VisualLayoutSpec,
): void {
  if (
    !presentation.visuals.some((candidate) => candidate.id === visual.id)
    && !findBoundVisual(presentation, equivalentKinds(visual.kind), visual.data_roles)
  ) {
    operations.push(addVisual(visual));
  }
}

function findBoundVisual(
  presentation: PresentationSnapshot,
  kinds: string[],
  roles: Record<string, string>,
): VisualLayoutSpec | undefined {
  return presentation.visuals.find((candidate) => (
    kinds.includes(candidate.kind) && jsonEqual(candidate.data_roles, roles)
  ));
}

function equivalentKinds(kind: string): string[] {
  return kind === 'card' || kind === 'kpi' ? ['card', 'kpi'] : [kind];
}

function nextId(presentation: PresentationSnapshot, stem: string): string {
  let index = presentation.visuals.length + 1;
  while (presentation.visuals.some((visual) => visual.id === `agent-${stem}-${index}`)) {index += 1;}
  return `agent-${stem}-${index}`;
}

function normalize(value: string): string {
  return value.normalize('NFD').replaceAll(/[\u0300-\u036F]/g, '').toLowerCase();
}

function referenceWarnings(
  model: SemanticModel,
  semanticOps: Operation[],
  visualOps: VisualOperation[],
): string[] {
  const fields = new Set(model.entities.flatMap((entity) => entity.fields.map((field) => field.name)));
  const measures = new Set(model.metrics.map((metric) => metric.name));
  for (const operation of semanticOps) {
    if (operation.target === 'metric' && operation.kind !== 'remove') {measures.add(operation.name);}
  }
  const unresolved = new Set<string>();
  for (const operation of visualOps) {
    for (const reference of Object.values(operation.payload?.data_roles ?? {})) {
      const [kind, name] = reference.split(':', 2);
      if (kind === 'field' && !fields.has(name)) {unresolved.add(reference);}
      if (kind === 'measure' && !measures.has(name)) {unresolved.add(reference);}
    }
  }
  return [...unresolved].map((reference) => (
    tr(`No se pudo resolver ${reference} en el modelo actual; el visual puede quedar sin datos.`, `${reference} was not found in the current model; the visual may have no data.`)
  ));
}

function contains(value: string, words: string[]): boolean {
  return words.some((word) => value.includes(word));
}

function proposalSummary(semanticCount: number, changes: AgentProposal['visual_changes']): string {
  const added = changes.filter((change) => change.kind === 'added').length;
  const changed = changes.filter((change) => change.kind === 'changed').length;
  const removed = changes.filter((change) => change.kind === 'removed').length;
  return tr(`${added} visual(es) nuevo(s), ${changed} ajustado(s), ${removed} eliminado(s) y ${semanticCount} cambio(s) semántico(s).`, `${added} new, ${changed} adjusted and ${removed} deleted visual(s), and ${semanticCount} model change(s).`);
}

function hash(value: string): string {
  let result = 2_166_136_261;
  for (let index = 0; index < value.length; index += 1) {
    result ^= value.charCodeAt(index);
    result = Math.imul(result, 16_777_619);
  }
  return (result >>> 0).toString(36);
}

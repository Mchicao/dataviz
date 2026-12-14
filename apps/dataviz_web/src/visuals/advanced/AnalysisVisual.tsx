import React, { useEffect, useMemo, useState } from 'react';
import type { QueryResults, RenderPlan, Scalar, VisualSpec } from '../../runtime/types';
import { formatScalar } from '../base/data';
import type { AnalysisRequest, FieldRef, RequestAnalysis } from './analysisClient';
import { AnalysisRequestError } from './analysisClient';
import { pathToTree } from './analysisState';
import type { AnalysisNode, AnalysisScalar, AnalysisState, QuestionContext } from './analysisState';
import './analysis.css';

interface Props {
  spec: VisualSpec;
  data?: QueryResults;
  plan: RenderPlan;
  analyze?: RequestAnalysis;
  state?: AnalysisState;
  onChange: (state: AnalysisState) => void;
}

type Json = Record<string, unknown>;
const MAX_NODES = 128;

function failureText(error: unknown) {
  const status = error instanceof AnalysisRequestError ? error.status : undefined;
  if (status === 401 || status === 403) {return 'No tienes acceso a estos datos.';}
  if (status === 413) {return 'Hay demasiados grupos para analizarlos completos. Aplica un filtro.';}
  if (status === 409) {return 'El modelo semántico no está disponible para esta versión.';}
  return 'No se pudo completar el análisis.';
}

function useAnalysis(analyze: RequestAnalysis | undefined, request: AnalysisRequest | undefined): { loading?: boolean; result?: Json; error?: string } {
  const key = request ? JSON.stringify(request) : '';
  const [answer, setAnswer] = useState<{ key: string; analyze: RequestAnalysis; result?: Json; error?: string }>();
  useEffect(() => {
    if (!analyze || !key) {return;}
    const controller = new AbortController();
    analyze(JSON.parse(key) as AnalysisRequest, controller.signal).then((result) => {
      if (!controller.signal.aborted) {setAnswer({ key, analyze, result });}
    }).catch((error: unknown) => {
      if (!controller.signal.aborted) {setAnswer({ error: failureText(error), key, analyze });}
    });
    return () => controller.abort();
  }, [analyze, key]);
  if (!key) {return {};}
  if (!analyze) {return { error: 'Conecta el informe para consultar datos.' };}
  if (answer?.key !== key || answer.analyze !== analyze) {return { loading: true };}
  return answer;
}

function alias(ref?: string) {return ref ? ref.slice(ref.indexOf(':') + 1) : '';}
function label(value: unknown) {return value === null || value === undefined ? '(En blanco)' : String(value);}
function pct(value: unknown) {return typeof value === 'number' ? `${(100 * value).toFixed(1)} %` : '—';}
function fixed(value: unknown, digits = 2) {return typeof value === 'number' && Number.isFinite(value) ? value.toFixed(digits) : '—';}
function pValue(value: unknown) {return typeof value === 'number' ? (value < 0.001 ? '< 0,001' : value.toFixed(3)) : '-';}
function column(data: QueryResults | undefined, ref?: string): Scalar[] {
  const values = ref ? data?.[ref] : undefined;
  return Array.isArray(values) ? values as Scalar[] : [];
}
function records(value: unknown): Json[] {
  return Array.isArray(value) ? value.filter((item): item is Json => !!item && typeof item === 'object') : [];
}

function Bars({ rows, format }: { rows: { name: unknown; value: unknown }[]; format: (value: Scalar) => string }) {
  const max = rows.reduce((top, row) => Math.max(top, Math.abs(Number(row.value) || 0)), 0);
  return <ul>{rows.map((row, index) => <li key={`${index}-${JSON.stringify(row.name)}`}><div>
    <span>{label(row.name)}</span><strong>{format(row.value as Scalar)}</strong>
    {max > 0 && <i style={{ width: `${100 * Math.abs(Number(row.value) || 0) / max}%` }} />}
  </div></li>)}</ul>;
}

interface TreeContext {
  spec: VisualSpec;
  analyze?: RequestAnalysis;
  nodes: AnalysisNode[];
  mode: 'high' | 'low';
  fieldFor: (alias: string) => FieldRef | undefined;
  nameFor: (alias: string) => string;
  format: (value: Scalar) => string;
  add: (alias: string, parent?: string, value?: AnalysisScalar) => void;
  remove: (key: string) => void;
}

function chain(nodes: AnalysisNode[], node: AnalysisNode) {
  const byKey = new Map(nodes.map((item) => [item.key, item]));
  const path: { alias: string; value: AnalysisScalar }[] = [];
  const used = [node.alias];
  for (let current = node; current.parent !== undefined;) {
    const parent = byKey.get(current.parent);
    if (!parent) {break;}
    path.unshift({ alias: parent.alias, value: current.value ?? null });
    used.push(parent.alias);
    current = parent;
  }
  return { path, used };
}

function SplitPicker({ ctx, remaining, parent, value }: {
  ctx: TreeContext; remaining: string[]; parent?: string; value?: AnalysisScalar;
}) {
  const [status, setStatus] = useState<string>();
  if (!remaining.length || ctx.nodes.length >= MAX_NODES) {return null;}
  const recommend = () => {
    const { analyze, spec } = ctx;
    if (!analyze) {return;}
    const parentNode = ctx.nodes.find((node) => node.key === parent);
    const path = parentNode ? [...chain(ctx.nodes, parentNode).path, { alias: parentNode.alias, value: value ?? null }] : [];
    setStatus('Buscando…');
    analyze({
      candidates: remaining.flatMap((name) => {
        const field = ctx.fieldFor(name);
        return field ? [{ alias: name, field }] : [];
      }),
      mode: ctx.mode, operation: 'decomposition',
      path: path.flatMap((step) => {
        const field = ctx.fieldFor(step.alias);
        return field ? [{ field, value: step.value }] : [];
      }),
      query: spec.query, value: alias(spec.data_roles?.value),
    }, new AbortController().signal).then((response) => {
      const chosen = (response.result as Json | undefined)?.recommendation as Json | null | undefined;
      if (typeof chosen?.alias === 'string') {
        setStatus(undefined);
        ctx.add(chosen.alias, parent, value);
      } else {setStatus('No hay valores para recomendar.');}
    }).catch((error: unknown) => setStatus(failureText(error)));
  };
  return <span className="dv-split-picker">
    <select aria-label={parent ? `Desglosar ${label(value)}` : 'Desglosar por'} value="" disabled={!ctx.analyze}
      onChange={(event) => {
        if (event.target.value === '*') {recommend();} else {ctx.add(event.target.value, parent, value);}
      }}>
      <option value="" disabled>{parent ? '+' : 'Desglosar por…'}</option>
      <option value="*">{ctx.mode === 'high' ? 'Mayor valor' : 'Menor valor'}</option>
      {remaining.map((name) => <option key={name} value={name}>{ctx.nameFor(name)}</option>)}
    </select>
    {status && <small role="status">{status}</small>}
  </span>;
}

function Split({ ctx, node }: { ctx: TreeContext; node: AnalysisNode }) {
  const { path, used } = useMemo(() => chain(ctx.nodes, node), [ctx.nodes, node]);
  const field = ctx.fieldFor(node.alias);
  const request = useMemo<AnalysisRequest | undefined>(() => {
    const steps = path.flatMap((step) => {
      const ref = ctx.fieldFor(step.alias);
      return ref ? [{ field: ref, value: step.value }] : [];
    });
    return field && steps.length === path.length ? {
      candidates: [{ alias: node.alias, field }], mode: ctx.mode, operation: 'decomposition', path: steps,
      query: ctx.spec.query, value: alias(ctx.spec.data_roles?.value),
    } : undefined;
  }, [ctx, field, node.alias, path]);
  const { error, loading, result } = useAnalysis(ctx.analyze, request);
  const branch = records((result?.result as Json | undefined)?.branches)[0];
  const members = records(branch?.members);
  const remaining = (ctx.spec.explain_by ?? []).map((item) => item.alias).filter((name) => !used.includes(name));
  const max = members.reduce((top, row) => Math.max(top, Math.abs(Number(row.metric) || 0)), 0);
  return <section className="dv-split">
    <header><strong>{node.parent !== undefined && `${label(node.value)} → `}{ctx.nameFor(node.alias)}</strong>
      <button type="button" aria-label={`Quitar ${ctx.nameFor(node.alias)}`} onClick={() => ctx.remove(node.key)}>×</button>
    </header>
    {!request && <p role="alert">El desglose guardado ya no está disponible.</p>}
    {loading && <p role="status">Consultando…</p>}
    {error && <p role="alert">{error}</p>}
    {result && !members.length && <p role="status">Sin datos para esta rama.</p>}
    <ul>{members.map((member) => {
      const value = member.value as AnalysisScalar;
      const children = ctx.nodes.filter((child) => child.parent === node.key && child.value === value);
      return <li key={JSON.stringify(value)}>
        <div><span>{label(value)}</span><strong title={String(member.metric)}>{ctx.format(member.metric as Scalar)}</strong>
          {max > 0 && <i style={{ width: `${100 * Math.abs(Number(member.metric) || 0) / max}%` }} />}
          <SplitPicker ctx={ctx} remaining={remaining} parent={node.key} value={value} />
        </div>
        {children.length > 0 && <div className="dv-children">{children.map((child) => <Split key={child.key} ctx={ctx} node={child} />)}</div>}
      </li>;
    })}</ul>
  </section>;
}

function Tree({ spec, data, analyze, state, onChange }: Props) {
  const nodes = useMemo(() => state?.tree ?? (state?.path ? pathToTree(state.path) : []), [state?.tree, state?.path]);
  const mode = state?.mode ?? 'high';
  const metric = spec.data_roles?.value;
  const [root] = column(data, metric);
  const fields = spec.explain_by ?? [];
  const ctx = useMemo<TreeContext>(() => {
    const byAlias = new Map(fields.map((item) => [item.alias, item]));
    const commit = (tree: AnalysisNode[]) => onChange({ ...state, path: undefined, tree });
    return {
      add: (name, parent, value) => {
        const keys = new Set(nodes.map((node) => node.key));
        let index = nodes.length;
        while (keys.has(`n${index}`)) {index += 1;}
        commit([...nodes, { alias: name, key: `n${index}`, ...(parent === undefined ? {} : { parent, value: value ?? null }) }]);
      },
      analyze, fieldFor: (name) => {
        const item = byAlias.get(name);
        return item ? { entity: item.entity, name: item.name } : undefined;
      },
      format: (value) => formatScalar(value, metric, spec.format_string ?? undefined),
      mode, nameFor: (name) => byAlias.get(name)?.name ?? name, nodes,
      remove: (key) => {
        const removed = new Set([key]);
        for (const node of nodes) {if (node.parent && removed.has(node.parent)) {removed.add(node.key);}}
        commit(nodes.filter((node) => !removed.has(node.key)));
      },
      spec,
    };
  }, [analyze, fields, metric, mode, nodes, onChange, spec, state]);
  if (!spec.query || !fields.length || root === null || root === undefined) {
    return <p role="status">No hay un total disponible para desglosar.</p>;
  }
  const roots = nodes.filter((node) => node.parent === undefined);
  return <>
    <header><strong>{alias(metric)} · <span title={String(root)}>{ctx.format(root)}</span></strong>
      <select aria-label="Recomendación" value={mode} onChange={(event) => onChange({ ...state, mode: event.target.value === 'low' ? 'low' : 'high' })}>
        <option value="high">Recomendar mayor valor</option><option value="low">Recomendar menor valor</option>
      </select>
      {nodes.length > 0 && <button type="button" onClick={() => onChange({ mode })}>Restablecer</button>}
      <SplitPicker ctx={ctx} remaining={fields.map((item) => item.alias)} />
    </header>
    {!analyze && <p role="status">Conecta el informe para explorar el desglose.</p>}
    {nodes.length === 0 && analyze && <p>Elige una dimensión o la recomendación para desglosar el total.</p>}
    <div className="dv-tree">{roots.map((node) => <Split key={node.key} ctx={ctx} node={node} />)}</div>
  </>;
}

function influencerText(item: Json, outcome: string) {
  const ratio = item.probability_ratio;
  if (typeof ratio !== 'number' || !Number.isFinite(ratio) || ratio === 0) {return '';}
  return ratio >= 1 ? `${fixed(ratio)}× más probable que ${outcome}` : `${fixed(1 / ratio)}× menos probable que ${outcome}`;
}

const STATUS_TEXT: Record<string, string> = {
  aliased: 'Redundante con otro factor; sin ajuste.',
  insufficient_support: 'Pocas observaciones; no se evalúa.',
  reference: 'Nivel de referencia del modelo.',
  separated: 'Resultado constante en este grupo; prueba sin ajuste.',
  unadjusted: 'Prueba sin ajuste multivariado.',
};

function Influencers({ spec, data, analyze, state, onChange }: Props) {
  const roles = useMemo(() => spec.data_roles ?? {}, [spec.data_roles]);
  const outcomes = column(data, roles.value);
  const choices = useMemo(() => [...new Set(outcomes.filter((value) => value !== null).map((value) => JSON.stringify(value)))], [outcomes]);
  const selected = state?.target && choices.includes(state.target) ? state.target : choices[0];
  const request = useMemo<AnalysisRequest | undefined>(() => {
    const factors = Object.entries(roles).filter(([role]) => /^x_axis(?:_\d+)?$/.test(role))
      .sort(([a], [b]) => (Number(a.split('_')[2]) || 1) - (Number(b.split('_')[2]) || 1)).map(([, ref]) => alias(ref));
    return spec.query && selected && roles.observations && factors.length ? {
      count: alias(roles.observations), factors, operation: 'key_influencers', outcome: alias(roles.value),
      query: spec.query, target: JSON.parse(selected) as AnalysisScalar,
    } : undefined;
  }, [roles, selected, spec.query]);
  const { error, loading, result } = useAnalysis(analyze, request);
  const [view, setView] = useState<'factors' | 'segments'>('factors');
  const [all, setAll] = useState(false);
  if (!request) {return <p role="status">No hay resultados comparables para analizar.</p>;}
  const output = (result?.result ?? {}) as Json;
  const model = (output.model ?? {}) as Json;
  const influencers = records(output.influencers);
  const shown = all ? influencers : influencers.filter((item) => item.significant === true);
  const segments = records(output.segments).filter((item) => all || item.significant === true);
  const target = selected ? String(JSON.parse(selected)) : '';
  return <>
    <header><strong>Qué influye en que {alias(roles.value)} sea</strong>
      <select aria-label="Resultado" value={selected} onChange={(event) => onChange({ ...state, target: event.target.value })}>
        {choices.map((choice) => <option key={choice} value={choice}>{String(JSON.parse(choice))}</option>)}
      </select>
    </header>
    {loading && <p role="status">Calculando…</p>}
    {error && <p role="alert">{error}</p>}
    {result && <>
      <p>{Number(output.hits).toLocaleString()} de {Number(output.total).toLocaleString()} ({pct(output.base_rate)}).
        {model.converged === true ? ` Regresión logística ajustada por todos los factores (p del modelo ${pValue(model.lr_p_value)}); p ajustado por Benjamini-Hochberg.`
          : ' El modelo no convergió; se muestran pruebas sin ajuste.'} Asociación, no causalidad.</p>
      <div role="group" aria-label="Vista">
        <button type="button" aria-pressed={view === 'factors'} onClick={() => setView('factors')}>Factores</button>
        <button type="button" aria-pressed={view === 'segments'} onClick={() => setView('segments')}>Segmentos</button>
        <label><input type="checkbox" checked={all} onChange={(event) => setAll(event.target.checked)} /> Incluir no significativos</label>
      </div>
      {view === 'factors' ? <ul>{shown.map((item) => <li key={JSON.stringify([item.factor, item.member])}><div>
        <span>{String(item.factor)} es {label(item.member)}<br /><small>{item.status === 'adjusted'
          ? `OR ajustado ${fixed(item.odds_ratio)} (IC ${fixed(item.ci_low)}–${fixed(item.ci_high)}) · p aj. ${pValue(item.p_adjusted)} · n ${item.count}`
          : `${STATUS_TEXT[String(item.status)] ?? ''} p aj. ${pValue(item.p_adjusted)} · n ${item.count}`}</small></span>
        <strong>{influencerText(item, target)}</strong>
      </div></li>)}</ul>
        : <ul>{segments.map((item, index) => <li key={index}><div>
          <span>{records(item.conditions).map((c) => `${String(c.factor)} ${c.op === 'ne' ? '≠' : '='} ${label(c.value)}`).join(' y ')}
            <br /><small>{pct(item.population_share)} de la población · p aj. {pValue(item.p_adjusted)}</small></span>
          <strong>{pct(item.rate)} vs {pct(output.base_rate)}</strong>
        </div></li>)}</ul>}
      {view === 'factors' && !shown.length && <p role="status">Ningún factor es significativo con estos datos.</p>}
      {view === 'segments' && !segments.length && <p role="status">No hay segmentos significativos.</p>}
    </>}
  </>;
}

const GRAIN: Record<string, string> = { month: 'mes', quarter: 'trimestre', year: 'año' };

function restate(value: unknown) {
  const context = value as QuestionContext | undefined;
  if (!context?.measure) {return '';}
  const groups = context.group_by.map((group) => group.grain ? `${group.name} (${GRAIN[group.grain]})` : group.name);
  const filters = context.filters.map((filter) => `${filter.name} = ${filter.values.map(label).join(' o ')}`);
  const top = context.top ? `, ${context.top.direction === 'desc' ? 'mayores' : 'menores'} ${context.top.count}` : '';
  return `${context.measure.name}${groups.length ? ` por ${groups.join(' y ')}` : ''}${filters.length ? ` donde ${filters.join(' y ')}` : ''}${top}`;
}

function Line({ labels, values, format }: { labels: unknown[]; values: unknown[]; format: (value: Scalar) => string }) {
  const numbers = values.map(Number);
  const finite = numbers.filter(Number.isFinite);
  if (finite.length < 2) {return <Bars rows={labels.map((name, i) => ({ name, value: values[i] }))} format={format} />;}
  const low = Math.min(...finite);
  const span = Math.max(...finite) - low || 1;
  const points = numbers.map((value, i) => Number.isFinite(value) ? `${(100 * i) / (numbers.length - 1)},${40 - (36 * (value - low)) / span - 2}` : '').filter(Boolean);
  return <figure className="dv-line">
    <svg viewBox="0 0 100 40" preserveAspectRatio="none" role="img" aria-label={`Serie de ${labels.length} puntos`}>
      <polyline points={points.join(' ')} fill="none" stroke="#177ab6" strokeWidth="1.5" vectorEffect="non-scaling-stroke" />
    </svg>
    <figcaption><span>{label(labels[0])}</span><span>{format(finite.at(-1) as Scalar)}</span><span>{label(labels.at(-1))}</span></figcaption>
  </figure>;
}

function Answer({ output }: { output: Json }) {
  const result = output.result as Json;
  const aliases = (Array.isArray(result.aliases) ? result.aliases : []).map(String);
  const data = (output.data ?? {}) as Record<string, unknown[]>;
  const measure = aliases.at(-1) ?? '';
  const values = data[measure] ?? [];
  const labels = aliases.length > 1 ? data[aliases[0]] ?? [] : [];
  const format = (value: Scalar) => formatScalar(value, `measure:${measure}`);
  const intent = String(result.intent);
  return <>
    <p><strong>{restate(result.interpretation)}</strong></p>
    {intent === 'kpi_card' ? <p className="dv-answer-value">{format((values[0] ?? null) as Scalar)}</p>
      : intent === 'line' ? <Line labels={labels} values={values} format={format} />
        : intent === 'pivot_matrix' ? <table><thead><tr>{aliases.map((name) => <th key={name} scope="col">{name}</th>)}</tr></thead>
          <tbody>{values.map((_, row) => <tr key={row}>{aliases.map((name) => <td key={name}>{name === measure ? format((data[name]?.[row] ?? null) as Scalar) : label(data[name]?.[row])}</td>)}</tr>)}</tbody></table>
          : <Bars rows={labels.map((name, i) => ({ name, value: values[i] }))} format={format} />}
    {output.truncated === true && <p role="status">Se muestran las primeras {Number(output.row_count)} filas.</p>}
  </>;
}

function Questions({ spec, plan, analyze, state, onChange }: Props) {
  const datasource = useMemo(() => {
    const own = spec.query?.from_datasource;
    if (typeof own === 'string' && own) {return own;}
    const found = plan.visuals.map((visual) => visual.query?.from_datasource).find((value) => typeof value === 'string' && value);
    return typeof found === 'string' ? found : '';
  }, [plan, spec.query]);
  const [text, setText] = useState(state?.question ?? '');
  const request = useMemo<AnalysisRequest | undefined>(() => state?.question && datasource
    ? { context: state.context ?? null, datasource, operation: 'ask', question: state.question } : undefined,
  [datasource, state?.context, state?.question]);
  const { error, loading, result } = useAnalysis(analyze, request);
  const answer = result?.result as Json | undefined;
  const id = React.useId();
  const ask = (question: string, followUp: boolean) => {
    const context = followUp && answer?.status === 'answered' ? answer.interpretation as QuestionContext : undefined;
    onChange({ question, ...(context ? { context } : {}) });
  };
  return <>
    <form onSubmit={(event) => {
      event.preventDefault();
      if (text.trim()) {ask(text.trim(), true);}
    }}>
      <label htmlFor={id}>Pregunta sobre el informe</label>
      <header><input id={id} value={text} maxLength={500} onChange={(event) => setText(event.target.value)} placeholder="Ej.: ventas por región" />
        <button disabled={!text.trim() || !analyze || !datasource} type="submit">Preguntar</button>
        {state?.question && <button type="button" onClick={() => {setText(''); onChange({});}}>Nueva pregunta</button>}
      </header>
    </form>
    {!analyze && <p role="status">Conecta el informe para consultar datos.</p>}
    {!datasource && <p role="status">No hay datos consultables en este informe.</p>}
    {loading && <p role="status">Consultando…</p>}
    {error && <p role="alert">{error}</p>}
    {answer?.status === 'answered' && result && <Answer output={result} />}
    {answer?.status === 'ambiguous' && <div role="alert"><p>«{String(answer.term)}» puede referirse a:</p>
      <ul>{records(answer.candidates).map((candidate) => <li key={JSON.stringify(candidate)}><button type="button"
        onClick={() => setText(`${text} ${String(candidate.value ?? candidate.name)}`.trim())}>
        {String(candidate.name)}{candidate.entity ? ` (${String(candidate.entity)})` : ''}{candidate.value === undefined ? '' : ` = ${label(candidate.value)}`}
      </button></li>)}</ul></div>}
    {answer?.status === 'unrecognized' && <div role="alert"><p>No reconocí la pregunta. Prueba con una métrica:</p>
      <ul>{(Array.isArray(answer.suggestions) ? answer.suggestions : []).map((name) => <li key={String(name)}>
        <button type="button" onClick={() => setText(String(name))}>{String(name)}</button></li>)}</ul></div>}
  </>;
}

export default function AnalysisVisual(props: Props) {
  return <div className="dv-analysis">{props.spec.kind === 'decomposition_tree' ? <Tree {...props} />
    : props.spec.kind === 'key_influencers' ? <Influencers {...props} /> : <Questions key={props.state?.question} {...props} />}</div>;
}

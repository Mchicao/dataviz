import React, { useEffect, useMemo, useRef, useState } from 'react';
import type { QueryResults, RenderPlan, Scalar, VisualSpec } from '../../runtime/types';
import { formatScalar } from '../base/data';
import { labelOf } from '../base/title';
import type { AnalysisRequest, FieldRef, RequestAnalysis } from './analysisClient';
import { AnalysisRequestError } from './analysisClient';
import { pathToTree } from './analysisState';
import type { AnalysisNode, AnalysisScalar, AnalysisState, QuestionContext } from './analysisState';
import { slicedVisual } from '../../runtime/slicedQuery';
import type { QueryContext } from '../../runtime/slicedQuery';
import { queryBody } from '../../runtime/queryBody';
import './analysis.css';
import { tr, uiLang } from '../../uiText';

interface Props {
  queryContext?: QueryContext;
  spec: VisualSpec;
  data?: QueryResults;
  plan: RenderPlan;
  analyze?: RequestAnalysis;
  state?: AnalysisState;
  onChange: (state: AnalysisState) => void;
}

type Json = Record<string, unknown>;
const MAX_NODES = 128;
const MAX_FACTORS = 12;

function failureText(error: unknown) {
  const status = error instanceof AnalysisRequestError ? error.status : undefined;
  if (status === 401 || status === 403) {return tr('No tienes acceso a estos datos.', 'You do not have access to this data.');}
  if (status === 413) {return tr('Hay demasiados grupos para analizarlos completos. Aplica un filtro.', 'There are too many groups to analyze completely. Apply a filter.');}
  if (status === 409) {return tr('El modelo semántico no está disponible para esta versión.', 'The data model is not available for this version.');}
  const text = tr('No se pudo completar el análisis.', 'The analysis could not be completed.');
  return error instanceof AnalysisRequestError && error.detail ? `${text} ${error.detail}` : text;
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
  if (!analyze) {return { error: tr('Conecta el informe para consultar datos.', 'Connect the report to query data.') };}
  if (answer?.key !== key || answer.analyze !== analyze) {return { loading: true };}
  return answer;
}

function alias(ref?: string) {return ref ? ref.slice(ref.indexOf(':') + 1) : '';}
function namesOf(spec: VisualSpec) {
  const refs = new Map(Object.values(spec.data_roles ?? {}).map((ref) => [alias(ref), ref]));
  return (name: string) => labelOf(spec, refs.get(name) ?? name);
}
function label(value: unknown) {return value === null || value === undefined ? tr('(En blanco)', '(Blank)') : String(value);}
function pct(value: unknown) {return typeof value === 'number' ? `${(100 * value).toFixed(1)} %` : '—';}
function fixed(value: unknown, digits = 2) {return typeof value === 'number' && Number.isFinite(value) ? value.toFixed(digits) : '—';}
function pValue(value: unknown) {return typeof value === 'number' ? (value < 0.001 ? tr('< 0,001', '< 0.001') : value.toFixed(3)) : '-';}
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
  const pending = useRef<AbortController | null>(null);
  const latest = useRef(ctx);
  useEffect(() => {latest.current = ctx;}, [ctx]);
  useEffect(() => () => pending.current?.abort(), []);
  if (!remaining.length || ctx.nodes.length >= MAX_NODES) {return null;}
  const recommend = () => {
    const { analyze, spec } = ctx;
    if (!analyze || pending.current) {return;}
    const controller = new AbortController();
    pending.current = controller;
    const parentNode = ctx.nodes.find((node) => node.key === parent);
    const path = parentNode ? [...chain(ctx.nodes, parentNode).path, { alias: parentNode.alias, value: value ?? null }] : [];
    setStatus(tr('Buscando…', 'Searching…'));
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
    }, controller.signal).then((response) => {
      if (controller.signal.aborted) {return;}
      pending.current = null;
      const chosen = (response.result as Json | undefined)?.recommendation as Json | null | undefined;
      if (typeof chosen?.alias === 'string') {
        setStatus(undefined);
        latest.current.add(chosen.alias, parent, value);
      } else {setStatus(tr('No hay valores para recomendar.', 'There are no values to recommend.'));}
    }).catch((error: unknown) => {
      if (controller.signal.aborted) {return;}
      pending.current = null;
      setStatus(failureText(error));
    });
  };
  const choose = (name: string) => {
    pending.current?.abort();
    pending.current = null;
    setStatus(undefined);
    ctx.add(name, parent, value);
  };
  const splitBy = tr('Desglosar por', 'Break down by');
  return <span className="dv-split-picker">
    <select aria-label={parent ? `${tr('Desglosar', 'Break down')} ${label(value)}` : splitBy} value="" disabled={!ctx.analyze}
      onChange={(event) => {
        if (event.target.value === '*') {recommend();} else {choose(event.target.value);}
      }}>
      <option value="" disabled>{parent ? '+' : `${splitBy}…`}</option>
      <option value="*">{ctx.mode === 'high' ? tr('Mayor valor', 'Highest value') : tr('Menor valor', 'Lowest value')}</option>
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
      <button type="button" aria-label={`${tr('Quitar', 'Remove')} ${ctx.nameFor(node.alias)}`} onClick={() => ctx.remove(node.key)}>×</button>
    </header>
    {!request && <p role="alert">{tr('El desglose guardado ya no está disponible.', 'The saved breakdown is no longer available.')}</p>}
    {loading && <p role="status">{tr('Consultando…', 'Querying…')}</p>}
    {error && <p role="alert">{error}</p>}
    {result && !members.length && <p role="status">{tr('Sin datos para esta rama.', 'No data for this branch.')}</p>}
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
      mode, nameFor: (name) => spec.role_labels?.[`field:${name}`] ?? byAlias.get(name)?.name ?? name, nodes,
      remove: (key) => {
        const removed = new Set([key]);
        for (const node of nodes) {if (node.parent && removed.has(node.parent)) {removed.add(node.key);}}
        commit(nodes.filter((node) => !removed.has(node.key)));
      },
      spec,
    };
  }, [analyze, fields, metric, mode, nodes, onChange, spec, state]);
  if (!spec.query || !fields.length || root === null || root === undefined) {
    return <p role="status">{tr('No hay un total disponible para desglosar.', 'There is no total to break down.')}</p>;
  }
  const roots = nodes.filter((node) => node.parent === undefined);
  return <>
    <header><strong>{labelOf(spec, metric ?? '')} · <span title={String(root)}>{ctx.format(root)}</span></strong>
      <select aria-label={tr('Recomendación', 'Recommendation')} value={mode} onChange={(event) => onChange({ ...state, mode: event.target.value === 'low' ? 'low' : 'high' })}>
        <option value="high">{tr('Mayor valor', 'Highest value')}</option><option value="low">{tr('Menor valor', 'Lowest value')}</option>
      </select>
      {nodes.length > 0 && <button type="button" onClick={() => onChange({ mode })}>{tr('Restablecer', 'Reset')}</button>}
      <SplitPicker ctx={ctx} remaining={fields.map((item) => item.alias)} />
    </header>
    {!analyze && <p role="status">{tr('Conecta el informe para explorar el desglose.', 'Connect the report to explore the breakdown.')}</p>}
    {nodes.length === 0 && analyze && <p>{tr('Elige una dimensión para desglosar el total.', 'Choose a dimension to break down the total.')}</p>}
    <div className="dv-tree">{roots.map((node) => <Split key={node.key} ctx={ctx} node={node} />)}</div>
  </>;
}

function influencerText(item: Json, outcome: string) {
  const ratio = item.probability_ratio;
  if (typeof ratio !== 'number' || !Number.isFinite(ratio) || ratio === 0) {return '';}
  return `${fixed(ratio >= 1 ? ratio : 1 / ratio)}× ${ratio >= 1 ? tr('más probable que', 'more likely to be') : tr('menos probable que', 'less likely to be')} ${outcome}`;
}

const statusText = (): Record<string, string> => ({
  aliased: tr('Redundante con otro factor; sin ajuste.', 'Redundant with another factor; not adjusted.'),
  insufficient_support: tr('Pocas observaciones; no se evalúa.', 'Few observations; not evaluated.'),
  reference: tr('Nivel de referencia del modelo.', 'Reference level of the model.'),
  separated: tr('Resultado constante en este grupo; prueba sin ajuste.', 'Constant outcome in this group; unadjusted test.'),
  unadjusted: tr('Prueba sin ajuste multivariado.', 'Test without multivariate adjustment.'),
});

function factorKind(expression: Json | undefined, datasource: unknown, outcome: Json | undefined) {
  if (expression?.kind === 'field_ref') {return 'field';}
  if (expression?.kind !== 'agg' || expression.distinct || !['avg', 'sum'].includes(String(expression.name))
    || !Array.isArray(expression.children) || expression.children.length !== 1) {return;}
  const [field] = records(expression.children);
  if (field?.kind === 'field_ref' && typeof field.name === 'string' && field.name && field.name !== outcome?.name
    && (!field.entity || field.entity === datasource) && (!outcome?.entity || outcome.entity === datasource)) {
    return 'numeric';
  }
  return;
}

function MeanRanking({ output, direction, format, nameOf }: {
  nameOf: (name: string) => string;
  output: Json; direction: 'increase' | 'decrease'; format?: string | null;
}) {
  const rows = records(output.influencers).flatMap(({ factor, member, count, mean, other_mean: other, delta }) =>
    typeof factor === 'string' && typeof count === 'number' && Number.isSafeInteger(count) && count > 0
      && typeof mean === 'number' && Number.isFinite(mean) && typeof other === 'number' && Number.isFinite(other)
      && typeof delta === 'number' && Number.isFinite(delta) && (direction === 'increase' ? delta > 0 : delta < 0)
      ? [{ factor, member, count, mean, other, delta }] : []);
  if (output.direction !== direction || typeof output.total !== 'number' || !Number.isSafeInteger(output.total) || output.total <= 0
    || typeof output.mean !== 'number' || !Number.isFinite(output.mean) || !Array.isArray(output.influencers) || rows.length !== output.influencers.length) {
    return <p role="alert">{tr('No se pudieron comparar las medias.', 'The means could not be compared.')}</p>;
  }
  const percent = format?.replace(/"[^"]*"|\\./g, '').includes('%');
  const digits = !percent && rows.every(row => Math.abs(row.delta) < 1) ? 4 : 2;
  const value = (n: number) => percent ? `${fixed(100 * n)} %` : fixed(n, digits);
  const low = rows.reduce((min, row) => Math.min(min, row.mean, row.other), 0);
  const high = rows.reduce((max, row) => Math.max(max, row.mean, row.other), 0);
  const span = high - low || 1;
  const bar = (n: number) => <span className="dv-mean-track" aria-hidden="true"><i style={{
    left: `${(Math.min(0, n) - low) / span * 100}%`, width: `${Math.abs(n) / span * 100}%`,
  }} /></span>;
  return <>
    <p>{tr('Media general:', 'Overall mean:')} {value(output.mean)} · {output.total.toLocaleString(uiLang())} {tr('observaciones.', 'observations.')}
      {' '}{tr('Comparación descriptiva entre cada grupo y el resto.', 'Descriptive comparison of each group with the rest.')}{percent && tr(' Diferencias en puntos porcentuales (pp).', ' Differences in percentage points (pp).')}</p>
    {rows.length ? <ul className="dv-mean-ranking">{rows.map(({ factor, member, count, mean, other, delta }) =>
      <li key={JSON.stringify([factor, member])}>
        <span>{nameOf(factor)} {tr('es', 'is')} {label(member)}<br /><small>n = {count.toLocaleString(uiLang())}</small></span>
        <span className="dv-means">
          <span>{tr('Grupo', 'Group')}</span>{bar(mean)}<span>{value(mean)}</span>
          <span>{tr('Resto', 'Rest')}</span>{bar(other)}<span>{value(other)}</span>
        </span>
        <strong>{delta > 0 ? '+' : ''}{percent ? `${fixed(100 * delta)} pp` : fixed(delta, digits)}</strong>
      </li>)}</ul> : <p role="status">{tr('Ningún grupo comparable se aparta del resto en esa dirección.', 'No comparable group differs from the rest in that direction.')}</p>}
  </>;
}

function Influencers({ spec, data, analyze, state, onChange }: Props) {
  const roles = useMemo(() => spec.data_roles ?? {}, [spec.data_roles]);
  const outcomes = column(data, roles.value);
  const choices = useMemo(() => [...new Set(outcomes.filter((value) => value !== null).map((value) => JSON.stringify(value)))], [outcomes]);
  const numericOutcome = outcomes.every(value => value === null || Number.isFinite(value));
  const saved = numericOutcome ? spec.analysis_target : JSON.stringify(spec.analysis_target);
  const exact = state?.target && choices.includes(state.target) ? state.target : undefined;
  const selected = exact ?? (saved && choices.includes(saved) ? saved : choices[0]);
  const continuous = spec.analysis_target === undefined && numericOutcome;
  const comparison = continuous ? state?.mode ?? (exact ? undefined : 'high') : undefined;
  const direction = comparison === 'high' ? 'increase' : comparison === 'low' ? 'decrease' : undefined;
  const candidates = useMemo(() => Object.entries(roles).filter(([role]) => /^x_axis(?:_\d+)?$/.test(role))
    .sort(([a], [b]) => (Number(a.split('_')[2]) || 1) - (Number(b.split('_')[2]) || 1)).map(([, ref]) => alias(ref)), [roles]);
  const [selection, setSelection] = useState<string[]>();
  const columns = records(spec.query?.select);
  const expressions = new Map(columns.map(item => [item.alias, item.expression as Json | undefined]));
  const outcome = alias(roles.value);
  const nameOf = useMemo(() => namesOf(spec), [spec]);
  const kind = (name: string) => factorKind(expressions.get(name), spec.query?.from_datasource, expressions.get(outcome));
  const available = candidates.filter(name => kind(name));
  const factors = (selection ? available.filter(name => selection.includes(name)) : available).slice(0, MAX_FACTORS);
  const request = (() => {
    if (!spec.query || !selected || !roles.observations || !factors.length) {return;}
    const count = alias(roles.observations);
    let query = spec.query;
    if (factors.length !== candidates.length) {
      const keep = new Set([outcome, count, ...factors]);
      const select = columns.filter(item => typeof item.alias === 'string' && keep.has(item.alias));
      query = { ...query, select, group_by: select.filter(item => expressions.get(item.alias)?.kind === 'field_ref').map(item => item.expression), sort_by: [] };
    }
    return {
      count, factors, operation: 'key_influencers', outcome, query,
      ...(direction ? { direction, target: null }
        : { target: JSON.parse(selected) as AnalysisScalar }),
    } satisfies AnalysisRequest;
  })();
  const { error, loading, result } = useAnalysis(analyze, request);
  const [view, setView] = useState<'factors' | 'segments'>('factors');
  const [all, setAll] = useState(false);
  if (candidates.length && !available.length) {return <p role="status">{tr('No hay factores compatibles. Usa campos, sumas o medias de la tabla del resultado.', 'No compatible factors. Use fields, sums or means from the outcome table.')}</p>;}
  if (!request) {return <p role="status">{tr('No hay resultados comparables para analizar.', 'There are no comparable outcomes to analyze.')}</p>;}
  const output = (result?.result ?? {}) as Json;
  const model = (output.model ?? {}) as Json;
  const numeric = records(output.numeric_factors).map(item => nameOf(String(item.factor)));
  const constant = Array.isArray(output.constant_factors) ? output.constant_factors.map((name) => nameOf(String(name))) : [];
  const influencers = records(output.influencers);
  const shown = all ? influencers : influencers.filter((item) => item.significant === true);
  const segments = records(output.segments).filter((item) => all || item.significant === true);
  const target = String(request.target);
  const adjusted = tr('p aj.', 'adj. p');
  return <>
    <header><strong>{continuous ? nameOf(outcome) : tr(`Qué influye en que ${nameOf(outcome)} sea`, `What influences ${nameOf(outcome)} to be`)}</strong>
      {continuous && <select aria-label={tr('Comparación', 'Comparison')} value={direction ?? 'exact'} onChange={(event) => {
        const choice = event.target.value;
        onChange(choice === 'exact' ? { ...state, mode: undefined, target: selected }
          : { ...state, mode: choice === 'increase' ? 'high' : 'low' });
      }}>
        <option value="increase">{tr('Aumento', 'Increase')}</option><option value="decrease">{tr('Disminución', 'Decrease')}</option><option value="exact">{tr('Valor exacto', 'Exact value')}</option>
      </select>}
      {!comparison && <select aria-label={tr('Resultado', 'Outcome')} value={selected} onChange={(event) => onChange({ ...state, target: event.target.value })}>
        {choices.map((choice) => <option key={choice} value={choice}>{String(JSON.parse(choice))}</option>)}
      </select>}
    </header>
    {candidates.length > 1 || kind(candidates[0]) === 'numeric' ? <details>
      <summary>{tr('Factores del análisis (', 'Analysis factors (')}{factors.length} {tr('de', 'of')} {candidates.length})</summary>
      {available.length > MAX_FACTORS && <p>{tr('Elige hasta', 'Choose up to')} {MAX_FACTORS} {tr('factores.', 'factors.')}</p>}
      {candidates.map(name => <label key={name} style={{ display: 'block' }}>
        <input type="checkbox" checked={factors.includes(name)}
          disabled={!kind(name) || (factors.includes(name) ? factors.length === 1 : factors.length === MAX_FACTORS)}
          onChange={event => setSelection(event.target.checked ? [...factors, name] : factors.filter(field => field !== name))} />
        {nameOf(name)}{kind(name) === 'numeric' ? tr(' (por observación)', ' (per observation)') : kind(name) ? '' : tr(' (no compatible)', ' (not compatible)')}
      </label>)}
    </details> : null}
    {loading && <p role="status">{tr('Calculando…', 'Calculating…')}</p>}
    {error && <p role="alert">{error}</p>}
    {result && <>
      {numeric.length > 0 && <p>{numeric.join(', ')}{tr(': valores por observación, agrupados por cuartiles. Los valores en blanco forman otro grupo.', ': values per observation, grouped by quartile. Blank values form another group.')}</p>}
      {constant.length > 0 && <p>{tr('Sin variación en estos datos:', 'No variation in this data:')} {constant.join(', ')}.{!comparison && tr(' No se puede estimar su efecto.', ' Their effect cannot be estimated.')}</p>}
      {direction ? <MeanRanking nameOf={nameOf} output={output} direction={direction} format={spec.format_string} /> : <>
      {typeof request.target === 'number' && <p>{tr('Se compara el valor exacto seleccionado con los demás valores.', 'The selected exact value is compared with the other values.')}</p>}
      <p>{Number(output.hits).toLocaleString(uiLang())} {tr('de', 'of')} {Number(output.total).toLocaleString(uiLang())} ({pct(output.base_rate)}).
        {model.converged === true ? ` ${tr('Regresión logística', 'Logistic regression')} (p ${pValue(model.lr_p_value)}); ${adjusted}: Benjamini-Hochberg.`
          : tr(' El modelo no convergió; se muestran pruebas sin ajuste.', ' The model did not converge; unadjusted tests are shown.')} {tr('Asociación, no causalidad.', 'Association, not causation.')}</p>
      <div role="group" aria-label={tr('Vista', 'View')}>
        <button type="button" aria-pressed={view === 'factors'} onClick={() => setView('factors')}>{tr('Factores', 'Factors')}</button>
        <button type="button" aria-pressed={view === 'segments'} onClick={() => setView('segments')}>{tr('Segmentos', 'Segments')}</button>
        <label><input type="checkbox" checked={all} onChange={(event) => setAll(event.target.checked)} /> {tr('Incluir no significativos', 'Include non-significant')}</label>
      </div>
      {view === 'factors' ? <ul>{shown.map((item) => <li key={JSON.stringify([item.factor, item.member])}><div>
        <span>{nameOf(String(item.factor))} {tr('es', 'is')} {label(item.member)}<br /><small>{item.status === 'adjusted'
          ? `${tr('OR ajustado', 'Adjusted OR')} ${fixed(item.odds_ratio)} (${tr('IC', 'CI')} ${fixed(item.ci_low)}–${fixed(item.ci_high)}) · ${adjusted} ${pValue(item.p_adjusted)} · n ${item.count}`
          : `${statusText()[String(item.status)] ?? ''} ${adjusted} ${pValue(item.p_adjusted)} · n ${item.count}`}</small></span>
        <strong>{influencerText(item, target)}</strong>
      </div></li>)}</ul>
        : <ul>{segments.map((item, index) => <li key={index}><div>
          <span>{records(item.conditions).map((c) => `${nameOf(String(c.factor))} ${c.op === 'ne' ? '≠' : '='} ${label(c.value)}`).join(tr(' y ', ' and '))}
            <br /><small>{pct(item.population_share)} {tr('de la población', 'of the population')} · {adjusted} {pValue(item.p_adjusted)}</small></span>
          <strong>{pct(item.rate)} vs {pct(output.base_rate)}</strong>
        </div></li>)}</ul>}
      {view === 'factors' && !shown.length && <p role="status">{tr('Ningún factor es significativo con estos datos.', 'No factor is significant with this data.')}</p>}
      {view === 'segments' && !segments.length && <p role="status">{tr('No hay segmentos significativos.', 'There are no significant segments.')}</p>}
      </>}
    </>}
  </>;
}

const grains = (): Record<string, string> => ({ month: tr('mes', 'month'), quarter: tr('trimestre', 'quarter'), year: tr('año', 'year') });

function restate(value: unknown) {
  const context = value as QuestionContext | undefined;
  if (!context?.measure) {return '';}
  const groups = context.group_by.map((group) => group.grain ? `${group.name} (${grains()[group.grain]})` : group.name);
  const filters = context.filters.map((filter) => `${filter.name} = ${filter.values.map(label).join(tr(' o ', ' or '))}`);
  const top = context.top ? `, ${context.top.direction === 'desc' ? tr('mayores', 'top') : tr('menores', 'bottom')} ${context.top.count}` : '';
  return `${context.measure.name}${groups.length ? ` ${tr('por', 'by')} ${groups.join(tr(' y ', ' and '))}` : ''}${filters.length ? ` ${tr('donde', 'where')} ${filters.join(tr(' y ', ' and '))}` : ''}${top}`;
}

function Line({ labels, values, format }: { labels: unknown[]; values: unknown[]; format: (value: Scalar) => string }) {
  const numbers = values.map((value) => value === null || value === '' ? Number.NaN : Number(value));
  const finite = numbers.filter(Number.isFinite);
  if (finite.length < 2) {return <Bars rows={labels.map((name, i) => ({ name, value: values[i] }))} format={format} />;}
  const low = Math.min(...finite);
  const span = Math.max(...finite) - low || 1;
  const points = numbers.map((value, i) => Number.isFinite(value) ? `${(100 * i) / (numbers.length - 1)},${40 - (36 * (value - low)) / span - 2}` : '').filter(Boolean);
  return <figure className="dv-line">
    <svg viewBox="0 0 100 40" preserveAspectRatio="none" role="img" aria-label={`${finite.length} ${tr('puntos', 'points')}`}>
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
    {output.truncated === true && <p role="status">{tr('Se muestran las primeras', 'Showing the first')} {Number(output.row_count)} {tr('filas.', 'rows.')}</p>}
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
  useEffect(() => setText(state?.question ?? ''), [state?.question]);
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
      <label htmlFor={id}>{tr('Pregunta sobre el informe', 'Question about the report')}</label>
      <header><input id={id} value={text} maxLength={500} onChange={(event) => setText(event.target.value)} placeholder={tr('Ej.: ventas por región', 'E.g. sales by region')} />
        <button disabled={!text.trim() || !analyze || !datasource} type="submit">{tr('Preguntar', 'Ask')}</button>
        {state?.question && <button type="button" onClick={() => {setText(''); onChange({});}}>{tr('Nueva pregunta', 'New question')}</button>}
      </header>
    </form>
    {!analyze && <p role="status">{tr('Conecta el informe para consultar datos.', 'Connect the report to query data.')}</p>}
    {!datasource && <p role="status">{tr('No hay datos consultables en este informe.', 'There is no data to query in this report.')}</p>}
    {loading && <p role="status">{tr('Consultando…', 'Querying…')}</p>}
    {error && <p role="alert">{error}</p>}
    {answer?.status === 'answered' && result && <Answer output={result} />}
    {answer?.status === 'ambiguous' && <div role="alert"><p>«{String(answer.term)}{tr('» puede referirse a:', '» may refer to:')}</p>
      <ul>{records(answer.candidates).map((candidate) => <li key={JSON.stringify(candidate)}><button type="button"
        onClick={() => setText(`${text} ${String(candidate.value ?? candidate.name)}`.trim())}>
        {String(candidate.name)}{candidate.entity ? ` (${String(candidate.entity)})` : ''}{candidate.value === undefined ? '' : ` = ${label(candidate.value)}`}
      </button></li>)}</ul></div>}
    {answer?.status === 'unrecognized' && <div role="alert"><p>{tr('No reconocí la pregunta. Prueba con una métrica:', 'I did not recognize the question. Try a metric:')}</p>
      <ul>{(Array.isArray(answer.suggestions) ? answer.suggestions : []).map((name) => <li key={String(name)}>
        <button type="button" onClick={() => setText(String(name))}>{String(name)}</button></li>)}</ul></div>}
  </>;
}

function analysisSpec(visual: VisualSpec, context?: QueryContext): VisualSpec {
  if (!visual.query || !context) {return visual;}
  try {
    const sliced = slicedVisual(visual, context);
    return { ...visual, query: JSON.parse(queryBody(sliced.visual, sliced.predicates)) as VisualSpec['query'] };
  } catch {
    return { ...visual, query: null };
  }
}

export default function AnalysisVisual(input: Props) {
  const props = { ...input, spec: analysisSpec(input.spec, input.queryContext) };
  return <div className="dv-analysis">{props.spec.kind === 'decomposition_tree' ? <Tree {...props} />
    : props.spec.kind === 'key_influencers' ? <Influencers key={props.spec.name} {...props} /> : <Questions key={props.spec.name} {...props} />}</div>;
}

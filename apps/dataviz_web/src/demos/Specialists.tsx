import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { SPECIALISTS, allowedSpecialists } from "./catalog";
import type { DemoProfile, SpecialistAnswer, SpecialistId } from "./catalog";
import { BRANCHES, MONTHS, clinicLabels } from "./clinicData";
import { DemoNav } from "./DemoNav";
import { useDemoLang, DEMO_TEXTS } from "./demoLang";
import type { DemoLang } from "./demoLang";
import "./demos.css";
import "./specialists.css";

function Icon({ name }: { name: "evidence" | "filters" | "send" | "chevron" | "close" }) {
  return <svg viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">
    {name === "evidence" ? <><path d="M5 3h10l4 4v14H5zM15 3v5h4M8 12h8M8 16h6" /></>
      : name === "filters" ? <><path d="M4 6h16M4 12h16M4 18h16" /><path d="M8 4v4M16 10v4M10 16v4" /></>
      : name === "send" ? <path d="M12 19V5m-5 5 5-5 5 5" />
      : name === "close" ? <path d="m6 6 12 12M18 6 6 18" /> : <path d="m8 10 4 4 4-4" />}
  </svg>;
}

interface Message { id: string; role: "user" | "assistant"; text: string; answer?: SpecialistAnswer }
const formatValue = (value: number, unit: string, lang: DemoLang) => `${new Intl.NumberFormat(lang === 'en' ? 'en-US' : 'es-CL', {
  maximumFractionDigits: unit === "USD" || unit === "count" ? 0 : 1,
}).format(value)}${unit === "count" ? "" : ` ${unit}`}`;

function validAnswer(value: unknown): value is SpecialistAnswer {
  if (!value || typeof value !== "object") {return false;}
  const answer = value as Partial<SpecialistAnswer>;
  return typeof answer.message === "string" && typeof answer.access_scope === "string"
    && ["finance", "revenue", "emergency"].includes(String(answer.agent_id))
    && ["direction", "operations"].includes(String(answer.profile))
    && ["answered", "out_of_scope"].includes(String(answer.status))
    && ["local", "glm", "local_fallback"].includes(String(answer.mode))
    && Array.isArray(answer.evidence) && answer.evidence.every((metric) => metric && typeof metric.id === "string"
      && typeof metric.label === "string" && typeof metric.formula === "string" && typeof metric.value === "number"
      && Number.isFinite(metric.value) && ["count", "USD", "%", "min"].includes(metric.unit))
    && Array.isArray(answer.series) && answer.series.every((point) => point && typeof point.label === "string" && Number.isFinite(point.value))
    && typeof answer.series_label === "string" && !!answer.source && typeof answer.source.name === "string"
    && typeof answer.source.period === "string" && typeof answer.source.version === "string"
    && typeof answer.source.branch === "string" && typeof answer.source.month === "string"
    && typeof answer.source.grain === "string" && Number.isSafeInteger(answer.source.rows);
}

type SpecialistQueryOutcome =
  | { ok: true; answer: SpecialistAnswer }
  | { ok: false; reason: "timeout" | "aborted" }
  | { ok: false; reason: "error"; message: string };

async function querySpecialist(request: {
  profile: DemoProfile;
  agentId: SpecialistId;
  message: string;
  branch: string;
  month: string;
  lang: DemoLang;
}, controller: AbortController): Promise<SpecialistQueryOutcome> {
  let timedOut = false;
  const timer = setTimeout(() => {timedOut = true; controller.abort();}, 60000);
  const clearTimer = () => clearTimeout(timer);
  controller.signal.addEventListener("abort", clearTimer, { once: true });
  try {
    const response = await fetch("/api/agents/chat", { method: "POST", signal: controller.signal,
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ profile: request.profile, agent_id: request.agentId, prompt: request.message, branch: request.branch, month: request.month, lang: request.lang }) });
    const body: unknown = await response.json();
    if (!response.ok) {throw new Error(body && typeof body === "object" && "error" in body && typeof body.error === "string" ? body.error : request.lang === "en" ? "The request could not be completed." : "No se pudo completar la consulta.");}
    if (!validAnswer(body) || body.agent_id !== request.agentId || body.profile !== request.profile) {throw new Error(request.lang === "en" ? "The answer does not match the selected agent." : "La respuesta no corresponde al agente seleccionado.");}
    if (controller.signal.aborted) {return { ok: false, reason: timedOut ? "timeout" : "aborted" };}
    return { ok: true, answer: body };
  } catch (error) {
    if (timedOut) {return { ok: false, reason: "timeout" };}
    if (controller.signal.aborted) {return { ok: false, reason: "aborted" };}
    return { ok: false, reason: "error", message: error instanceof Error ? error.message : (request.lang === "en" ? "Could not reach the agent." : "No se pudo consultar el agente.") };
  } finally {
    clearTimer();
    controller.signal.removeEventListener("abort", clearTimer);
  }
}

const sourcesFor = (agentId: SpecialistId) => SPECIALISTS.find((item) => item.id === agentId)?.sources_summary ?? [];

function Evidence({ answer }: { answer: SpecialistAnswer }) {
  const [lang] = useDemoLang();
  const t = DEMO_TEXTS[lang];
  const sources = sourcesFor(answer.agent_id);
  return <>
    <div className="specialist-dashboard-source">
      <span className="specialist-source-label">{t.dashboard_source_label}</span>
      <a className="specialist-dashboard-link" href="/dashboard" target="_blank" rel="noreferrer">
        {t.dashboard_link_text}
      </a>
    </div>

    <div className="specialist-source-groups">
      <h3>{t.db_sources_grouped}</h3>
      {sources.map((src) => (
        <div key={src.database + src.engine} className="specialist-source-card">
          <div className="specialist-source-card-header">
            <div>
              <strong>{src.names[lang]}</strong>
              <small>{src.host} · db: <code>{src.database}</code></small>
            </div>
          </div>
          <div className="specialist-source-card-tables">
            <span className="specialist-card-sublabel">{t.tables_consulted}</span>
            <ul>
              {src.tables.map((tbl) => <li key={tbl}><code>{tbl}</code></li>)}
            </ul>
          </div>
          <div className="specialist-source-card-metrics">
            <span className="specialist-card-sublabel">{t.metrics_label}</span> {src.metric_labels[lang].join(" · ")}
          </div>
        </div>
      ))}
    </div>

    <div className="specialist-evidence-metrics-box">
      <h3>{t.calculated_metrics}</h3>
      <dl className="specialist-metrics">{answer.evidence.map((metric) => <div key={metric.id}>
        <dt>{metric.label}</dt><dd>{formatValue(metric.value, metric.unit, lang)}</dd>
        <details><summary>{t.how_calculated}</summary><code>{metric.formula}</code></details>
      </div>)}</dl>
    </div>

    <section className="specialist-provenance">
      <h3>{t.audit_heading}</h3>
      <dl>
        <dt>{t.version}</dt><dd>{answer.source.version}</dd>
        <dt>{t.period}</dt><dd>{answer.source.period}</dd>
        <dt>{t.filters_btn}</dt><dd>{answer.source.branch} · {answer.source.month}</dd>
        <dt>{lang === 'en' ? 'Records queried' : 'Registros consultados'}</dt><dd>{answer.source.rows.toLocaleString(lang === 'en' ? 'en-US' : 'es-CL')}</dd>
        <dt>{lang === 'en' ? 'Granularity' : 'Granularidad'}</dt><dd>{answer.source.grain}</dd>
      </dl>
      <p>{answer.access_scope}</p>
    </section>
  </>;
}

export default function Specialists() {
  const [lang] = useDemoLang();
  const t = DEMO_TEXTS[lang];
  const [profile, setProfile] = useState<DemoProfile>("direction");
  const [selected, setSelected] = useState<SpecialistId>("finance");
  const [search, setSearch] = useState("");
  const [branch, setBranch] = useState("");
  const [month, setMonth] = useState("");
  const [prompt, setPrompt] = useState("");
  const [threads, setThreads] = useState<Record<string, Message[]>>({});
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [threadError, setThreadError] = useState<{ key: string; message: string } | null>(null);
  const [showEvidence, setShowEvidence] = useState(false);
  const [showFilters, setShowFilters] = useState(false);
  const [narrow, setNarrow] = useState(() => typeof window !== "undefined" && window.innerWidth <= 950);
  const [evidenceMessage, setEvidenceMessage] = useState<string | null>(null);
  const requestRef = useRef<AbortController | null>(null);
  const feed = useRef<HTMLDivElement | null>(null);
  const evidenceDialog = useRef<HTMLDialogElement | null>(null);
  const evidenceReturnFocus = useRef<HTMLElement | null>(null);
  const agents = allowedSpecialists(profile);
  const agent = agents.find((item) => item.id === selected) ?? agents[0];
  const threadKey = `${profile}/${agent.id}/${branch}/${month}`;
  const busy = busyKey === threadKey;
  const error = threadError?.key === threadKey ? threadError.message : "";
  const messages = threads[threadKey] ?? [];
  const evidence = messages.find((message) => message.id === evidenceMessage)?.answer
    ?? [...messages].reverse().find((message) => message.answer)?.answer;

  const visibleAgents = useMemo(() => agents.filter((item) => {
    const nameStr = (item.names?.[lang] ?? item.name).toLowerCase();
    const q = search.toLowerCase();
    return nameStr.includes(q);
  }), [agents, lang, search]);

  useEffect(() => {
    const handleResize = () => setNarrow(window.innerWidth <= 950);
    window.addEventListener("resize", handleResize);
    return () => window.removeEventListener("resize", handleResize);
  }, []);

  useEffect(() => {
    feed.current?.scrollTo({ top: feed.current.scrollHeight, behavior: "smooth" });
  }, [messages, busy]);

  useLayoutEffect(() => () => {
    const current = requestRef.current;
    requestRef.current = null;
    current?.abort();
  }, [threadKey]);

  useEffect(() => {setBusyKey(null);}, [threadKey]);

  useEffect(() => {
    const dialog = evidenceDialog.current;
    if (showEvidence && narrow && dialog && !dialog.open) {dialog.showModal?.();}
  }, [showEvidence, narrow]);

  const openEvidence = (messageId?: string) => {
    evidenceReturnFocus.current = document.activeElement as HTMLElement | null;
    if (messageId) {setEvidenceMessage(messageId);}
    setShowEvidence(true);
  };

  const closeEvidence = () => {
    setShowEvidence(false);
    setEvidenceMessage(null);
    if (evidenceDialog.current?.open) {evidenceDialog.current.close();}
    evidenceReturnFocus.current?.focus();
  };

  async function send(text?: string) {
    const message = (text ?? prompt).trim();
    if (!message || message.length > 2000 || requestRef.current) {return;}
    const controller = new AbortController();
    requestRef.current = controller;
    setThreadError(null); setBusyKey(threadKey); setPrompt("");
    setThreads((current) => ({ ...current, [threadKey]: [...(current[threadKey] ?? []), { id: crypto.randomUUID(), role: "user", text: message }].slice(-20) as Message[] }));
    const outcome = await querySpecialist({ profile, agentId: agent.id, message, branch, month, lang }, controller);
    if (requestRef.current !== controller) {return;}
    requestRef.current = null;
    setBusyKey(null);
    if (outcome.ok) {
      const { answer } = outcome;
      const id = crypto.randomUUID();
      setThreads((current) => ({ ...current, [threadKey]: [...(current[threadKey] ?? []), { id, role: "assistant", text: answer.message, answer }].slice(-20) as Message[] }));
      setEvidenceMessage(id);
    } else if (outcome.reason === "timeout") {setThreadError({ key: threadKey, message: lang === 'en' ? 'The query timed out.' : 'La consulta superó el tiempo disponible.' });}
    else if (outcome.reason === "error") {setThreadError({ key: threadKey, message: outcome.message });}
  }

  const evidencePanel = <>
    <header><h2>{t.evidence_title}</h2><button type="button" aria-label={t.close_evidence} onClick={closeEvidence}><Icon name="close" /></button></header>
    {evidence && <Evidence answer={evidence} />}
  </>;

  const agentDisplayName = agent.names?.[lang] ?? agent.name;
  const agentDescription = agent.descriptions?.[lang] ?? agent.description;
  const agentPrompts = agent.localized_prompts?.[lang] ?? agent.prompts;
  const activeFilterSummary = [clinicLabels(lang).branches[(BRANCHES as readonly string[]).indexOf(branch)], month].filter(Boolean).join(" · ");

  return <div className="specialists-app">
    <DemoNav current="agents" />
    <div className="specialists-workspace">
      <aside className="specialists-directory" aria-label={t.specialists_title}>
        <h1 className="demo-sr-only">{t.specialists_title}</h1>
        <label className="demo-sr-only" htmlFor="agent-search">{t.search_placeholder}</label>
        <input id="agent-search" type="search" placeholder={t.search_placeholder} value={search} onChange={(event) => setSearch(event.target.value)} />
        <div className="specialists-list">{visibleAgents.map((item) => {
          const itemDisplayName = item.names?.[lang] ?? item.name;
          const itemDesc = item.descriptions?.[lang] ?? item.description;
          const itemPreview = [...(threads[`${profile}/${item.id}/${branch}/${month}`] ?? [])].reverse().find((message) => message.role === "assistant")?.text ?? itemDesc;
          return (
            <button type="button" key={item.id} aria-pressed={item.id === agent.id} onClick={() => setSelected(item.id)}>
              <span className="specialist-avatar" style={{ backgroundColor: item.color }}>{item.initials}</span>
              <span><strong>{itemDisplayName}</strong><small title={itemPreview}>{itemPreview}</small></span>
            </button>
          );
        })}</div>
        {!visibleAgents.length && <p className="specialist-empty-search">{t.empty_search}</p>}
        <details className="specialist-account"><summary><span className="specialist-avatar">DC</span><span>{t.clinic_title}<small>{t.simulated_account}</small></span><Icon name="chevron" /></summary>
          <div><label className="specialist-profile">{t.demo_profile}<select value={profile} onChange={(event) => setProfile(event.target.value as DemoProfile)}>
            <option value="direction">{t.profile_direction}</option><option value="operations">{t.profile_operations}</option>
          </select></label><p>{t.profile_note}</p></div>
        </details>
      </aside>

      <main className="specialist-conversation">
        <header className="specialist-thread-heading"><span className="specialist-avatar" style={{ backgroundColor: agent.color }}>{agent.initials}</span>
          <div><h2>{agentDisplayName}</h2></div>
          <div className="specialist-thread-tools">
            {activeFilterSummary && <span className="specialist-active-filters" title={activeFilterSummary}>{activeFilterSummary}</span>}
            <button type="button" aria-label={t.filters_btn} title={t.filters_btn} aria-expanded={showFilters} onClick={() => setShowFilters(!showFilters)}><Icon name="filters" /></button>
            <button type="button" aria-label={t.sources_btn} title={t.sources_btn} aria-expanded={showEvidence} disabled={!evidence} onClick={() => showEvidence ? closeEvidence() : openEvidence()}><Icon name="evidence" /></button>
          </div>
        </header>
        {showFilters && <div className="specialist-scope-filters">
          <label>{t.branch_label}<select value={branch} onChange={(event) => setBranch(event.target.value)}><option value="">{t.all_branches}</option>{BRANCHES.map((name, index) => <option key={name} value={name}>{clinicLabels(lang).branches[index]}</option>)}</select></label>
          <label>{t.period_label}<select value={month} onChange={(event) => setMonth(event.target.value)}><option value="">{t.all_period}</option>{MONTHS.map((name, index) => <option key={name} value={name}>{t.months[index]}</option>)}</select></label>
        </div>}
        <div className="specialist-messages" ref={feed} role="log" aria-label={`${lang === "en" ? "Conversation with" : "Conversación con"} ${agentDisplayName}`} aria-live="polite">
          {!messages.length && (
            <div className="specialist-welcome">
              <h3>{t.knowledge_heading}</h3>
              <p className="specialist-welcome-desc">{agent.knowledge_summary?.[lang] ?? agentDescription}</p>
              <ul className="specialist-sources">
                {sourcesFor(agent.id).map((source) => (
                  <li key={source.database + source.engine} className="specialist-source">
                    <div className="specialist-source-head"><strong>{source.names[lang]}</strong><span>{source.engine} · <code>{source.database}</code></span></div>
                    <dl>
                      <div><dt>{t.tables_consulted}</dt><dd><code>{source.tables.join(', ')}</code></dd></div>
                      <div><dt>{t.metrics_label}</dt><dd>{source.metric_labels[lang].join(' · ')}</dd></div>
                    </dl>
                  </li>
                ))}
              </ul>
              <div className="specialist-prompts">{agentPrompts.map((item) => (
                <button type="button" key={item} onClick={() => { void send(item); }} disabled={busy}>{item}</button>
              ))}</div>
            </div>
          )}
          {messages.map((message) => <article key={message.id} className={`specialist-message specialist-message-${message.role}`}>
            <span className="demo-sr-only">{message.role === "user" ? t.you : agentDisplayName}</span>
            <p className="specialist-message-text">{message.text}</p>

            {message.answer && message.answer.evidence.length > 0 && (
              <div className="specialist-chat-visualizer">
                <div className="specialist-kpi-chips">
                  {message.answer.evidence.slice(0, 3).map((metric) => (
                    <div className="specialist-kpi-chip" key={metric.id}>
                      <span className="specialist-kpi-label">{metric.label}</span>
                      <strong className="specialist-kpi-value">{formatValue(metric.value, metric.unit, lang)}</strong>
                    </div>
                  ))}
                </div>

                {message.answer.series.length > 0 && (
                  <div className="specialist-chat-chart">
                    <div className="specialist-chat-chart-title">
                      <span>📊 {message.answer.series_label}</span>
                      <small>{t.chat_visualizer}</small>
                    </div>
                    <div className="specialist-chat-bars">
                      {message.answer.series.map((point) => {
                        const maxVal = Math.max(1, ...message.answer!.series.map((p) => p.value));
                        const pct = Math.max(6, Math.round((point.value / maxVal) * 100));
                        return (
                          <div className="specialist-chat-bar-item" key={point.label}>
                            <span className="specialist-chat-bar-name" title={point.label}>{point.label}</span>
                            <div className="specialist-chat-bar-track">
                              <div
                                className="specialist-chat-bar-fill"
                                style={{ width: `${pct}%`, backgroundColor: agent.color }}
                              />
                            </div>
                            <span className="specialist-chat-bar-amount">
                              {formatValue(point.value, message.answer!.evidence[0]?.unit ?? "count", lang)}
                            </span>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}
              </div>
            )}

            {message.answer && <div className="specialist-answer-meta">
              <span>{message.answer.mode === "glm" ? "GLM" : message.answer.mode === "local_fallback" ? "GLM (fallback)" : (lang === 'en' ? 'Verified computation' : 'Cálculo verificado')}</span>
              <button type="button" onClick={() => openEvidence(message.id)}>{lang === 'en' ? 'View sources (Redshift / PSQL)' : 'Ver fuentes (Redshift / PSQL)'}</button>
            </div>}
          </article>)}
          {busy && <p className="specialist-query-status" role="status">{lang === 'en' ? 'Querying authorized evidence...' : 'Consultando la evidencia autorizada.'}</p>}
        </div>
        {error && <p className="specialist-error" role="alert">{error} {lang === 'en' ? 'You can retry the question.' : 'Puedes volver a enviar la pregunta.'}</p>}
        <form className="specialist-composer" onSubmit={(event) => {event.preventDefault(); void send();}}>
          <label className="demo-sr-only" htmlFor="specialist-prompt">{lang === 'en' ? `Message for ${agentDisplayName}` : `Mensaje para ${agentDisplayName}`}</label>
          <textarea id="specialist-prompt" placeholder={t.input_placeholder} maxLength={2000} rows={1} value={prompt}
            onChange={(event) => setPrompt(event.target.value)} onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey) {event.preventDefault(); void send();}
            }} />
          {busy ? <button type="button" onClick={() => {const current = requestRef.current; requestRef.current = null; current?.abort(); setBusyKey(null);}}>{lang === 'en' ? 'Cancel' : 'Cancelar'}</button>
            : <button type="submit" aria-label={t.send} disabled={!prompt.trim()}><Icon name="send" /></button>}
        </form>
      </main>

      {showEvidence && (narrow
        ? <dialog className="specialist-evidence" ref={evidenceDialog} aria-label={t.evidence_title}
          onCancel={(event) => {event.preventDefault(); closeEvidence();}}>{evidencePanel}</dialog>
        : <aside className="specialist-evidence" aria-label={t.evidence_title}>{evidencePanel}</aside>)}
    </div>
  </div>;
}

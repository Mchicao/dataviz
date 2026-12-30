import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { createAuthoringDocument, createVisual } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import { visualToIR } from '../src/authoring/presentationBridge';
import { applyModelReply } from '../src/worker';

const config = {
  configured: true,
  default_model: 'glm-5.3',
  default_thinking: 'high',
  models: ['glm-5.3', 'glm-5.3-flash'],
  thinking_levels: ['low', 'high', 'max'],
};
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { headers: { 'Content-Type': 'application/json' }, status });

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.clear();
});

function setup() {
  const document = createAuthoringDocument('agent-test');
  render(<VisualAuthoringEditor initialDocument={document} agentEndpoint="/api/assistant" />);
  return document;
}

describe('Conexión del asistente de DataVIZ', () => {
  it('previsualiza un título de dashboard y lo conserva como versión sólo después de aplicar', async () => {
    const changed = vi.fn();
    vi.stubGlobal('fetch', vi.fn(async (input: string, init?: RequestInit) => {
      if (input.endsWith('/config')) {return json(config);}
      const body = JSON.parse(String(init?.body));
      const proposal = applyModelReply({ reply: 'Propongo el título Resumen operativo.', presentation_ops: [{
        kind: 'add', target: 'visual', name: 'title', page_id: body.page_id,
        payload: { visual_id: 'title', intent: 'text_box', title: 'Resumen operativo',
          geometry: { x: 24, y: 24, width: 752, height: 72 }, bindings: [] },
      }] }, body.semantic_model, body.presentation, body.page_id);
      return json({ ...body, ...proposal, proposal_id: 'title-proposal' });
    }));
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument('title-test')}
      agentEndpoint="/api/assistant" onDocumentChange={changed} />);
    await waitFor(() => expect((screen.getByLabelText('Modelo del agente') as HTMLSelectElement).disabled).toBe(false));
    fireEvent.change(screen.getByLabelText('Describe el dashboard'), { target: { value: 'Agrega el título Resumen operativo al dashboard' } });
    fireEvent.click(screen.getByRole('button', { name: 'Enviar' }));
    await screen.findByRole('button', { name: 'Aplicar propuesta' });
    await waitFor(() => expect(screen.getByRole('button', { name: 'Editar Resumen operativo' }).textContent).toContain('Resumen operativo'));
    expect(changed).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Aplicar propuesta' }));
    const saved = getHeadVersion(changed.mock.calls.at(-1)![0]);
    expect(saved.number).toBe(2);
    expect(saved.presentation.visuals[0]).toMatchObject({ kind: 'text_box', title: 'Resumen operativo', data_roles: {}, format_settings: { show_title: false } });
  });

  it('incluye los intercambios anteriores al enviar una pregunta de seguimiento', async () => {
    const fetcher = vi.fn(async (input: string, init?: RequestInit) => {
      if (input.endsWith('/config')) {return json(config);}
      const body = JSON.parse(String(init?.body));
      return json({ ...body, proposal_id: 'conversation', reply: 'El título acordado es Operaciones.' });
    });
    vi.stubGlobal('fetch', fetcher);
    setup();
    await waitFor(() => expect((screen.getByLabelText('Modelo del agente') as HTMLSelectElement).disabled).toBe(false));
    const prompt = screen.getByLabelText('Describe el dashboard');
    fireEvent.change(prompt, { target: { value: 'Llamemos al dashboard Operaciones' } });
    fireEvent.click(screen.getByRole('button', { name: 'Enviar' }));
    await screen.findByText('El título acordado es Operaciones.');
    fireEvent.change(prompt, { target: { value: 'Usa el título que acordamos' } });
    fireEvent.click(screen.getByRole('button', { name: 'Enviar' }));
    await waitFor(() => expect(fetcher).toHaveBeenCalledTimes(3));
    expect(JSON.parse(String(fetcher.mock.calls[2][1]?.body)).history).toEqual([
      { role: 'user', content: 'Llamemos al dashboard Operaciones' },
      { role: 'assistant', content: 'El título acordado es Operaciones.' },
    ]);
  });

  it('envía modelo y razonamiento seleccionados; un saludo no cambia el documento', async () => {
    const fetcher = vi.fn(async (input: string, init?: RequestInit) => {
      if (input.endsWith('/config')) {return json(config);}
      const body = JSON.parse(String(init?.body));
      return json({ base_version: body.base_version, model: body.model, presentation: body.presentation, proposal_id: 'zai-test', reply: 'Hola, dime qué necesitas.', thinking: body.thinking });
    });
    vi.stubGlobal('fetch', fetcher);
    setup();
    await waitFor(() => expect((screen.getByLabelText('Modelo del agente') as HTMLSelectElement).value).toBe('glm-5.3'));
    fireEvent.change(screen.getByLabelText('Modelo del agente'), { target: { value: 'glm-5.3-flash' } });
    fireEvent.change(screen.getByLabelText('Nivel de razonamiento'), { target: { value: 'max' } });
    fireEvent.change(screen.getByLabelText('Describe el dashboard'), { target: { value: 'hola' } });
    fireEvent.keyDown(screen.getByLabelText('Describe el dashboard'), { key: 'Enter' });
    await waitFor(() => expect(within(screen.getByRole('region', { name: 'Asistente de diseño' })).getByRole('status').textContent).toMatch(/Hola/));
    const sent = JSON.parse(String(fetcher.mock.calls[1][1]?.body));
    expect(sent).toMatchObject({ base_version: 1, model: 'glm-5.3-flash', prompt: 'hola', thinking: 'max' });
    expect(sent).not.toHaveProperty('api_key');
    expect(sent).not.toHaveProperty('rows');
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();
    expect(screen.queryAllByRole('button', { name: /Editar / })).toHaveLength(0);
    expect(screen.queryByRole('button', { name: 'Aplicar propuesta' })).toBeNull();
    expect(JSON.parse(localStorage.getItem('dataviz.agent.selection.v1')!)).toEqual({ model: 'glm-5.3-flash', thinking: 'max' });
  });

  it('muestra un gráfico con datos sólo como propuesta hasta aprobarlo', async () => {
    vi.stubGlobal('fetch', vi.fn(async (input: string, init?: RequestInit) => {
      if (input.endsWith('/config')) {return json(config);}
      const body = JSON.parse(String(init?.body));
      const presentation = structuredClone(body.presentation);
      presentation.pages[0].visuals = [visualToIR(createVisual('card', 0))];
      return json({ base_version: body.base_version, model: body.model, presentation, proposal_id: 'zai-kpi', reply: 'Propongo un KPI de ventas.', thinking: body.thinking });
    }));
    setup();
    await waitFor(() => expect((screen.getByLabelText('Modelo del agente') as HTMLSelectElement).disabled).toBe(false));
    fireEvent.change(screen.getByLabelText('Describe el dashboard'), { target: { value: 'Crea un KPI de ventas' } });
    fireEvent.click(screen.getByRole('button', { name: 'Enviar' }));
    await screen.findByRole('button', { name: 'Aplicar propuesta' });
    await waitFor(() => expect(screen.getByRole('button', { name: /Editar Ventas totales/ }).textContent).toContain('1,430,000'));
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Aplicar propuesta' }));
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('conserva el mensaje ante error de cuota y no usa reglas locales como fallback', async () => {
    vi.stubGlobal('fetch', vi.fn(async (input: string) => input.endsWith('/config')
      ? json(config) : json({ error: 'Z.ai alcanzó el límite de cuota.' }, 502)));
    setup();
    await waitFor(() => expect((screen.getByLabelText('Modelo del agente') as HTMLSelectElement).disabled).toBe(false));
    fireEvent.change(screen.getByLabelText('Describe el dashboard'), { target: { value: 'Diseña un resumen ejecutivo' } });
    fireEvent.click(screen.getByRole('button', { name: 'Enviar' }));
    await waitFor(() => expect(screen.getByRole('alert').textContent).toMatch(/cuota/));
    expect((screen.getByLabelText('Describe el dashboard') as HTMLTextAreaElement).value).toBe('Diseña un resumen ejecutivo');
    expect(screen.queryAllByRole('button', { name: /Editar / })).toHaveLength(0);
    expect(screen.getByText(/Versión de trabajo v1/)).toBeTruthy();
  });

  it.each(['cancel', 'edit'])('descarta respuestas tardías después de %s', async (action) => {
    let finish: ((response: Response) => void) | undefined;
    let sent: Record<string, unknown> = {};
    vi.stubGlobal('fetch', vi.fn((input: string, init?: RequestInit) => {
      if (input.endsWith('/config')) {return Promise.resolve(json(config));}
      sent = JSON.parse(String(init?.body));
      return new Promise<Response>((resolve) => { finish = resolve; });
    }));
    const document = setup();
    await waitFor(() => expect((screen.getByLabelText('Modelo del agente') as HTMLSelectElement).disabled).toBe(false));
    fireEvent.change(screen.getByLabelText('Describe el dashboard'), { target: { value: 'Crea un KPI' } });
    fireEvent.click(screen.getByRole('button', { name: 'Enviar' }));
    await screen.findByRole('button', { name: 'Cancelar' });
    expect((screen.getByLabelText('Modelo del agente') as HTMLSelectElement).disabled).toBe(true);
    fireEvent.click(screen.getByRole('button', { name: action === 'cancel' ? 'Cancelar' : 'KPI' }));
    finish?.(json({ ...sent, presentation: getHeadVersion(document).presentation_ir, proposal_id: 'late', reply: 'RESPUESTA_TARDIA' }));
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Cancelar' })).toBeNull());
    expect(screen.queryByText('RESPUESTA_TARDIA')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Aplicar propuesta' })).toBeNull();
  });
});

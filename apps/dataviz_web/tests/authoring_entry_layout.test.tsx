import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import React from 'react';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import AuthoringEntry from '../src/authoring/AuthoringEntry';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { addVisual, materializeVisuals } from '../src/authoring/visualOperations';
import { applyOps, getHeadVersion } from '../src/authoring/versioning';
import { createAuthoringDocument, createVisual } from '../src/authoring/seed';
import { ALL_AUTHORING_PERMISSIONS, parseAuthoringPermissions } from '../src/authoring/permissions';

beforeEach(() => { window.localStorage.setItem('dataviz-demo-lang', 'es'); });

afterEach(() => {
  cleanup();
  window.localStorage.clear();
  window.history.replaceState({}, '', '/');
});

function documentWithVisual() {
  const seed = createAuthoringDocument();
  const visual = createVisual('card', 0);
  return applyOps(seed, [], {
    message: 'Documento con visual',
    presentation: materializeVisuals(getHeadVersion(seed).presentation, [addVisual(visual)]),
  });
}

describe('parseAuthoringPermissions', () => {
  it.each([
    [null, ALL_AUTHORING_PERMISSIONS],
    [undefined, ALL_AUTHORING_PERMISSIONS],
    ['', ALL_AUTHORING_PERMISSIONS],
    ['bogus', ALL_AUTHORING_PERMISSIONS],
    ['   ', ALL_AUTHORING_PERMISSIONS],
    ['consume', ['consume']],
    ['CONSUME', ['consume']],
    [' consume , author ', ['consume', 'author']],
    ['consume,consume', ['consume']],
    ['consume,bogus', ['consume']],
    ['author,request_publish', ['author', 'request_publish']],
  ] as const)('resuelve %s al perfil %j', (input, expected) => {
    expect(parseAuthoringPermissions(input)).toEqual(expected);
  });
});

describe('AuthoringEntry permissions wiring', () => {
  it('sin el parámetro permissions autoría local funciona', async () => {
    render(<AuthoringEntry initialDocument={createAuthoringDocument()} />);
    fireEvent.click(await screen.findByRole('button', { name: 'KPI' }));
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
    expect(screen.getByRole('link', { name: 'Vista' })).toBeTruthy();
  });

  it('?permissions=consume produce la experiencia de autoría inerte', async () => {
    window.history.replaceState({}, '', '/?permissions=consume');
    render(<AuthoringEntry initialDocument={documentWithVisual()} />);

    const frame = await screen.findByRole('button', { name: /Editar / });
    fireEvent.click(frame);
    expect(frame.getAttribute('aria-pressed')).toBe('true');

    expect(screen.queryAllByRole('button', { name: /Redimensionar/ })).toHaveLength(0);
    fireEvent.keyDown(frame, { key: 'ArrowRight' });
    fireEvent.keyDown(frame, { key: 'Delete' });
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
    expect(screen.getByRole('button', { name: /Editar / })).toBeTruthy();

    expect(screen.getByRole('link', { name: 'Vista' })).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    expect(screen.getByRole('alert').textContent).toMatch(/permiso para crear o modificar/);
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });

  it('un valor desconocido de permissions cae al perfil local completo', async () => {
    window.history.replaceState({}, '', '/?permissions=nonsense');
    render(<AuthoringEntry initialDocument={createAuthoringDocument()} />);
    fireEvent.click(await screen.findByRole('button', { name: 'KPI' }));
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
    expect(screen.getByRole('link', { name: 'Vista' })).toBeTruthy();
  });

  it('la prop permissions del bootstrap tiene prioridad sobre la URL', async () => {
    window.history.replaceState({}, '', '/?permissions=consume');
    render(<AuthoringEntry initialDocument={createAuthoringDocument()} permissions={['author']} />);
    expect((await screen.findByText('Vista')).getAttribute('aria-disabled')).toBe('true');
    fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
    expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  });
});

describe('Política de paneles abiertos por defecto', () => {
  it('el entry abre Visualizaciones y Datos y deja Filtros y Asistente como tiras', async () => {
    render(<AuthoringEntry />);
    await expect(screen.findByRole('button', { name: 'Minimizar visualizaciones' })).resolves.toBeTruthy();
    expect(screen.getByRole('button', { name: 'Minimizar datos' })).toBeTruthy();
    expect(screen.queryByRole('region', { name: 'Filtros' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Expandir filtros' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Expandir asistente' })).toBeTruthy();
    expect(document.querySelector('.dv-agent-wrap')).toBeNull();
    expect(document.querySelector('.dv-hidden-pane')).toBeTruthy();
  });

  it('las tiras siguen siendo alternables en ambos sentidos', async () => {
    render(<AuthoringEntry />);
    fireEvent.click(await screen.findByRole('button', { name: 'Expandir filtros' }));
    expect(screen.getByRole('region', { name: 'Filtros' })).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Minimizar filtros' }));
    expect(screen.queryByRole('region', { name: 'Filtros' })).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: 'Expandir asistente' }));
    expect(screen.getByRole('region', { name: 'Asistente de diseño' })).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Minimizar asistente' }));
    expect(document.querySelector('.dv-agent-wrap')).toBeNull();
    expect(document.querySelector('.dv-hidden-pane')).toBeTruthy();
  });

  it('el editor directo conserva los cuatro paneles abiertos por defecto', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
    expect(screen.getByRole('button', { name: 'Minimizar visualizaciones' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Minimizar datos' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Minimizar filtros' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Minimizar asistente' })).toBeTruthy();
  });

  it('defaultCollapsedPanes del editor respeta el override del consumidor', () => {
    render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} defaultCollapsedPanes={['data']} />);
    expect(screen.getByRole('button', { name: 'Expandir datos' })).toBeTruthy();
    expect(screen.queryByRole('region', { name: 'Datos y campos' })).toBeNull();
  });
});

describe('Contrato estructurado del layout responsivo (≤900px)', () => {
  const css = readFileSync(resolve(process.cwd(), 'src/authoring/authoring.css'), 'utf8');
  const narrowBlock = css.match(/@media \(max-width: 900px\) \{([\s\S]*?)\n\}/)?.[1] ?? '';

  it('el bloque ≤900px apila los paneles y oculta los separadores', () => {
    expect(narrowBlock).not.toBe('');
    expect(narrowBlock).toMatch(/\.dv-right-panes\s*\{[^}]*flex-wrap:\s*wrap/);
    expect(narrowBlock).toMatch(/\.dv-right-panes \.dv-pane-resizer\s*\{[^}]*display:\s*none/);
    expect(narrowBlock).toMatch(/\.dv-right-panes \.dv-right-pane,\s*\.dv-right-panes \.dv-inspector\s*\{[^}]*flex:\s*0 0 100%/);
  });

  it('el bloque ≤900px acota el desborde horizontal y desplaza el canvas dentro de su viewport', () => {
    expect(narrowBlock).toMatch(/\.dv-authoring-shell\s*\{[^}]*overflow-x:\s*hidden/);
    expect(narrowBlock).toMatch(/\.dv-studio-shell\s*\{[^}]*overflow-x:\s*hidden/);
    expect(narrowBlock).toMatch(/\.dv-authoring-canvas-viewport\s*\{[^}]*overflow-x:\s*auto/);
  });

  it('el bloque ≤900px ya no oculta el árbol de datos ni el import CSV', async () => {
    expect(narrowBlock).not.toMatch(/\.dv-sidebar-section[^{]*\{[^}]*display:\s*none/);
    render(<AuthoringEntry />);
    await expect(screen.findByLabelText('Importar archivo CSV local')).resolves.toBeTruthy();
    expect(screen.getByRole('region', { name: 'Datos y campos' }).textContent).toContain('Orders');
  });

  it('el entry monta el conjunto de nodos que el CSS apila: 2 paneles abiertos, 2 tiras, 2 separadores', async () => {
    render(<AuthoringEntry />);
    await screen.findByTestId('authoring-editor-root');
    expect(document.querySelectorAll('.dv-right-panes .dv-side-strip')).toHaveLength(2);
    expect(document.querySelectorAll('.dv-right-panes .dv-pane-resizer')).toHaveLength(2);
    expect(document.querySelector('.dv-right-panes .dv-inspector')).toBeTruthy();
    expect(document.querySelector('.dv-right-panes .dv-pane-data')).toBeTruthy();
  });
});


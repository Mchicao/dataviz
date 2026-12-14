import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, test } from 'vitest';
import { VisualAuthoringEditor, createAuthoringDocument } from '../src/authoring';

afterEach(() => { cleanup(); window.localStorage.clear(); });

test('renders unified top header with DataVIZ brand link, language toggle, and navigation buttons in English by default, and switches to Spanish on click', () => {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
  const brand = document.querySelector('.dv-brand-title');
  expect(brand).not.toBeNull();
  expect(brand?.textContent).toBe('DataVIZ');

  const dvSquare = [...document.querySelectorAll('.dv-studio-brand span')].find(el => el.textContent === 'DV');
  expect(dvSquare).toBeUndefined();

  const navLinks = document.querySelector('.dv-nav-links');
  expect(navLinks).not.toBeNull();
  expect(navLinks?.textContent).toContain('Create dashboards');
  expect(navLinks?.textContent).toContain('View dashboard');
  expect(navLinks?.textContent).toContain('Agents');

  const esBtn = [...document.querySelectorAll('.demo-lang-toggle button')].find(b => b.textContent === 'ES');
  expect(esBtn).not.toBeNull();

  fireEvent.click(esBtn!);
  expect(navLinks?.textContent).toContain('Crear dashboards');
  expect(navLinks?.textContent).toContain('Ver dashboard');
  expect(navLinks?.textContent).toContain('Agentes');
});

test('minimizes the assistant panel when clicking its header banner and expands back on strip click', async () => {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);

  const prompt = await screen.findByRole('textbox', { name: 'Describe el dashboard' }) as HTMLTextAreaElement;
  const assistantHeading = document.querySelector('.dv-agent-pane .dv-pane-header');
  expect(assistantHeading).not.toBeNull();
  expect(assistantHeading?.textContent).toContain('Assistant');
  fireEvent.change(prompt, { target: { value: 'keep this draft prompt' } });

  fireEvent.click(assistantHeading!);

  const strip = document.querySelector('.dv-side-strip[aria-label*="assistant"], .dv-side-strip[aria-label*="asistente"]');
  expect(strip).not.toBeNull();
  expect(strip?.textContent).toContain('Assistant');

  expect(prompt.isConnected).toBe(true);

  fireEvent.click(strip!);

  expect(document.querySelector('.dv-agent-pane')).not.toBeNull();
  expect(prompt.value).toBe('keep this draft prompt');
});

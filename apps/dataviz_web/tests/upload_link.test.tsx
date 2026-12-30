import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { StrictMode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import UploadPage from '../src/connections/UploadPage';

const TOKEN = `dGVuYW50.${'a'.repeat(43)}`;
const FILE = '/api/upload-links/file';
const reply = (body: unknown, status = 200): Response => Response.json(body, { status });
const details = (maxBytes = 1024) => () => reply({ source_name: 'Sales.twbx', expires_at: '2099-01-01T10:15:00Z', max_bytes: maxBytes });
const stored = () => reply({ source_key: 'tenant/uploads/p/a/key.twbx', source_name: 'Sales.twbx', source_kind: 'tableau', size_bytes: 4 }, 201);

type Answer = (init?: RequestInit) => Response | Promise<Response>;
const calls: { url: string; init?: RequestInit }[] = [];

function serve(...answers: Answer[]): void {
  vi.stubGlobal('fetch', vi.fn(async (url: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(url), init });
    const answer = answers.shift();
    return answer ? answer(init) : reply({ error: 'UNEXPECTED' }, 500);
  }));
}

const open = (hash = `#${TOKEN}`, locale: 'en' | 'es' = 'en') => {
  window.history.replaceState(null, '', `/upload${hash}`);
  return render(<UploadPage locale={locale} />);
};
const button = (name: string) => screen.getByRole<HTMLButtonElement>('button', { name });
const choose = async (file: File) => {
  const input = await screen.findByLabelText('File');
  fireEvent.change(input, { target: { files: [file] } });
  return input;
};
const workbook = (body = 'data', name = 'Local copy.twbx') => new File([body], name);

beforeEach(() => { calls.length = 0; localStorage.clear(); sessionStorage.clear(); });
afterEach(() => { cleanup(); vi.unstubAllGlobals(); window.history.replaceState(null, '', '/'); });

describe('upload link', () => {
  it('takes the token out of the address bar and sends the file only in a header', async () => {
    serve(details(), stored);
    const view = open();
    await expect(screen.findByText('Your agent expects the file Sales.twbx.')).resolves.toBeTruthy();
    expect(window.location.href).not.toContain(TOKEN);
    expect(view.container.innerHTML).not.toContain(TOKEN);
    expect(localStorage.length + sessionStorage.length).toBe(0);
    const file = workbook();
    await choose(file);
    fireEvent.click(button('Upload'));
    const done = await screen.findByRole('heading', { name: 'File uploaded' });
    await waitFor(() => expect(document.activeElement).toBe(done));
    expect(screen.getByRole('status').textContent).toContain('Go back to the conversation with your agent');
    expect(calls.map((call) => [call.init?.method ?? 'GET', call.url])).toEqual([['GET', FILE], ['POST', FILE]]);
    expect(calls[1].init?.body).toBe(file);
    for (const call of calls) {
      expect(new Headers(call.init?.headers).get('X-Upload-Link')).toBe(TOKEN);
      expect(call.init).toMatchObject({ cache: 'no-store', credentials: 'omit', redirect: 'error', referrerPolicy: 'no-referrer' });
    }
  });

  it('keeps the token when React mounts the page twice', async () => {
    serve(details(), details());
    window.history.replaceState(null, '', `/upload#${TOKEN}`);
    render(<StrictMode><UploadPage locale="es" /></StrictMode>);
    await expect(screen.findByText('Tu agente espera el archivo Sales.twbx.')).resolves.toBeTruthy();
  });

  it('explains a missing or refused link without asking for a file', async () => {
    serve();
    open('');
    await expect(screen.findByRole('heading', { name: 'This link cannot be used' })).resolves.toBeTruthy();
    expect(calls).toHaveLength(0);
    cleanup();
    serve(() => reply({ error: 'UPLOAD_LINK_INVALID' }, 403));
    open();
    await expect(screen.findByRole('heading', { name: 'This link cannot be used' })).resolves.toBeTruthy();
    expect(screen.queryByLabelText('File')).toBeNull();
  });

  it('checks file type and size limits, and retries busy uploads', async () => {
    serve(details(8), () => reply({ error: 'UPLOAD_LINK_BUSY' }, 409), () => reply({ error: 'UPLOADS_BUSY' }, 429), stored);
    open();
    await choose(new File(['data'], 'Report.pbix'));
    expect(screen.getByRole('alert').textContent).toBe('Choose a .twbx file, as your agent expects.');
    expect(button('Upload').disabled).toBe(true);
    await choose(new File(['data'], '.twbx'));
    expect(screen.getByRole('alert').textContent).toBe('Choose a .twbx file, as your agent expects.');
    await choose(workbook('123456789'));
    expect(screen.getByRole('alert').textContent).toBe('The file is larger than 0.1 KB.');
    expect(button('Upload').disabled).toBe(true);
    await choose(workbook());
    fireEvent.click(button('Upload'));
    await expect(screen.findByText('An upload is already in progress with this link. Wait a minute and retry.')).resolves.toBeTruthy();
    fireEvent.click(button('Retry'));
    await expect(screen.findByText('Other uploads are in progress. Retry in a few minutes.')).resolves.toBeTruthy();
    fireEvent.click(button('Retry'));
    await expect(screen.findByRole('heading', { name: 'File uploaded' })).resolves.toBeTruthy();
  });

  it('shows the service message for unknown errors and clears a rejected package', async () => {
    serve(details(), () => reply({ error: 'NEW_CODE', message: 'Check the source.' }, 422),
      () => reply({ error: 'MIGRATION_INPUT_ARCHIVE', message: 'Invalid ZIP.' }, 422));
    open();
    await choose(workbook());
    fireEvent.click(button('Upload'));
    expect((await screen.findByRole('alert')).textContent).toBe('The upload did not complete. Check the source.');
    fireEvent.click(button('Retry'));
    await screen.findByText(/The package cannot be read/);
    expect(button('Upload').disabled).toBe(true);
    expect(screen.getByRole('alert').textContent).not.toContain('Invalid ZIP.');
  });

  it('closes when the link expires during upload and clears a server-rejected file', async () => {
    serve(details(), () => reply({ error: 'UPLOAD_CONTENT_INVALID' }, 400), () => reply({ error: 'UPLOAD_LINK_INVALID' }, 403));
    open();
    const input = await choose(workbook());
    fireEvent.click(button('Upload'));
    await expect(screen.findByText(/content does not match/)).resolves.toBeTruthy();
    expect(button('Upload').disabled).toBe(true);
    await waitFor(() => expect(document.activeElement).toBe(input));
    fireEvent.change(input, { target: { files: [workbook()] } });
    fireEvent.click(button('Upload'));
    const closed = await screen.findByRole('heading', { name: 'This link cannot be used' });
    await waitFor(() => expect(document.activeElement).toBe(closed));
    expect(screen.queryByLabelText('File')).toBeNull();
  });

  it('cancels an upload and retries a link that could not be checked', async () => {
    serve(() => Promise.reject(new TypeError('offline')), details(), (init) => new Promise((_resolve, reject) => {
      init?.signal?.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError')));
    }));
    open();
    const retry = await screen.findByRole('button', { name: 'Retry' });
    retry.focus();
    fireEvent.click(retry);
    const input = await screen.findByLabelText('File');
    await waitFor(() => expect(document.activeElement).toBe(input));
    fireEvent.change(input, { target: { files: [workbook()] } });
    fireEvent.click(button('Upload'));
    await waitFor(() => expect(calls).toHaveLength(3));
    expect(screen.getByRole('progressbar', { name: 'Upload a file for your agent' })).toBeTruthy();
    fireEvent.click(button('Cancel'));
    await expect(screen.findByText('Upload cancelled. You can try again.')).resolves.toBeTruthy();
    expect(button('Upload').disabled).toBe(false);
  });
});

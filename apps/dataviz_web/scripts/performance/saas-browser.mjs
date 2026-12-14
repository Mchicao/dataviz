import { createHash, randomBytes } from 'node:crypto';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { createServer as createHttpServer } from 'node:http';
import { cpus, platform, release } from 'node:os';
import { resolve } from 'node:path';
import { chromium } from 'playwright-core';
import { createServer } from 'vite';

const APP_PORT = Number(process.env.SAAS_APP_PORT ?? 3107);
const IDP_PORT = Number(process.env.SAAS_IDP_PORT ?? 3108);
const APP = `http://127.0.0.1:${APP_PORT}`;
const IDP = `http://127.0.0.1:${IDP_PORT}`;
const AUTHORITY = `${IDP}/oidc`;
const CLIENT_ID = 'dataviz-spa';
const RESOURCE = 'https://api.example.test/dataviz';
const INVITE = randomBytes(32).toString('base64url');
const output = resolve(process.env.PERFORMANCE_OUTPUT_DIR ?? '../../.cache/test_runs/saas-20261111/claude-saas-browser');
const opaque = () => randomBytes(32).toString('base64url');
const b64 = (value) => Buffer.from(JSON.stringify(value)).toString('base64url');
const s256 = (verifier) => createHash('sha256').update(verifier).digest('base64url');

function startProvider() {
  const log = [];
  const codes = new Map();
  const issued = { access: [], refresh: [], id: [] };
  const grants = [];
  const revoked = [];
  const logouts = [];
  const cors = { 'Access-Control-Allow-Origin': APP, 'Access-Control-Allow-Headers': 'content-type', 'Access-Control-Allow-Methods': 'GET, POST' };
  const send = (res, status, body, headers = {}) => {
    res.writeHead(status, { 'Cache-Control': 'no-store', ...headers });
    res.end(typeof body === 'string' ? body : JSON.stringify(body));
  };
  const server = createHttpServer(async (req, res) => {
    const url = new URL(req.url ?? '/', IDP);
    let body = '';
    for await (const chunk of req) { body += chunk; }
    log.push({ method: req.method, url: url.href, referer: req.headers.referer ?? null, authorization: req.headers.authorization ?? null });
    if (req.method === 'OPTIONS') { send(res, 204, '', cors); return; }
    if (url.pathname === '/oidc/.well-known/openid-configuration') {
      send(res, 200, { issuer: AUTHORITY, authorization_endpoint: `${AUTHORITY}/auth`, token_endpoint: `${AUTHORITY}/token`,
        revocation_endpoint: `${AUTHORITY}/revoke`, end_session_endpoint: `${AUTHORITY}/logout`, jwks_uri: `${AUTHORITY}/jwks`,
        code_challenge_methods_supported: ['S256'] }, { ...cors, 'Content-Type': 'application/json' });
      return;
    }
    if (url.pathname === '/oidc/auth') {
      const q = url.searchParams;
      const valid = q.get('client_id') === CLIENT_ID && q.get('redirect_uri') === `${APP}/auth/callback` && q.get('response_type') === 'code'
        && q.get('code_challenge_method') === 'S256' && q.get('code_challenge') && q.get('state') && q.get('nonce') && q.get('resource') === RESOURCE;
      if (!valid) { send(res, 400, 'invalid authorization request', { 'Content-Type': 'text/plain' }); return; }
      const code = opaque();
      codes.set(code, { challenge: q.get('code_challenge'), nonce: q.get('nonce') });
      const target = `${APP}/auth/callback?code=${code}&state=${encodeURIComponent(q.get('state'))}`;
      send(res, 200, `<!doctype html><title>Simulated provider</title><a id="approve" href="${target.replaceAll('&', '&amp;')}">Approve synthetic user</a>`,
        { 'Content-Type': 'text/html', 'Referrer-Policy': 'no-referrer' });
      return;
    }
    if (url.pathname === '/oidc/token' && req.method === 'POST') {
      const form = new URLSearchParams(body);
      grants.push(form.get('grant_type'));
      const entry = codes.get(form.get('code') ?? '');
      codes.delete(form.get('code') ?? '');
      if (form.get('grant_type') !== 'authorization_code' || !entry || s256(form.get('code_verifier') ?? '') !== entry.challenge
        || form.get('client_id') !== CLIENT_ID || form.get('resource') !== RESOURCE || form.has('client_secret')) {
        send(res, 400, { error: 'invalid_grant' }, { ...cors, 'Content-Type': 'application/json' });
        return;
      }
      const now = Math.floor(Date.now() / 1000);
      const idToken = `${b64({ alg: 'RS256', typ: 'JWT' })}.${b64({ iss: AUTHORITY, sub: 'synthetic-subject', aud: CLIENT_ID, exp: now + 300, iat: now, nonce: entry.nonce, name: 'Synthetic User' })}.c2ln`;
      const access = opaque();
      const refresh = opaque();
      issued.access.push(access); issued.refresh.push(refresh); issued.id.push(idToken);
      send(res, 200, { access_token: access, refresh_token: refresh, id_token: idToken, token_type: 'Bearer', expires_in: 3600 }, { ...cors, 'Content-Type': 'application/json' });
      return;
    }
    if (url.pathname === '/oidc/revoke' && req.method === 'POST') { revoked.push(new URLSearchParams(body).get('token')); send(res, 200, '', cors); return; }
    if (url.pathname === '/oidc/logout') {
      logouts.push(url.href);
      const back = url.searchParams.get('post_logout_redirect_uri');
      send(res, back === `${APP}/app` ? 302 : 400, '', back === `${APP}/app` ? { Location: back } : {});
      return;
    }
    send(res, 404, '');
  });
  return new Promise((resolve) => { server.listen(IDP_PORT, '127.0.0.1', () => resolve({ server, log, issued, grants, revoked, logouts })); });
}

const server = await createServer({ logLevel: 'error', server: { host: '127.0.0.1', port: APP_PORT, strictPort: true, hmr: false, watch: null } });
let browser;
let provider;
try {
  await server.listen();
  provider = await startProvider();
  const authoring = await server.ssrLoadModule('/src/authoring/index.ts');
  const runtimeTypes = await server.ssrLoadModule('/src/runtime/types.ts');
  const seed = authoring.getHeadVersion(authoring.createAuthoringDocument());
  const emptyRuntime = { plan: { schema_version: runtimeTypes.RENDER_PLAN_SCHEMA_VERSION, visuals: [] }, results: { schema_version: runtimeTypes.RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} } };
  const meta = { checksum: 'a'.repeat(64), created_at: '2026-11-01T00:00:00Z', created_by: 'synthetic', id: 'v4', message: null, parent_version_id: null, version_number: 4 };
  const principal = { id: 'server-principal', tenant_id: 'tenant-synthetic', organization_id: 'org-synthetic' };
  const candidate = { id: 'candidate', tenant_id: principal.tenant_id, organization_id: principal.organization_id, project_id: 'pA', kind: 'publish', target_version: 4, expected_published_version: 3,
    target_checksum: meta.checksum, diff_sha256: meta.checksum, requested_by: 'synthetic-requester', requested_at: '2026-11-11T00:00:00Z' };
  const approval = { ...candidate, id: 'approval', candidate_id: candidate.id, approved_by: principal.id, approved_at: '2026-11-11T00:01:00Z' };
  const ir = { interaction: seed.interaction_ir, presentation: seed.presentation_ir, semantic: seed.model };
  const data = { evidence_version: 1, status: 'managed', immutable: true, dataset_binding_sha256: meta.checksum, sources: [] };
  const capabilities = { view: true, edit: true, request_publish: true, publish: false, manage: false };

  browser = await chromium.launch({ executablePath: process.env.CHROME_PATH ?? 'C:/Program Files/Google/Chrome/Application/chrome.exe', headless: true });
  const checks = [];
  const check = (name, ok, detail) => { checks.push({ name, ok: Boolean(ok), ...(detail === undefined ? {} : { detail }) }); };
  const timings = {};

  const openContext = async (auth) => {
    const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, reducedMotion: 'reduce' });
    await context.addInitScript((value) => {
      window.__DATAVIZ_CONFIG__ = value === null ? {} : { auth: value };
      addEventListener('pageshow', (event) => { window.__pageshowPersisted = event.persisted; });
    }, auth);
    const api = [];
    const state = { accessDelay: new Map(), next401: false, published: 3, schedules: [], access: new Map([['pA', ['consume', 'author', 'request_publish', 'publish', 'manage_connections']], ['pB', ['consume']]]) };
    await context.route(`${APP}/api/**`, async (route) => {
      const request = route.request();
      const url = new URL(request.url());
      const headers = await request.allHeaders();
      const call = { method: request.method(), path: `${url.pathname}${url.search}`, authorization: headers.authorization ?? null, referer: headers.referer ?? null, body: request.postData() ?? '' };
      api.push(call);
      const reply = (status, body) => route.fulfill({ status, contentType: 'application/json', headers: { 'Cache-Control': 'no-store' }, body: JSON.stringify(body) });
      const project = /^\/api\/projects\/([^/]+)\/(access|authoring\/versions(?:\/(v\d+))?)$/.exec(url.pathname);
      if (url.pathname === '/api/projects/pR/access') { return route.fulfill({ status: 302, headers: { Location: 'https://evil.example/steal' } }); }
      if (url.pathname === '/api/workspaces') { return reply(200, { items: [{ id: 'w1', name: 'Synthetic workspace', role: 'editor', capabilities, can_create_project: false }] }); }
      if (url.pathname === '/api/workspaces/w1/projects') {
        return reply(200, { workspace_id: 'w1', next_cursor: null, items: ['A', 'B'].map((letter) => ({ id: `p${letter}`, name: `Project ${letter}`, description: null,
          created_at: '2026-11-01T00:00:00Z', role: 'editor', capabilities, published: { version_number: 4, version_id: 'v4', published_at: '2026-11-01T00:00:00Z' }, draft: null })) });
      }
      if (project?.[2] === 'access') {
        if (state.next401) { state.next401 = false; return reply(401, { error: 'UNAUTHORIZED' }); }
        const delay = state.accessDelay.get(project[1]);
        if (delay) { await new Promise((resolve) => { setTimeout(resolve, delay); }); }
        return reply(200, { schema_version: '1.0', project_id: project[1], principal, permissions: state.access.get(project[1]) ?? [] });
      }
      if (project && project[3]) { return reply(200, { schema_version: '1.0', project_id: project[1], version: { ...meta, interaction: seed.interaction_ir, presentation: seed.presentation_ir, semantic: seed.model } }); }
      if (project) { return reply(200, { schema_version: '1.0', project_id: project[1], anchor: { id: 'v4', version_number: 4 }, has_more: false, next_cursor: null, published_version: state.published, published_version_id: `v${state.published}`, versions: [meta] }); }
      if (url.pathname === '/api/projects/pA/tabular-sources') {
        return reply(200, { base_version: 4, base_checksum: meta.checksum, status: 'ready', sources: [], max_import_bytes: 4096,
          postgres_status: 'configured', postgres_profiles: [{ id: 'sales', source_id: `pgsrc_${meta.checksum}`, name: 'Sales extract' }], dataset_refresh_status: 'configured' });
      }
      if (url.pathname === '/api/projects/pA/dataset-refresh-schedules') {
        if (request.method() === 'POST') {
          state.schedules = [{ ...JSON.parse(call.body), id: 'schedule', project_id: 'pA', enabled: true,
            next_due_at: '2026-11-12T12:00:00Z', last_success_version_id: null, last_failure_code: null }];
          return reply(200, state.schedules[0]);
        }
        return reply(200, { items: state.schedules });
      }
      if (url.pathname === '/api/projects/pA/dataset-refresh-schedules/schedule/cancel' && request.method() === 'POST') {
        state.schedules = state.schedules.map((item) => ({ ...item, enabled: false }));
        return reply(200, state.schedules[0]);
      }
      if (url.pathname === '/api/projects/pA/dataset-refresh-schedules/schedule/runs') {
        return reply(200, { items: [{ id: 'run', project_id: 'pA', schedule_id: 'schedule', status: 'succeeded', attempt: 1,
          scheduled_for: '2026-11-12T12:00:00Z', draft_version_id: 'synthetic-draft-v5', error_code: null }] });
      }
      if (url.pathname === '/api/publication-candidates/candidate') {
        return reply(200, { candidate, published_version: state.published, diff_sha256: meta.checksum,
          diff: { review_version: 2, base: { version: 3, ir, data }, target: { version: 4, ir, data }, data_changes: { comparison: 'verified', sources: [] } } });
      }
      if (url.pathname === '/api/publication-candidates/candidate/approve' && request.method() === 'POST') { return reply(201, approval); }
      if (url.pathname === '/api/publication-candidates/candidate/activate' && request.method() === 'POST') {
        if (JSON.parse(call.body).approval_id !== approval.id) { return reply(409, { error: 'WRONG_APPROVAL' }); }
        state.published = 4;
        return reply(200, { ...approval, id: 'record', approval_id: approval.id, previous_version: 3, published_by: principal.id, published_at: '2026-11-11T00:02:00Z' });
      }
      if (/^\/api\/versions\/v\d+\/runtime$/.test(url.pathname)) { return reply(200, emptyRuntime); }
      if (url.pathname === '/api/workspace-invitations/accept' && request.method() === 'POST') { return reply(200, { workspace_id: 'w1', scope: 'organization', project_id: null, role: 'viewer' }); }
      call.unmatched = true;
      return reply(404, { error: 'NOT_FOUND' });
    });
    const page = await context.newPage();
    const consoleText = [];
    const urls = [];
    const pageErrors = [];
    page.on('console', (message) => consoleText.push(message.text()));
    page.on('pageerror', (error) => pageErrors.push(error.message));
    page.on('request', (request) => urls.push(request.url()));
    page.on('framenavigated', (frame) => { if (frame === page.mainFrame()) { urls.push(frame.url()); } });
    return { context, page, api, state, consoleText, urls, pageErrors };
  };

  for (const [label, auth] of [['unconfigured', null], ['disabled', { mode: 'disabled' }], ['local-demo', { mode: 'local-demo' }]]) {
    const ctx = await openContext(auth);
    for (const path of ['/app', '/app/projects/pA', `/app/invitations/accept#invite=${INVITE}`]) {
      await ctx.page.goto(`${APP}${path}`, { waitUntil: 'networkidle' });
      await ctx.page.locator('.dv-saas main').waitFor();
      check(`${label} ${path.split('#')[0]}: fragment stripped`, !ctx.page.url().includes('#'));
    }
    check(`${label}: zero /api requests`, ctx.api.length === 0, ctx.api.length);
    check(`${label}: no provider contact`, !ctx.urls.some((url) => url.startsWith(IDP)));
    await ctx.context.close();
  }
  check('non-OIDC modes: provider untouched', provider.log.length === 0, provider.log.length);

  const auth = { mode: 'oidc', authority: AUTHORITY, clientId: CLIENT_ID, resource: RESOURCE, apiOrigins: [APP], signedOutPath: '/app' };
  const ctx = await openContext(auth);
  const { page, api, state } = ctx;
  await page.goto(`${APP}/app/invitations/accept#invite=${INVITE}`, { waitUntil: 'networkidle' });
  await page.getByText('After signing in, paste the invitation link here again.').waitFor();
  check('signed-out invitation: fragment stripped before any request', !page.url().includes(INVITE) && api.length === 0 && provider.log.length === 0);
  await page.goto(`${APP}/app`, { waitUntil: 'networkidle' });
  await page.waitForTimeout(500);
  check('no auto-login: stays on /app without provider or API traffic', page.url() === `${APP}/app` && provider.log.length === 0 && api.length === 0);

  const signIn = async () => {
    await page.getByRole('button', { name: 'Sign in' }).click();
    await page.waitForURL(`${AUTHORITY}/auth?**`);
    const started = Date.now();
    await page.locator('#approve').click();
    return started;
  };
  let started = await signIn();
  await page.getByRole('heading', { name: 'Synthetic workspace' }).waitFor();
  timings.callbackToCatalogMs = Date.now() - started;
  check('callback completed once (StrictMode)', provider.grants.filter((grant) => grant === 'authorization_code').length === 1, [...provider.grants]);
  check('clean URL after callback', page.url() === `${APP}/app`);
  const storage = await page.evaluate(() => ({ session: { ...sessionStorage }, local: { ...localStorage } }));
  check('PKCE state removed from sessionStorage', !Object.keys(storage.session).some((key) => key.startsWith('dataviz.oidc.')), Object.keys(storage.session));
  await page.evaluate(() => { window.__spaMarker = 'kept'; });

  const until = async (predicate, timeout = 10_000) => {
    const deadline = Date.now() + timeout;
    while (!predicate()) {
      if (Date.now() > deadline) { throw new Error('Timed out waiting for condition'); }
      await new Promise((resolve) => { setTimeout(resolve, 10); });
    }
  };
  const timed = async (name, action, ready) => {
    const begin = Date.now();
    await action();
    await ready();
    (timings[name] ??= []).push(Date.now() - begin);
  };
  await timed('catalogToEditorMs', () => page.getByRole('link', { name: 'Edit: Project A' }).click(),
    () => page.getByText('Guardado en el servicio').waitFor());
  check('editor bootstrapped from the authorized remote head', api.some((call) => call.path === '/api/projects/pA/authoring/versions/v4'));
  check('SaaS editor does not duplicate public-demo navigation or language controls', await page.locator('.dv-nav-links, .dv-authoring-shell .demo-lang-toggle').count() === 0);
  check('focus moved into main after SPA navigation', await page.evaluate(() => document.activeElement?.tagName === 'MAIN' || Boolean(document.activeElement?.closest('main'))));
  await page.getByRole('button', { name: 'Conexiones', exact: true }).click();
  await until(() => api.some((call) => call.path === '/api/projects/pA/tabular-sources'));
  check('editor connections discover through the memory-only session without a static token', api.some((call) => call.path.endsWith('/tabular-sources') && call.authorization?.startsWith('Bearer ')));
  await page.getByText('No refresh schedules.', { exact: true }).waitFor();
  check('refresh scheduling does not POST on load', !api.some((call) => call.method === 'POST'));
  await page.getByText('Schedule or replace refresh', { exact: true }).click();
  await page.getByRole('button', { name: 'Save schedule', exact: true }).click();
  await page.getByText('Schedule saved. No data was published.', { exact: true }).waitFor();
  check('refresh scheduling submits once without client identity fields', api.filter((call) => call.method === 'POST').length === 1
    && Object.keys(JSON.parse(api.find((call) => call.method === 'POST').body)).sort().join(',') === 'interval_seconds,max_attempts,missed_run_policy,profile_id');
  await page.getByRole('button', { name: 'Run history: Sales extract', exact: true }).click();
  await page.getByText('synthetic-draft-v5', { exact: true }).waitFor();
  check('refresh history is bounded and shows the returned draft identity', api.some((call) => call.path.endsWith('/runs?limit=20')));
  await page.getByText('Schedule or replace refresh', { exact: true }).click();
  await mkdir(output, { recursive: true });
  await page.locator('.dv-refresh').screenshot({ path: resolve(output, 'refresh-history.png') });
  await page.getByRole('button', { name: 'Cancel schedule: Sales extract', exact: true }).click();
  await page.getByText(/Cancelled · 3600s/).waitFor();
  check('refresh cancellation disables the schedule without publishing', state.schedules[0]?.enabled === false
    && !api.some((call) => /publication-candidates|publication-requests/.test(call.path)));
  await page.locator('.dv-refresh').screenshot({ path: resolve(output, 'refresh-schedules.png') });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByRole('button', { name: 'Reload schedules', exact: true }).scrollIntoViewIfNeeded();
  check('mobile refresh controls stay within the document width', await page.locator('.dv-refresh').evaluate((node) =>
    node.getBoundingClientRect().right <= innerWidth + 1 && document.documentElement.scrollWidth <= innerWidth));
  await page.screenshot({ path: resolve(output, 'refresh-mobile.png'), fullPage: true });
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.getByRole('button', { name: 'Conexiones', exact: true }).click();
  await page.getByRole('button', { name: 'Review candidate', exact: true }).click();
  await page.getByLabel('Candidate ID', { exact: true }).fill('candidate');
  await page.getByRole('button', { name: 'Review', exact: true }).click();
  await page.getByText('Verified data comparison').waitFor();
  check('editor review does not approve or activate on load', !api.some((call) => call.method === 'POST' && call.path.includes('/publication-candidates/')));
  await page.getByRole('checkbox', { name: 'I approve this reviewed candidate and its changes.' }).check();
  await page.getByRole('button', { name: 'Approve candidate', exact: true }).click();
  await page.getByText('Approval saved by the server').waitFor();
  check('editor approval never auto-activates', !api.some((call) => call.path.endsWith('/activate')));
  await page.getByRole('checkbox', { name: 'I confirm activation of this reviewed candidate with this approval ID.' }).check();
  await page.getByRole('button', { name: 'Activate publication', exact: true }).click();
  await page.getByText('Activation saved by the server').waitFor();
  await page.getByText('Versión publicada: v4', { exact: true }).waitFor();
  check('editor activation reloads the canonical published version', state.published === 4 && api.filter((call) => call.path.startsWith('/api/projects/pA/authoring/versions?')).length >= 2);
  await mkdir(output, { recursive: true });
  await page.getByText('Activation saved by the server').scrollIntoViewIfNeeded();
  await page.screenshot({ path: resolve(output, 'editor-publication.png'), fullPage: true });
  await page.getByRole('button', { name: 'Close review', exact: true }).click();
  await timed('editorToReviewShellMs', () => page.getByRole('link', { name: 'Publication review' }).click(),
    () => page.locator('.dv-publication-review h2').waitFor());
  await page.goBack();
  await page.getByText('Guardado en el servicio').waitFor();
  check('Back returns to the editor inside the same document', await page.evaluate(() => window.__spaMarker === 'kept'));
  for (let index = 0; index < 5; index++) {
    await page.getByRole('link', { name: 'Projects', exact: true }).click();
    await page.getByRole('heading', { name: 'Synthetic workspace' }).waitFor();
    await timed('catalogToEditorMs', () => page.getByRole('link', { name: 'Edit: Project A' }).click(), () => page.getByText('Guardado en el servicio').waitFor());
  }
  await page.getByRole('link', { name: 'Projects', exact: true }).click();
  await timed('catalogToViewerRuntimeServedMs', () => page.getByRole('link', { name: 'View: Project A' }).click(),
    () => until(() => api.some((call) => call.path === '/api/versions/v4/runtime')));
  await page.waitForLoadState('networkidle');
  check('viewer shows no error after the runtime read', !(await page.locator('.dv-saas main [role="alert"]').count()));
  check('viewer read the runtime through the session fetch', api.some((call) => call.path === '/api/versions/v4/runtime' && call.authorization?.startsWith('Bearer ')));
  check('SPA navigation kept the document (memory-only session survives)', await page.evaluate(() => window.__spaMarker === 'kept'));

  await page.evaluate(() => { history.pushState(null, '', '/app/view?version=v4&endpoint=https://evil.example/runtime'); dispatchEvent(new PopStateEvent('popstate')); });
  await page.waitForLoadState('networkidle');
  check('no request left the app origin or provider', ctx.urls.every((url) => url.startsWith(APP) || url.startsWith(IDP) || url.startsWith('data:') || url === 'about:blank'));

  state.accessDelay.set('pA', 1200);
  await page.evaluate(() => {
    window.__flash = [];
    new MutationObserver(() => {
      if (location.pathname === '/app/projects/pB' && document.querySelector('#authoring-editor-root')) { window.__flash.push(location.pathname); }
    }).observe(document.body, { childList: true, subtree: true });
    history.pushState(null, '', '/app/projects/pA'); dispatchEvent(new PopStateEvent('popstate'));
    history.pushState(null, '', '/app/projects/pB'); dispatchEvent(new PopStateEvent('popstate'));
  });
  await page.getByText('You cannot edit this project.').waitFor();
  await page.waitForTimeout(1600);
  check('no data flash across project switch', (await page.evaluate(() => window.__flash.length)) === 0 && !(await page.locator('#authoring-editor-root').count()));
  state.accessDelay.clear();

  await page.evaluate(() => { history.pushState(null, '', '/app/projects/pR'); dispatchEvent(new PopStateEvent('popstate')); });
  await page.getByText('The project is unavailable or access was denied.').waitFor();
  const offOrigin = ctx.urls.filter((url) => { try { return new URL(url).hostname === 'evil.example'; } catch { return false; } });
  check('3xx from the API is refused: no request or navigation to evil.example', offOrigin.length === 0, offOrigin);
  check('refused redirect shows retry and keeps the session', (await page.getByRole('button', { name: 'Retry' }).count()) === 1
    && (await page.getByRole('button', { name: 'Sign out' }).count()) === 1 && api.filter((call) => call.path === '/api/projects/pR/access').length === 1);

  state.next401 = true;
  await page.evaluate(() => { history.pushState(null, '', '/app/projects/pA'); dispatchEvent(new PopStateEvent('popstate')); });
  await page.getByText('The server did not accept your session.').waitFor();
  const providerBefore = provider.log.length;
  const apiBefore = api.length;
  await page.waitForTimeout(800);
  const body401 = await page.locator('body').textContent() ?? '';
  check('401 cleared project and catalog content', !body401.includes('Synthetic workspace') && !(await page.locator('#authoring-editor-root').count()));
  check('401 caused no auto-login loop or further API calls', provider.log.length === providerBefore && api.length === apiBefore && page.url().startsWith(APP));

  started = await signIn();
  await page.getByText('Guardado en el servicio').waitFor();
  timings.callbackToEditorMs = Date.now() - started;
  check('returned to the protected path after sign-in', page.url() === `${APP}/app/projects/pA`);
  await page.getByRole('link', { name: 'Accept invitation' }).first().click();
  await page.getByLabel('Invitation link or code').fill(`https://evil.example/app/invitations/accept#invite=${INVITE}`);
  await page.getByRole('button', { name: 'Review invitation' }).click();
  await page.getByText('The invitation is not valid.').waitFor();
  await page.getByLabel('Invitation link or code').fill(`${APP}/app/invitations/accept#invite=${INVITE}`);
  await page.getByRole('button', { name: 'Review invitation' }).click();
  await page.getByRole('button', { name: 'Accept invitation' }).waitFor();
  check('invitation not auto-accepted', !api.some((call) => call.path === '/api/workspace-invitations/accept'));
  await page.getByRole('button', { name: 'Accept invitation' }).click();
  await page.getByText('You now have viewer access to this workspace.').waitFor();
  const posts = api.filter((call) => call.method === 'POST' && call.path === '/api/workspace-invitations/accept');
  check('invitation accepted exactly once with the pasted token in the body', posts.length === 1 && JSON.parse(posts[0].body).token === INVITE);

  await page.getByRole('button', { name: 'Sign out' }).click();
  await page.waitForURL(`${APP}/app`);
  await page.getByText('You signed out.').or(page.getByText('Sign in to open your workspaces.')).waitFor();
  check('logout carried only the ID token hint', provider.logouts.length === 1
    && new URL(provider.logouts[0]).searchParams.get('id_token_hint') === provider.issued.id.at(-1)
    && [...provider.issued.access, ...provider.issued.refresh].every((secret) => !provider.logouts[0].includes(secret)));
  check('refresh token revoked once per sign-out', provider.revoked.length === 1 && provider.revoked[0] === provider.issued.refresh.at(-1));
  await page.goBack().catch(() => null);
  await page.waitForLoadState('networkidle');
  const backBody = await page.locator('body').textContent() ?? '';
  check('Back after sign-out shows no protected data', !backBody.includes('Synthetic workspace') && !backBody.includes('Guardado en el servicio')
    && !(await page.getByRole('button', { name: 'Sign out' }).count()), { url: page.url(), restoredFromBfcache: await page.evaluate(() => window.__pageshowPersisted ?? null) });

  const secrets = [...provider.issued.access, ...provider.issued.refresh];
  const finalStorage = await page.evaluate(() => JSON.stringify({ session: { ...sessionStorage }, local: { ...localStorage } }));
  const surfaces = [...ctx.urls, ...ctx.consoleText, ...provider.log.map((entry) => `${entry.url} ${entry.referer ?? ''}`), ...api.map((call) => call.referer ?? ''), finalStorage, JSON.stringify(storage)];
  check('no access/refresh token in URLs, Referer, console or storage', secrets.every((secret) => surfaces.every((surface) => !surface.includes(secret))));
  const opened = `${APP}/app/invitations/accept#invite=${INVITE}`;
  const inviteLeaks = [...ctx.urls.filter((url) => url !== opened), ...api.map((call) => `${call.path} ${call.referer ?? ''}`),
    ...provider.log.map((entry) => `${entry.url} ${entry.referer ?? ''}`), ...ctx.consoleText, finalStorage].filter((surface) => surface.includes(INVITE));
  check('invitation token never in later URLs, request bodies other than accept, Referer, console or storage', inviteLeaks.length === 0, inviteLeaks.map((surface) => surface.replace(INVITE, '<invite>')));  check('every /api request carried a bearer', api.every((call) => call.authorization?.startsWith('Bearer ')), api.filter((call) => !call.authorization).map((call) => call.path));
  check('no unmatched /api request', !api.some((call) => call.unmatched), api.filter((call) => call.unmatched).map((call) => call.path));
  check('no page errors', ctx.pageErrors.length === 0, ctx.pageErrors);

  await mkdir(output, { recursive: true });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`${APP}/app`, { waitUntil: 'networkidle' });
  check('mobile sign-in screen has no horizontal overflow', !(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth)));
  await page.screenshot({ path: resolve(output, 'signed-out-mobile.png'), fullPage: true });
  await ctx.context.close();

  const sources = {};
  for (const source of ['src/saas/SaaSEntry.tsx', 'src/saas/ProjectPage.tsx', 'src/saas/PublicationPage.tsx', 'src/saas/InvitationPage.tsx', 'src/saas/routes.ts', 'src/saas/projectAccess.ts',
    'src/saas/saas.css', 'src/auth/controller.ts', 'src/auth/authorizedFetch.ts', 'src/auth/AuthProvider.tsx', 'src/auth/config.ts', 'src/authoring/VisualAuthoringEditor.tsx', 'src/authoring/authoring.css', 'src/connections/api.ts', 'src/connections/refresh.ts', 'src/connections/RefreshSchedules.tsx', 'src/connections/DataConnectionsPanel.tsx', 'src/connections/connections.css', 'src/publication/PublicationActionsPanel.tsx', 'src/publication/actions.ts', 'src/publication/publication.css', 'scripts/performance/saas-browser.mjs', 'package-lock.json']) {
    sources[source] = createHash('sha256').update(await readFile(source)).digest('hex');
  }
  const summarize = (values) => {
    const sorted = [...values].sort((a, b) => a - b);
    return { samples: sorted.length, p50: sorted[Math.floor((sorted.length - 1) / 2)], max: sorted.at(-1) };
  };
  const report = {
    generatedAt: new Date().toISOString(),
    scope: 'Loopback simulated OIDC provider (node:http) + Playwright-routed synthetic API, local Vite dev server (on-demand transforms inflate first samples), headless Chrome. Timings are single-machine wall clock, not paint or hosted latency. Not Logto, hosted SaaS, real network latency or production evidence.',
    browser: await browser.version(), headless: true,
    machine: { node: process.version, os: `${platform()} ${release()}`, cpu: cpus()[0]?.model, logicalCpus: cpus().length },
    timings: Object.fromEntries(Object.entries(timings).map(([key, value]) => [key, Array.isArray(value) ? summarize(value) : value])),
    checks, passed: checks.every((item) => item.ok), sources,
  };
  await writeFile(resolve(output, 'report.json'), `${JSON.stringify(report, null, 2)}\n`);
  console.info(JSON.stringify({ report: resolve(output, 'report.json'), passed: report.passed, failed: checks.filter((item) => !item.ok), timings: report.timings }, null, 2));
  if (!report.passed) { process.exitCode = 1; }
} finally {
  await browser?.close();
  await new Promise((resolve) => { if (provider) { provider.server.close(() => resolve()); } else { resolve(); } });
  await server.close();
}

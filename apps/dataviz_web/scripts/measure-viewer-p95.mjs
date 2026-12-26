import { createHash } from 'node:crypto';
import { access, mkdir, readFile, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { arch, cpus, platform, release, totalmem } from 'node:os';
import { dirname, extname, resolve, sep } from 'node:path';
import { parseArgs } from 'node:util';
import { chromium } from 'playwright-core';

const appRoot = resolve(import.meta.dirname, '..');
const studioRoot = resolve(appRoot, 'dist/studio');
const RUNTIME_PATH = '/synthetic/runtime';
const QUERIES_PATH = '/synthetic/queries';
const MAX_PROBE_SAMPLES = 60;
const MAX_BODY_BYTES = 1024 * 1024;
const MAX_QUERIES = 32;
const REGIONS = ['North', 'South', 'East', 'West'];
const STATES = ['California', 'Texas', 'New York', 'Florida', 'Illinois', 'Washington', 'Georgia', 'Ohio'];
const SEGMENTS = ['Consumer', 'Corporate', 'Home Office'];
const CATEGORIES = Array.from({ length: 12 }, (_, index) => `Category ${String(index + 1).padStart(2, '0')}`);
const MONTHS = Array.from({ length: 12 }, (_, index) => `2026-${String(index + 1).padStart(2, '0')}`);
const DIMENSIONS = new Set(['Region', 'State', 'Segment', 'Category', 'Month']);
const MEASURES = new Set(['Sales', 'Profit']);
const CONTENT_TYPES = {
  '.css': 'text/css; charset=utf-8',
  '.html': 'text/html; charset=utf-8',
  '.jpg': 'image/jpeg',
  '.js': 'text/javascript; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.png': 'image/png',
  '.svg': 'image/svg+xml',
  '.woff2': 'font/woff2',
};
const BROWSER_CANDIDATES = [
  process.env.CHROME_PATH,
  'C:/Program Files/Google/Chrome/Application/chrome.exe',
  'C:/Program Files (x86)/Google/Chrome/Application/chrome.exe',
  process.env.LOCALAPPDATA && `${process.env.LOCALAPPDATA}/Google/Chrome/Application/chrome.exe`,
  'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Microsoft/Edge/Application/msedge.exe',
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/usr/bin/google-chrome',
  '/usr/bin/google-chrome-stable',
  '/usr/bin/chromium',
  '/usr/bin/chromium-browser',
  '/usr/bin/microsoft-edge',
].filter(Boolean);
const USAGE = `Usage: node scripts/measure-viewer-p95.mjs [--rows 1000] [--warmup 3] [--iterations 15]
  [--budget-p95-ms 200] [--json] [--output <path>] [--browser <chrome-or-edge-executable>]`;

function integerOption(values, name, fallback, minimum, maximum) {
  const raw = values[name] ?? String(fallback);
  if (!/^\d+$/.test(raw)) {throw new Error(`--${name} must be an integer, got "${raw}"`);}
  const value = Number(raw);
  if (value < minimum || value > maximum) {throw new Error(`--${name} must be between ${minimum} and ${maximum}, got ${value}`);}
  return value;
}

function parseOptions(argv) {
  const { values } = parseArgs({
    args: argv,
    options: {
      'browser': { type: 'string' },
      'budget-p95-ms': { type: 'string' },
      'help': { type: 'boolean' },
      'iterations': { type: 'string' },
      'json': { type: 'boolean' },
      'output': { type: 'string' },
      'rows': { type: 'string' },
      'warmup': { type: 'string' },
    },
    strict: true,
  });
  if (values.help) {return { help: true };}
  const rows = integerOption(values, 'rows', 1000, 1, 1_000_000);
  const warmup = integerOption(values, 'warmup', 3, 0, MAX_PROBE_SAMPLES - 1);
  const iterations = integerOption(values, 'iterations', 15, 1, MAX_PROBE_SAMPLES);
  if (warmup + iterations > MAX_PROBE_SAMPLES) {
    throw new Error(`--warmup plus --iterations must not exceed ${MAX_PROBE_SAMPLES}, got ${warmup + iterations}`);
  }
  const budget = Number(values['budget-p95-ms'] ?? '200');
  if (!Number.isFinite(budget) || budget <= 0) {throw new Error(`--budget-p95-ms must be a positive number, got "${values['budget-p95-ms']}"`);}
  return { browser: values.browser, budgetP95Ms: budget, iterations, json: Boolean(values.json), output: values.output, rows, warmup };
}

function syntheticRows(count) {
  return Array.from({ length: count }, (_, index) => ({
    Category: CATEGORIES[(index * 7) % CATEGORIES.length],
    Month: MONTHS[(index * 5) % MONTHS.length],
    Profit: ((index * 13) % 160) - 40,
    Region: REGIONS[index % REGIONS.length],
    Sales: 100 + ((index * 37) % 900),
    Segment: SEGMENTS[index % SEGMENTS.length],
    State: STATES[(index * 3) % STATES.length],
  }));
}

function queryFor(groupBy, measures) {
  return { filters: [], from_datasource: 'synthetic', group_by: groupBy, measures };
}

function syntheticPlan(planSchemaVersion) {
  const visual = (name, page, kind, title, roles, query, geometry) => ({
    data_roles: roles, geometry, kind, name, page, query, title,
  });
  const visuals = [
    visual('total_sales', 'Overview', 'card', 'Total sales', { value: 'measure:Sales' }, queryFor([], ['Sales']), { height: 140, width: 300, x: 0, y: 0 }),
    visual('regions', 'Overview', 'column', 'Sales by region', { x_axis: 'field:Region', y_axis: 'measure:Sales' }, queryFor(['Region'], ['Sales']), { height: 320, width: 460, x: 320, y: 0 }),
    visual('by_category', 'Overview', 'column', 'Sales by category', { x_axis: 'field:Category', y_axis: 'measure:Sales' }, queryFor(['Category'], ['Sales']), { height: 320, width: 480, x: 800, y: 0 }),
    visual('sales_map', 'Overview', 'map', 'Sales by state', { location: 'field:State', value: 'measure:Sales' }, queryFor(['State'], ['Sales']), { height: 400, width: 780, x: 0, y: 340 }),
    visual('by_month', 'Overview', 'line', 'Monthly sales', { x_axis: 'field:Month', y_axis: 'measure:Sales' }, queryFor(['Month'], ['Sales']), { height: 400, width: 480, x: 800, y: 340 }),
    visual('total_profit', 'Detail', 'card', 'Total profit', { value: 'measure:Profit' }, queryFor([], ['Profit']), { height: 140, width: 300, x: 0, y: 0 }),
    visual('by_segment', 'Detail', 'column', 'Profit by segment', { x_axis: 'field:Segment', y_axis: 'measure:Profit' }, queryFor(['Segment'], ['Profit']), { height: 320, width: 460, x: 320, y: 0 }),
    visual('category_profit', 'Detail', 'column', 'Profit by category', { x_axis: 'field:Category', y_axis: 'measure:Profit' }, queryFor(['Category'], ['Profit']), { height: 320, width: 480, x: 800, y: 0 }),
    visual('monthly_profit', 'Trends', 'line', 'Monthly profit', { x_axis: 'field:Month', y_axis: 'measure:Profit' }, queryFor(['Month'], ['Profit']), { height: 400, width: 780, x: 0, y: 0 }),
    visual('region_profit', 'Trends', 'column', 'Profit by region', { x_axis: 'field:Region', y_axis: 'measure:Profit' }, queryFor(['Region'], ['Profit']), { height: 400, width: 480, x: 800, y: 0 }),
  ];
  const interactions = ['total_sales', 'by_category', 'sales_map', 'by_month'].map((target) => ({
    kind: 'filter', name: `regions-to-${target}`, source: 'regions', target,
  }));
  return { interactions, metadata: { source: { artifact_name: 'synthetic-viewer-p95' } }, schema_version: planSchemaVersion, visuals };
}

function matchesFilter(row, filter) {
  const name = filter?.expression?.name;
  if (filter?.expression?.kind !== 'field_ref' || !DIMENSIONS.has(name) || !Array.isArray(filter.values)) {
    throw new Error('unsupported filter');
  }
  if (filter.op === 'eq' || filter.op === 'in') {return filter.values.includes(row[name]);}
  if (filter.op === 'ne' || filter.op === 'not_in') {return !filter.values.includes(row[name]);}
  throw new Error('unsupported filter');
}

function evaluateQuery(query, rows) {
  const groupBy = Array.isArray(query?.group_by) ? query.group_by : null;
  const measures = Array.isArray(query?.measures) ? query.measures : null;
  if (query?.from_datasource !== 'synthetic' || !groupBy || !measures
    || !groupBy.every((field) => DIMENSIONS.has(field)) || measures.length === 0 || !measures.every((field) => MEASURES.has(field))) {
    throw new Error('unsupported query');
  }
  const filters = Array.isArray(query.filters) ? query.filters : [];
  const groups = new Map();
  for (const row of rows) {
    if (!filters.every((filter) => matchesFilter(row, filter))) {continue;}
    const key = groupBy.map((field) => row[field]).join('\u0000');
    let group = groups.get(key);
    if (!group) {
      group = Object.fromEntries([...groupBy.map((field) => [field, row[field]]), ...measures.map((field) => [field, 0])]);
      groups.set(key, group);
    }
    for (const field of measures) {group[field] += row[field];}
  }
  if (groupBy.length === 0 && groups.size === 0) {return [Object.fromEntries(measures.map((field) => [field, 0]))];}
  return [...groups.values()].sort((left, right) => groupBy.map((field) => String(left[field]).localeCompare(String(right[field]))).find(Boolean) ?? 0);
}

function resultsFromRows(visual, rows) {
  const scalar = visual.kind === 'card';
  return Object.fromEntries(Object.values(visual.data_roles).map((reference) => {
    const name = reference.slice(reference.indexOf(':') + 1);
    return [reference, scalar ? (rows[0]?.[name] ?? null) : rows.map((row) => row[name] ?? null)];
  }));
}

async function schemaVersions() {
  const source = await readFile(resolve(appRoot, 'src/runtime/types.ts'), 'utf8');
  const read = (name) => {
    const match = new RegExp(`export const ${name} = '([^']+)'`).exec(source);
    if (!match) {throw new Error(`Could not read ${name} from src/runtime/types.ts`);}
    return match[1];
  };
  return { plan: read('RENDER_PLAN_SCHEMA_VERSION'), results: read('RUNTIME_RESULTS_SCHEMA_VERSION') };
}

async function readBody(request) {
  const chunks = [];
  let size = 0;
  for await (const chunk of request) {
    size += chunk.byteLength;
    if (size > MAX_BODY_BYTES) {throw new Error('request body too large');}
    chunks.push(chunk);
  }
  return Buffer.concat(chunks).toString('utf8');
}

function startServer(payload, rows, stats) {
  const payloadBody = JSON.stringify(payload);
  const send = (response, status, body, contentType = 'application/json; charset=utf-8') => {
    response.writeHead(status, { 'Cache-Control': 'no-store', 'Content-Type': contentType });
    response.end(body);
  };
  const server = createServer(async (request, response) => {
    try {
      const url = new URL(request.url ?? '/', 'http://127.0.0.1');
      if (url.pathname === RUNTIME_PATH && request.method === 'GET') {
        send(response, 200, payloadBody);
        return;
      }
      if (url.pathname === QUERIES_PATH && request.method === 'POST') {
        const { queries } = JSON.parse(await readBody(request));
        if (!Array.isArray(queries) || queries.length === 0 || queries.length > MAX_QUERIES) {
          send(response, 400, JSON.stringify({ error: 'INVALID_QUERY_BATCH' }));
          return;
        }
        stats.queryBatches += 1;
        stats.queries += queries.length;
        send(response, 200, JSON.stringify({ results: queries.map((query) => {
          try {
            return { dataset: { rows: evaluateQuery(query, rows) }, status: 200 };
          } catch {
            stats.rejectedQueries += 1;
            return { error: 'UNSUPPORTED_QUERY', status: 400 };
          }
        }) }));
        return;
      }
      if (url.pathname === '/favicon.ico') {
        response.writeHead(204, { 'Cache-Control': 'no-store' });
        response.end();
        return;
      }
      if (request.method !== 'GET' && request.method !== 'HEAD') {
        send(response, 405, JSON.stringify({ error: 'METHOD_NOT_ALLOWED' }));
        return;
      }
      const relative = decodeURIComponent(url.pathname === '/' ? '/index.html' : url.pathname);
      const file = resolve(studioRoot, `.${relative}`);
      if (!file.startsWith(`${studioRoot}${sep}`)) {
        send(response, 403, JSON.stringify({ error: 'FORBIDDEN' }));
        return;
      }
      const body = await readFile(file).catch(() => null);
      if (!body) {
        stats.notFound.push(url.pathname);
        send(response, 404, JSON.stringify({ error: 'NOT_FOUND' }));
        return;
      }
      send(response, 200, body, CONTENT_TYPES[extname(file)] ?? 'application/octet-stream');
    } catch (error) {
      stats.serverErrors.push(error instanceof Error ? error.message : String(error));
      if (!response.headersSent) {send(response, 400, JSON.stringify({ error: 'BAD_REQUEST' }));}
    }
  });
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve(server));
  });
}

async function findBrowser(explicit) {
  for (const candidate of explicit ? [explicit] : BROWSER_CANDIDATES) {
    if (await access(candidate).then(() => true).catch(() => false)) {return candidate;}
  }
  throw new Error(`No Chrome or Edge executable found. Pass --browser <path> or set CHROME_PATH. Checked: ${(explicit ? [explicit] : BROWSER_CANDIDATES).join(', ')}`);
}

function percentile(sorted, fraction) {
  return sorted.length ? sorted[Math.max(0, Math.ceil(sorted.length * fraction) - 1)] : null;
}

function summarize(name, samples, warmup, budgetP95Ms, target) {
  const measured = samples.slice(warmup);
  const ready = measured.filter((sample) => sample.status === 'ready' && sample.trusted && sample.startClock === 'event.timeStamp');
  const latencies = ready.map((sample) => Number(sample.dataReadyPaintOpportunityMs.toFixed(2)));
  const sorted = [...latencies].sort((left, right) => left - right);
  const p95 = percentile(sorted, 0.95);
  const statuses = {};
  for (const sample of measured) {statuses[sample.status] = (statuses[sample.status] ?? 0) + 1;}
  return {
    interaction: name,
    target,
    measured_iterations: measured.length,
    valid_samples: latencies.length,
    p50_ms: percentile(sorted, 0.5),
    p95_ms: p95,
    max_ms: sorted.at(-1) ?? null,
    passed: latencies.length > 0 && latencies.length === measured.length && p95 !== null && p95 <= budgetP95Ms,
    statuses,
    samples_ms: latencies,
  };
}

const installProbe = async ({ probeSource }) => {
  const moduleUrl = URL.createObjectURL(new Blob([probeSource], { type: 'text/javascript' }));
  const { observeInteractions } = await import(moduleUrl);
  URL.revokeObjectURL(moduleUrl);
  const settled = () => document.querySelector('.dv-report-status')?.getAttribute('aria-busy') === 'false'
    && !document.querySelector('.dv-canvas [aria-busy="true"]');
  const expected = () => window.__dvExpected ?? {};
  const salesPainted = () => Boolean(document.querySelector(`section.dv-card[aria-label="Total sales: ${expected().sales}"]`));
  const pageShown = () => [...document.querySelectorAll('.dv-page-nav button[aria-current="page"]')].some((button) => button.textContent === expected().page);
  const zoomShown = () => document.querySelector('.dataviz-map-zoom-value')?.textContent === expected().zoom;
  window.__dvProbe = observeInteractions({
    workload: expected().workload,
    flows: [
      { name: 'filter_click', event: 'click', selector: '[role="button"][aria-label^="Select "]', acknowledged: salesPainted, dataReady: () => salesPainted() && settled() },
      { name: 'page_switch', event: 'click', selector: '.dv-page-nav button', acknowledged: pageShown,
        dataReady: () => pageShown() && Boolean(document.querySelector(`section.dv-card[aria-label^="${expected().card}: "], .dv-canvas svg .dv-bar`)) && settled() },
      { name: 'zoom_step', event: 'click', selector: '.dataviz-map-zoom-btn', acknowledged: zoomShown,
        dataReady: () => zoomShown() && document.querySelector('.dataviz-map-canvas svg')?.getAttribute('viewBox') !== expected().viewBox && settled() },
    ],
  });
};

async function measureFlows(page, options, rows) {
  const sumWhere = (region) => rows.reduce((total, row) => total + (region === null || row.Region === region ? row.Sales : 0), 0).toLocaleString('en-US');
  const salesByRegion = new Map(REGIONS.map((region) => [region, sumWhere(region)]));
  const filterRegions = REGIONS.filter((region) => salesByRegion.get(region) !== sumWhere(null));
  if (new Set(filterRegions.map((region) => salesByRegion.get(region))).size < 2) {
    throw new Error('Synthetic dataset needs two regions with distinct totals to observe filter_click');
  }
  const [first, second] = filterRegions;
  const total = options.warmup + options.iterations;
  const run = async (flow, expected, act) => {
    const before = await page.evaluate(({ flow, expected }) => {
      window.__dvExpected = { ...window.__dvExpected, ...expected };
      return window.__dvProbe.report().flows.find((candidate) => candidate.name === flow).samples.length;
    }, { expected, flow });
    await act();
    await page.waitForFunction(({ before, flow }) => window.__dvProbe.report().flows.find((candidate) => candidate.name === flow).samples.length > before,
      { before, flow }, { polling: 100, timeout: 15_000 });
    await page.evaluate(() => new Promise((resolve) => { requestAnimationFrame(() => { requestAnimationFrame(() => resolve()); }); }));
  };
  for (let index = 0; index < total; index++) {
    const region = index % 2 === 0 ? first : second;
    await run('filter_click', { sales: salesByRegion.get(region) }, () => page.locator(`[role="button"][aria-label="Select ${region}"]`).first().click());
  }
  for (let index = 0; index < total; index++) {
    const zoomIn = index % 2 === 0;
    const viewBox = await page.locator('.dataviz-map-canvas svg').first().getAttribute('viewBox');
    await run('zoom_step', { viewBox, zoom: zoomIn ? '1.5×' : '1.0×' }, () => page.getByRole('button', { exact: true, name: zoomIn ? 'Acercar mapa' : 'Alejar mapa' }).click());
  }
  const pages = [['Detail', 'Total profit'], ['Trends', ''], ['Overview', 'Total sales']];
  for (let index = 0; index < total; index++) {
    const [name, card] = pages[index % pages.length];
    await run('page_switch', { card, page: name }, () => page.locator('.dv-page-nav button', { hasText: name }).first().click());
  }
  return page.evaluate(() => {
    const report = window.__dvProbe.report();
    window.__dvProbe.stop();
    return report;
  });
}

async function main() {
  const options = parseOptions(process.argv.slice(2));
  if (options.help) {
    console.info(USAGE);
    return;
  }
  const manifest = JSON.parse(await readFile(resolve(studioRoot, '.vite/manifest.json'), 'utf8').catch(() => {
    throw new Error(`Missing ${resolve(studioRoot, '.vite/manifest.json')}: run "npm run build" first`);
  }));
  const executablePath = await findBrowser(options.browser);
  const versions = await schemaVersions();
  const rows = syntheticRows(options.rows);
  const plan = syntheticPlan(versions.plan);
  const payload = {
    plan,
    results: {
      schema_version: versions.results,
      visuals: Object.fromEntries(plan.visuals.map((visual) => [visual.name, resultsFromRows(visual, evaluateQuery(visual.query, rows))])),
    },
  };
  const probeSource = await readFile(resolve(appRoot, 'scripts/performance/browser.mjs'), 'utf8');
  const stats = { notFound: [], queries: 0, queryBatches: 0, rejectedQueries: 0, serverErrors: [] };
  const pageErrors = [];
  let server;
  let browser;
  try {
    server = await startServer(payload, rows, stats);
    const origin = `http://127.0.0.1:${server.address().port}`;
    browser = await chromium.launch({
      args: ['--disable-background-timer-throttling', '--disable-backgrounding-occluded-windows', '--disable-renderer-backgrounding'],
      executablePath,
      headless: true,
    });
    const page = await browser.newPage({ deviceScaleFactor: 1, reducedMotion: 'reduce', viewport: { height: 1000, width: 1440 } });
    page.on('pageerror', (error) => pageErrors.push(error.message));
    page.on('console', (message) => { if (message.type() === 'error') {pageErrors.push(message.text());} });
    await page.goto(`${origin}/?mode=viewer&endpoint=${encodeURIComponent(RUNTIME_PATH)}`, { waitUntil: 'load' });
    await page.waitForFunction(() => document.querySelector('.dv-report-status')?.getAttribute('aria-busy') === 'false'
      && !document.querySelector('.dv-canvas [aria-busy="true"]')
      && Boolean(document.querySelector('.dataviz-map-canvas svg[viewBox]'))
      && Boolean(document.querySelector('[role="button"][aria-label="Select North"]')), undefined, { polling: 100, timeout: 30_000 });
    const workload = {
      rows: options.rows, pages: 3, visuals: plan.visuals.length, filter_targets: plan.interactions.length,
      execution: 'built dist/studio viewer route; live POST queries aggregated over synthetic rows on loopback HTTP',
    };
    await page.evaluate((workload) => { window.__dvExpected = { workload }; }, workload);
    await page.evaluate(installProbe, { probeSource });
    const probe = await measureFlows(page, options, rows);
    const environment = await page.evaluate(() => ({
      devicePixelRatio, hardwareConcurrency: navigator.hardwareConcurrency, userAgent: navigator.userAgent, viewport: [innerWidth, innerHeight],
    }));
    const targets = {
      filter_click: 'click on a region column; cross-filters 4 visuals through POST queries',
      page_switch: 'click on a report page tab (Detail, Trends, Overview)',
      zoom_step: 'click on the map canvas zoom-in / zoom-out step (the viewer canvas has no dashboard-level zoom)',
    };
    const interactions = probe.flows.map((flow) => summarize(flow.name, flow.samples, options.warmup, options.budgetP95Ms, targets[flow.name]));
    const clean = pageErrors.length === 0 && stats.serverErrors.length === 0 && stats.rejectedQueries === 0 && stats.notFound.length === 0;
    const report = {
      schema_version: '1.0',
      timestamp: new Date().toISOString(),
      measurement: 'Real headless browser, trusted CDP input; latency = event.timeStamp to the second requestAnimationFrame after the expected DOM state (double-rAF paint opportunity), via scripts/performance/browser.mjs',
      bundle: { root: 'dist/studio', entry: manifest['index.html'].file, index_sha256: createHash('sha256').update(await readFile(resolve(studioRoot, 'index.html'))).digest('hex') },
      browser: { executable: executablePath, version: browser.version(), headless: true, ...environment },
      hardware: { arch: arch(), cpu: cpus()[0]?.model.trim() ?? 'unknown', logical_cpus: cpus().length, memory_gib: Number((totalmem() / 1024 ** 3).toFixed(1)), node: process.version, os: `${platform()} ${release()}` },
      workload,
      rows: options.rows,
      warmup: options.warmup,
      iterations: options.iterations,
      budget_p95_ms: options.budgetP95Ms,
      interactions,
      event_timing_supported: probe.eventTimingSupported,
      server: { query_batches: stats.queryBatches, queries: stats.queries, rejected_queries: stats.rejectedQueries, not_found: stats.notFound, errors: stats.serverErrors },
      page_errors: pageErrors,
      passed: clean && interactions.length === 3 && interactions.every((interaction) => interaction.passed),
    };
    const text = JSON.stringify(report, null, 2);
    if (options.output) {
      const outputPath = resolve(process.cwd(), options.output);
      await mkdir(dirname(outputPath), { recursive: true });
      await writeFile(outputPath, `${text}\n`);
    }
    if (options.json) {console.info(text);}
    else {
      console.info(`DataVIZ viewer input -> paint (${options.rows} rows, ${options.warmup} warmup, ${options.iterations} measured, budget p95 <= ${options.budgetP95Ms} ms)`);
      for (const item of interactions) {
        console.info(`${item.interaction}: p50 ${item.p50_ms} ms, p95 ${item.p95_ms} ms, max ${item.max_ms} ms, ${item.valid_samples}/${item.measured_iterations} valid, ${item.passed ? 'passed' : 'FAILED'}`);
      }
      if (!clean) {console.error(`Run not clean: ${JSON.stringify({ page_errors: pageErrors, server: report.server })}`);}
    }
    if (!report.passed) {process.exitCode = 1;}
  } finally {
    await browser?.close().catch(() => null);
    if (server) {
      server.closeAllConnections();
      await new Promise((resolve) => { server.close(() => resolve()); });
    }
  }
}

main().catch((error) => {
  console.error(`measure-viewer-p95 failed: ${error instanceof Error ? error.message : String(error)}`);
  console.error(USAGE);
  process.exitCode = 1;
});

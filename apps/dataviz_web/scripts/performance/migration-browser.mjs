import { createHash } from 'node:crypto';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { cpus, platform, release } from 'node:os';
import { resolve } from 'node:path';
import { chromium } from 'playwright-core';
import { createServer } from 'vite';

const output = resolve(process.env.PERFORMANCE_OUTPUT_DIR ?? '../../.cache/test_runs/saas-20261111/migration-browser');
const targetRoot = resolve(process.env.MIGRATION_TARGET_ROOT ?? '.');
const probeSource = await readFile(new URL('browser.mjs', import.meta.url), 'utf8');
const server = await createServer({ root: targetRoot, configFile: resolve(targetRoot, 'vite.config.ts'), server: { host: '127.0.0.1', port: 3104, strictPort: true } });
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.CHROME_PATH ?? 'C:/Program Files/Google/Chrome/Application/chrome.exe',
    headless: true,
  });
  const page = await browser.newPage({ viewport: { width: 1440, height: 1000 }, reducedMotion: 'reduce' });
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  await page.goto('http://127.0.0.1:3104/migration?lang=en', { waitUntil: 'networkidle' });
  try {
    await page.getByLabel('Region', { exact: true }).waitFor({ timeout: 10000 });
  } catch (error) {
    console.error(JSON.stringify({ errors, body: (await page.locator('body').textContent() ?? '').slice(0, 4000) }));
    throw error;
  }
  const reports = [];
  const screenshots = [];
  await mkdir(output, { recursive: true });
  for (const origin of ['power_bi', 'tableau']) {
    if (origin === 'tableau') { await page.getByRole('button', { name: 'Tableau', exact: true }).click(); }
    const activeButtonContrast = await page.locator('.migration-source-switch button[aria-pressed="true"]').evaluate((button) => {
      const style = getComputedStyle(button);
      const luminance = (color) => {
        const channels = color.match(/[\d.]+/g)?.slice(0, 3).map(Number);
        if (!channels || channels.length !== 3) { throw new Error('Opaque RGB colors required'); }
        const linear = channels.map((channel) => channel / 255 <= 0.04045 ? channel / 255 / 12.92 : ((channel / 255 + 0.055) / 1.055) ** 2.4);
        return linear[0] * 0.2126 + linear[1] * 0.7152 + linear[2] * 0.0722;
      };
      const foreground = luminance(style.color);
      const background = luminance(style.backgroundColor);
      return (Math.max(foreground, background) + 0.05) / (Math.min(foreground, background) + 0.05);
    });
    if (activeButtonContrast < 4.5) { throw new Error(`Selected ${origin} button has insufficient contrast`); }
    await page.evaluate(async ({ probeSource, origin }) => {
      const moduleUrl = URL.createObjectURL(new Blob([probeSource], { type: 'text/javascript' }));
      const { observeInteractions } = await import(moduleUrl);
      URL.revokeObjectURL(moduleUrl);
      window.migrationExpected = { region: 'North', page: '', total: '790' };
      const acknowledged = () => document.querySelector('#migration-region').value === window.migrationExpected.region
        && document.querySelector('#migration-page').value === window.migrationExpected.page;
      const dataReady = () => acknowledged()
        && document.querySelector('.migration-source-total dd')?.textContent === window.migrationExpected.total
        && [...document.querySelectorAll('.migration-destination .dv-card-value')].some((node) => node.textContent === window.migrationExpected.total);
      window.migrationProbe = observeInteractions({
        workload: { source: origin, rows: 12, pages: 2, visuals: 4, filters: 5, execution: 'precomputed generated query snapshots; local Vite' },
        flows: [
          { name: 'region-result', event: 'change', selector: '#migration-region', acknowledged, dataReady },
          { name: 'page-result', event: 'change', selector: '#migration-page', acknowledged, dataReady },
        ],
      });
    }, { probeSource, origin });
    const pages = await page.locator('#migration-page option').evaluateAll((options) => options.map((node) => ({ id: node.value, name: node.textContent })));
    const overview = pages.find((item) => item.name === 'Overview');
    const operations = pages.find((item) => item.name === 'Operations');
    if (!overview || !operations) { throw new Error('Imported report must expose both pages'); }
    const pressAndMeasure = async (name, expected, selector, key) => {
      const before = await page.evaluate(({ name, expected }) => {
        window.migrationExpected = expected;
        return window.migrationProbe.report().flows.find((flow) => flow.name === name).samples.length;
      }, { name, expected });
      await page.locator(selector).focus();
      await page.keyboard.press(key);
      await page.waitForFunction(({ name, before }) => window.migrationProbe.report().flows.find((flow) => flow.name === name).samples.length > before,
        { name, before }, { timeout: 12000 });
    };
    for (let index = 0; index < 35; index++) {
      const north = index % 2 === 0;
      await pressAndMeasure('region-result', { region: north ? 'North' : 'South', page: overview.id, total: north ? '790' : '1,010' },
        '#migration-region', index === 0 || !north ? 'ArrowDown' : 'ArrowUp');
    }
    for (let index = 0; index < 35; index++) {
      const profit = index % 2 === 0;
      await pressAndMeasure('page-result', { region: 'North', page: profit ? operations.id : overview.id, total: profit ? '376' : '790' },
        '#migration-page', profit ? 'ArrowDown' : 'ArrowUp');
    }
    const report = await page.evaluate(() => {
      const report = window.migrationProbe.report();
      window.migrationProbe.stop();
      return report;
    });
    reports.push({ ...report, activeButtonContrast });
    const screenshot = `${origin}-desktop.png`;
    await page.screenshot({ path: resolve(output, screenshot), fullPage: true });
    screenshots.push(screenshot);
  }
  await page.setViewportSize({ width: 390, height: 844 });
  await page.evaluate(() => new Promise((resolve) => { requestAnimationFrame(() => { requestAnimationFrame(() => resolve()); }); }));
  const mobileOverflow = await page.evaluate(() => document.documentElement.scrollWidth > innerWidth);
  await page.screenshot({ path: resolve(output, 'mobile.png'), fullPage: true });
  screenshots.push('mobile.png');
  const sources = {};
  for (const source of ['public/migration-showcase.json', 'src/demos/migration/MigrationEntry.tsx', 'src/demos/migration/MigrationShowcase.tsx', 'src/demos/migration/artifact.ts', 'src/runtime/ZoomableViewport.tsx', 'package-lock.json']) {
    sources[source] = createHash('sha256').update(await readFile(resolve(targetRoot, source))).digest('hex');
  }
  sources['driver/browser.mjs'] = createHash('sha256').update(probeSource).digest('hex');
  sources['driver/migration-browser.mjs'] = createHash('sha256').update(await readFile(new URL('migration-browser.mjs', import.meta.url))).digest('hex');
  const path = resolve(output, 'report.json');
  await writeFile(path, `${JSON.stringify({ schemaVersion: '2.0', timestamp: new Date().toISOString(), reports, browser: await browser.version(), headless: true,
    machine: { node: process.version, os: `${platform()} ${release()}`, cpu: cpus()[0]?.model, logicalCpus: cpus().length },
    sources, errors, mobileOverflow, screenshots,
    scope: 'Local generated-snapshot replay only; not live query, hosted latency, physical paint or source visual fidelity.' }, null, 2)}\n`);
  console.info(JSON.stringify({ report: path, sources: reports.map((report) => ({ origin: report.workload.source, flows: report.flows.map(({ name, accepted, ackP95Ms, dataReadyP95Ms, measuredRepeats }) => ({ name, accepted, ackP95Ms, dataReadyP95Ms, measuredRepeats })) })), errors, mobileOverflow }));
  if (errors.length || mobileOverflow || reports.some((report) => report.flows.some((flow) => !flow.accepted))) { process.exitCode = 1; }
} finally {
  await browser?.close();
  await server.close();
}

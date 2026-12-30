import { spawn } from 'node:child_process';
import { readFile, writeFile, mkdir } from 'node:fs/promises';
import path from 'node:path';
import assert from 'node:assert/strict';
import { setTimeout as wait } from 'node:timers/promises';

const root = path.resolve('.cache/test_runs/oi_20261008/browser');
const profile = path.join(root, 'profile-cdp');
await mkdir(profile, { recursive: true });
const chrome = spawn('C:/Program Files/Google/Chrome/Application/chrome.exe', [
  '--headless=new', '--disable-gpu', '--no-first-run', '--no-default-browser-check',
  '--disable-background-networking', '--disable-component-update', '--disable-sync',
  '--remote-debugging-port=0', `--user-data-dir=${profile}`, 'about:blank',
], { stdio: 'ignore' });
let socket;
try {
  let port;
  for (let i = 0; i < 100; i++) {
    try { port = Number((await readFile(path.join(profile, 'DevToolsActivePort'), 'utf8')).split('\n')[0]); break; }
    catch { await wait(100); }
  }
  assert.ok(port, 'Chrome no expuso su puerto de depuración aislado');
  const target = await (await fetch(`http://127.0.0.1:${port}/json/new?about:blank`, { method: 'PUT' })).json();
  socket = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => { socket.onopen = resolve; socket.onerror = reject; });
  let id = 0;
  const pending = new Map();
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    const callback = pending.get(message.id);
    if (!callback) return;
    pending.delete(message.id);
    message.error ? callback.reject(new Error(message.error.message)) : callback.resolve(message.result);
  };
  const call = (method, params = {}) => new Promise((resolve, reject) => {
    const requestId = ++id;
    pending.set(requestId, { resolve, reject });
    socket.send(JSON.stringify({ id: requestId, method, params }));
  });
  const evaluate = async (expression) => {
    const result = await call('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    assert.ok(!result.exceptionDetails, JSON.stringify(result.exceptionDetails));
    return result.result.value;
  };
  await call('Page.enable');
  const results = [];
  for (const [name, width, height] of [['desktop', 1440, 1000], ['mobile', 390, 844]]) {
    await call('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: name === 'mobile' });
    await call('Page.navigate', { url: 'http://127.0.0.1:5298/?mode=analysis' });
    const ready = await evaluate(`new Promise((resolve) => {
      let rounds = 0;
      const timer = setInterval(() => {
        if (document.querySelector('.dv-analysis-shell')) { clearInterval(timer); resolve(true); }
        else if (++rounds === 100) { clearInterval(timer); resolve(false); }
      }, 100);
    })`);
    assert.ok(ready, 'La interfaz no cargó');
    const observed = await evaluate(`({
      viewport: innerWidth, width: document.documentElement.scrollWidth,
      heading: document.querySelector('h1').textContent,
      status: document.querySelector('[role=status]').textContent,
      disabled: [...document.querySelectorAll('form button')].every(button => button.disabled)
    })`);
    assert.equal(observed.viewport, width);
    assert.ok(observed.width <= width, 'Desbordamiento horizontal');
    assert.equal(observed.heading, 'Análisis');
    assert.ok(observed.status.includes('Conexión requerida'));
    assert.equal(observed.disabled, true);
    const screenshot = await call('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
    await writeFile(path.join(root, `${name}-verified.png`), Buffer.from(screenshot.data, 'base64'));
    const retained = await evaluate(`(() => {
      const textarea = document.querySelector('textarea');
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set;
      setter.call(textarea, '¿Cuánto vendimos?');
      textarea.dispatchEvent(new Event('input', { bubbles: true }));
      document.querySelector('.dv-analysis-collapse').click();
      return new Promise(resolve => setTimeout(() => {
        const collapsed = document.querySelector('#dv-analysis-controls').hidden;
        document.querySelector('.dv-analysis-collapse').click();
        setTimeout(() => resolve({ collapsed, value: document.querySelector('textarea').value,
          expanded: !document.querySelector('#dv-analysis-controls').hidden }), 50);
      }, 50));
    })()`);
    assert.equal(retained.collapsed, true);
    assert.equal(retained.expanded, true);
    assert.equal(retained.value, '¿Cuánto vendimos?');
    results.push({ name, width, height, ...observed, ...retained });
  }
  await writeFile(path.join(root, 'result.json'), JSON.stringify({ timestamp: new Date().toISOString(), results }, null, 2));
  console.log(JSON.stringify(results));
  await call('Browser.close');
} finally {
  socket?.close();
  chrome.kill();
}

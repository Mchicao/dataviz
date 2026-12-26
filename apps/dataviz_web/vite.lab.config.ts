import { execFileSync } from 'node:child_process';
import { defineConfig, mergeConfig } from 'vite';
import type { Plugin } from 'vite';
import base from './vite.config';

interface LabReport {
  name: string;
  project: string;
  status: string;
  version: string;
}

interface Lab {
  reports: LabReport[];
  token: string;
}

function readLab(): Lab {
  const text = execFileSync('wsl.exe', ['-e', 'sh', '-c', 'cat ~/blood-work/compare/.cache/lab.json'], { encoding: 'utf8' });
  return JSON.parse(text) as Lab;
}

function escaped(text: string): string {
  return text.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('"', '&quot;');
}

function lab(): Plugin {
  return {
    configureServer(server) {
      server.middlewares.use('/lab', (_request, response) => {
        const rows = readLab().reports.map((report) => `<li>${escaped(report.name)}: ${escaped(report.status)} · <a href="/?mode=viewer&amp;version=${report.version}">viewer</a> · <a href="/?mode=author&amp;project=${report.project}">editor</a></li>`);
        response.setHeader('Content-Type', 'text/html; charset=utf-8');
        response.end(`<!doctype html><title>Lab</title><ol>${rows.join('')}</ol>`);
      });
    },
    name: 'dataviz-lab',
    transformIndexHtml() {
      const { token } = readLab();
      const access = { authToken: token };
      return [{
        children: `window.__DATAVIZ_CONFIG__=${JSON.stringify({ analysis: access, authoring: access, remote: access, viewer: access })}`,
        injectTo: 'head-prepend',
        tag: 'script',
      }];
    },
  };
}

export default defineConfig((environment) => mergeConfig(
  typeof base === 'function' ? base(environment) : base,
  { plugins: [lab()], server: { host: '127.0.0.1', port: 3000, strictPort: true } },
));

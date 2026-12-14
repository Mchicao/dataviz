import { useEffect, useState } from 'react';
import MigrationShowcase from './MigrationShowcase';
import { useDemoLang } from '../demoLang';

export default function MigrationEntry() {
  const [lang] = useDemoLang();
  const [loaded, setLoaded] = useState<{ artifact: unknown }>();
  useEffect(() => {
    const controller = new AbortController();
    let active = true;
    const timeout = setTimeout(() => controller.abort(), 10000);
    void fetch('/migration-showcase.json', {
      signal: controller.signal, credentials: 'omit', redirect: 'error',
    }).then(async (response) => {
      if (!response.ok) { throw new Error('Showcase unavailable'); }
      const artifact: unknown = await response.json();
      if (active) { setLoaded({ artifact }); }
    }).catch(() => {
      if (active) { setLoaded({ artifact: null }); }
    }).finally(() => clearTimeout(timeout));
    return () => { active = false; clearTimeout(timeout); controller.abort(); };
  }, []);
  return loaded ? <MigrationShowcase artifact={loaded.artifact} />
    : <p role="status">{lang === 'es' ? 'Cargando la migración sintética…' : 'Loading the synthetic migration…'}</p>;
}

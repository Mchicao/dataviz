import { useEffect, useState } from 'react';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';

export function fileSize(bytes: number, locale: ConnectionsLocale): string {
  const [value, unit] = bytes < 1024 * 1024 ? [bytes / 1024, 'KB']
    : bytes < 1024 * 1024 * 1024 ? [bytes / 1024 / 1024, 'MB']
    : [bytes / 1024 / 1024 / 1024, 'GB'];
  return `${Math.max(value, 0.1).toLocaleString(locale, { maximumFractionDigits: 1 })} ${unit}`;
}

export function Elapsed({ locale }: { locale: ConnectionsLocale }) {
  const [seconds, setSeconds] = useState(0);
  useEffect(() => {
    const started = Date.now();
    const timer = setInterval(() => setSeconds(Math.floor((Date.now() - started) / 1000)), 1000);
    return () => clearInterval(timer);
  }, []);
  return <p className="dv-import-elapsed">{connectionCopy(locale).upload.elapsed(`${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`)}</p>;
}

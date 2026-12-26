import { useEffect, useLayoutEffect, useMemo, useState } from 'react';

import type { MotionSpec } from './client';

function clock(seconds: number) {
  const tenths = Math.round(seconds * 10);
  return `${String(Math.floor(tenths / 600)).padStart(2, '0')}:${String(Math.floor(tenths / 10) % 60).padStart(2, '0')}.${tenths % 10}`;
}

interface Props {
  spec: MotionSpec;
  enabled: boolean;
  target: { index: number };
  onScene: (index: number) => void;
}

export function Rehearsal({ spec, enabled, target, onScene }: Props) {
  const { cues, total } = useMemo(() => {
    let seconds = 0;
    const cues = spec.scenes.map((scene) => {
      const start = seconds;
      const duration = scene.duration_seconds;
      seconds += duration >= 2 && duration <= 12 ? duration : 0;
      const words = `${scene.title} ${scene.annotation}`.match(/\S+/gu)?.length ?? 0;
      return { start, crowded: words > duration * 3 };
    });
    return { cues, total: seconds };
  }, [spec.scenes]);
  const [position, setPosition] = useState(0);
  const [playback, setPlayback] = useState<{ from: number; started: number } | null>(null);
  const active = cues.reduce((current, cue, index) => cue.start <= position ? index : current, 0);

  useLayoutEffect(() => {
    setPlayback(null);
    setPosition(cues[target.index]?.start ?? 0);
  }, [cues, target]);
  useLayoutEffect(() => {onScene(active);}, [active, onScene]);
  useEffect(() => {
    if (!enabled) {setPlayback(null); return;}
    if (!playback) {return;}
    const timer = window.setInterval(() => {
      const next = playback.from + (performance.now() - playback.started) / 1000;
      setPosition(Math.min(total, next));
      if (next >= total) {setPlayback(null);}
    }, 50);
    return () => window.clearInterval(timer);
  }, [enabled, playback, total]);

  function seek(seconds: number) {
    setPosition(seconds);
    setPlayback(null);
  }

  return <div className="dv-rehearsal" role="group" aria-label="Ensayo de escenas">
    <div className="dv-rehearsal-controls">
      <button type="button" className="dv-analysis-primary" disabled={!enabled} onClick={() => {
        if (playback) {setPlayback(null); return;}
        const from = position >= total ? 0 : position;
        setPosition(from);
        setPlayback({ from, started: performance.now() });
      }}>{playback ? 'Pausar' : 'Reproducir'}</button>
      <span>{clock(position)} / {clock(total)}</span>
      <small className={cues[active].crowded ? 'dv-rehearsal-warning' : undefined}>
        {cues[active].crowded ? 'Mucho texto · Acorta el texto o aumenta la duración.' : 'Lectura cómoda'}
      </small>
    </div>
    <input type="range" aria-label="Posición del ensayo" min={0} max={total} step="0.1" value={position}
      aria-valuetext={clock(position)} disabled={!enabled} onChange={(event) => seek(event.target.valueAsNumber)} />
    <div className="dv-rehearsal-cues">
      {spec.scenes.map((scene, index) => <button type="button" key={scene.scene_id}
        aria-current={index === active ? 'step' : undefined} onClick={() => seek(cues[index].start)}>
        <small>{index + 1} · {clock(cues[index].start)}</small>
        <span>{scene.title}</span>
      </button>)}
    </div>
  </div>;
}

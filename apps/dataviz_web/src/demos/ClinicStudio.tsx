import { useState } from 'react';
import AuthoringEntry from '../authoring/AuthoringEntry';
import { createClinicDemo, CLINIC_STORAGE_KEY, clinicStorageKey } from '../authoring/clinicDemo';
import type { ClinicLang } from './clinicData';
import { datasetFingerprint } from '../authoring/dataset';
import { loadDraft } from '../authoring/storage';
import { loadLocalDataset } from '../authoring/datasetStorage';
import { getHeadVersion } from '../authoring/versioning';
import { CHATBOT_MODELS, CHATBOT_THINKING } from '../authoring/agentSettings';
import { DemoNav } from './DemoNav';
import { useDemoLang, DEMO_TEXTS } from './demoLang';
import './demos.css';

export default function ClinicStudio() {
  const [lang] = useDemoLang();
  return <ClinicStudioSession key={lang} lang={lang} />;
}

function ClinicStudioSession({ lang }: { lang: ClinicLang }) {
  const [initial] = useState(() => {
    const seed = createClinicDemo(lang);
    const storageKey = clinicStorageKey(lang);
    try {
      const key = localStorage.getItem(storageKey) === null && lang === 'es' && localStorage.getItem(CLINIC_STORAGE_KEY) !== null ? CLINIC_STORAGE_KEY : storageKey;
      const draft = loadDraft(localStorage, key);
      const dataset = loadLocalDataset(localStorage, `${key}.dataset`);
      if (draft && draft.versions[0]?.dataset_fingerprint === seed.document.versions[0].dataset_fingerprint) {
        const fingerprint = getHeadVersion(draft).dataset_fingerprint;
        return { storageKey: key, document: draft, dataset: dataset && datasetFingerprint(dataset) === fingerprint
          ? dataset : fingerprint === seed.document.versions[0].dataset_fingerprint ? seed.dataset : null };
      }
    } catch {}
    return { ...seed, storageKey };
  });
  return (
    <div className="demo-studio">
      <AuthoringEntry initialDocument={initial.document} initialDataset={initial.dataset}
        headerNavigation={<DemoNav current="studio" embedded />} labels={DEMO_TEXTS[lang]}
        storageKey={initial.storageKey} defaultCollapsedPanes={['visual', 'filters', 'data']}
        assistantTitle={DEMO_TEXTS[lang].assistant} agentModels={CHATBOT_MODELS} agentThinkingLevels={CHATBOT_THINKING} />
    </div>
  );
}

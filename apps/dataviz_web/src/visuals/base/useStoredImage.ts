import { useContext, useEffect, useState } from 'react';
import { fetchDashboardImage } from '../../runtime/dashboardImage';
import { ImageClientContext } from './imageClient';

export function useStoredImage(sha256?: string, mime?: string): [string | null | undefined, () => void] {
  const { endpoint, authToken, baseUrl, fetchImpl } = useContext(ImageClientContext);
  const [source, setSource] = useState<string | null>();
  useEffect(() => {
    setSource(undefined);
    if (!sha256 || !mime) {return;}
    const controller = new AbortController();
    const { signal } = controller;
    let objectUrl: string | undefined;
    void fetchDashboardImage({
      endpoint, authToken, baseUrl, fetchImpl, signal,
    }, sha256, mime).then((blob) => {
      if (signal.aborted) {return;}
      objectUrl = URL.createObjectURL(blob);
      setSource(objectUrl);
    }).catch(() => {
      if (!signal.aborted) {setSource(null);}
    });
    return () => {
      controller.abort();
      if (objectUrl) {URL.revokeObjectURL(objectUrl);}
    };
  }, [authToken, baseUrl, endpoint, fetchImpl, mime, sha256]);
  return [source, () => setSource(null)];
}

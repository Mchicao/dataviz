import { tr } from '../uiText';

export type ServiceTask = 'save' | 'publish' | 'read';

export interface ServiceRefusal {
  readonly reason: string;
  readonly retry: boolean;
  readonly showsDetail: boolean;
}

const INVALID = new Set(['INVALID_AUTHORING_REQUEST', 'INVALID_AUTHORING_ROLLBACK', 'EMPTY_AUTHORING_REQUEST', 'INVALID_IDEMPOTENCY_KEY']);
const UNAVAILABLE = new Set(['AUTHORING_UNAVAILABLE', 'AUTHORING_READ_UNAVAILABLE', 'PUBLICATION_UNAVAILABLE']);

const refusal = (reason: string, retry = true, showsDetail = false): ServiceRefusal => ({ reason, retry, showsDetail });
const said = (es: string, en: string, retry = true, showsDetail = false): ServiceRefusal => refusal(tr(es, en), retry, showsDetail);

const BY_CODE: Readonly<Record<string, (() => ServiceRefusal) | undefined>> = {
  OIDC_TOKEN_INVALID: () => said('Tu sesión terminó. Inicia sesión de nuevo.', 'Your session ended. Sign in again.'),
  ACCESS_DENIED: () => said('No tienes permiso para hacer esto en el proyecto. Pide permiso a quien lo administra.', 'You do not have permission to do this in the project. Ask the project administrator for permission.'),
  SEMANTIC_RLS_FORBIDDEN: () => said('Este cambio necesita permiso para gestionar la seguridad de nivel de fila.', 'This change needs permission to manage row-level security.'),
  REQUEST_BODY_TOO_LARGE: () => said('El cambio es demasiado grande para guardar: el límite es 2 MiB. Guárdalo en partes más pequeñas.', 'The change is too large to save: the limit is 2 MiB. Save it in smaller parts.', false),
  QUOTA_EXCEEDED: () => said('Se hicieron demasiadas solicitudes en poco tiempo. Espera un minuto y reintenta.', 'Too many requests were made in a short time. Wait a minute and retry.'),
  PUBLICATION_CONFLICT: () => said('El servicio no aceptó la solicitud: esa versión ya se publicó o el proyecto cambió. Para volver a una versión publicada, usa una reversión.', 'The service refused the request: that version was already published or the project changed. To return to a published version, use a rollback.', false),
  RESOURCE_NOT_FOUND: () => said('Ese proyecto o versión ya no está disponible.', 'That project or version is no longer available.', false),
  AUTHORING_VERSION_INVALID: () => said('Esa versión no pasó la verificación y no se puede mostrar. Elige otra.', 'That version did not pass verification and cannot be shown. Choose another.', false),
};

export function serviceCodeOf(body: unknown): string {
  const code = body && typeof body === 'object' && 'error' in body ? body.error : undefined;
  return typeof code === 'string' && /^[A-Z][A-Z0-9_]{0,63}$/.test(code) ? code : '';
}

export function describeServiceRefusal(task: ServiceTask, status: number, code: string): ServiceRefusal {
  const known = BY_CODE[code] ?? (status === 401 ? BY_CODE.OIDC_TOKEN_INVALID : status === 403 ? BY_CODE.ACCESS_DENIED : undefined);
  if (known) { return known(); }
  const subject = task === 'save' ? tr('el cambio', 'the change')
    : task === 'publish' ? tr('la solicitud de publicación', 'the publication request') : tr('la lectura del historial', 'the history read');
  if (INVALID.has(code)) { return refusal(tr(`El servicio rechazó ${subject} por no ser válido; reintentar no servirá.`, `The service rejected ${subject} as invalid, so retrying will not help.`), false, true); }
  if (UNAVAILABLE.has(code) || status === 408 || status === 429 || status >= 500) {
    return refusal(tr(`El servicio no pudo completar ${subject}. Reintenta en unos minutos.`, `The service could not complete ${subject}. Retry in a few minutes.`));
  }
  return refusal(tr(`El servicio rechazó ${subject}.`, `The service rejected ${subject}.`), true, true);
}

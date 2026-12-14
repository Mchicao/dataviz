import type { AuthErrorCode, SignedOutReason } from './controller';

export type AuthLocale = 'en' | 'es';

interface AuthCopy {
  heading: string;
  signIn: string;
  signOut: string;
  redirecting: string;
  completing: string;
  retry: string;
  home: string;
  localDemo: string;
  unconfigured: string;
  disabled: string;
  invalidConfig: string;
  signedOut: Record<SignedOutReason, string>;
  errors: Record<AuthErrorCode, string>;
}

const en: AuthCopy = {
  heading: 'Sign in to DataVIZ',
  signIn: 'Sign in',
  signOut: 'Sign out',
  redirecting: 'Opening the sign-in page…',
  completing: 'Finishing sign-in…',
  retry: 'Start sign-in again',
  home: 'Back to home',
  localDemo: 'Local demo mode. No account is used and nothing is shared.',
  unconfigured: 'Sign-in is not configured for this environment.',
  disabled: 'Sign-in is turned off for this environment.',
  invalidConfig: 'Sign-in is unavailable because its configuration is invalid. Contact your administrator.',
  signedOut: {
    initial: 'Sign in to open your workspaces.',
    user: 'You signed out.',
    expired: 'Your session expired. Sign in again to continue.',
    rejected: 'The server did not accept your session. Sign in again to continue.',
  },
  errors: {
    cancelled: 'Sign-in was cancelled.',
    state_mismatch: 'This sign-in link is no longer valid. It may have been used already or opened in another tab.',
    nonce_mismatch: 'The sign-in response could not be matched to this request.',
    issuer_mismatch: 'The sign-in response came from an unexpected provider.',
    audience_mismatch: 'The sign-in response was issued for a different application.',
    token_expired: 'The sign-in response has expired.',
    invalid_token_response: 'The sign-in provider returned an incomplete response.',
    invalid_callback: 'This page is not a valid sign-in response.',
    provider_metadata_invalid: 'The sign-in provider configuration does not match this application.',
    provider_error: 'The sign-in provider returned an error.',
    timeout: 'The sign-in provider did not respond in time.',
    network: 'Could not reach the sign-in provider. Check your connection.',
    unavailable: 'Sign-in is temporarily unavailable.',
  },
};

const es: AuthCopy = {
  heading: 'Inicia sesión en DataVIZ',
  signIn: 'Iniciar sesión',
  signOut: 'Cerrar sesión',
  redirecting: 'Abriendo la página de inicio de sesión…',
  completing: 'Completando el inicio de sesión…',
  retry: 'Iniciar sesión de nuevo',
  home: 'Volver al inicio',
  localDemo: 'Modo de demostración local. No se usa ninguna cuenta ni se comparte nada.',
  unconfigured: 'El inicio de sesión no está configurado en este entorno.',
  disabled: 'El inicio de sesión está desactivado en este entorno.',
  invalidConfig: 'El inicio de sesión no está disponible porque su configuración no es válida. Contacta al administrador.',
  signedOut: {
    initial: 'Inicia sesión para abrir tus espacios de trabajo.',
    user: 'Cerraste la sesión.',
    expired: 'Tu sesión caducó. Inicia sesión de nuevo para continuar.',
    rejected: 'El servidor no aceptó tu sesión. Inicia sesión de nuevo para continuar.',
  },
  errors: {
    cancelled: 'Se canceló el inicio de sesión.',
    state_mismatch: 'Este enlace de inicio de sesión ya no es válido. Puede que ya se haya usado o que se abriera en otra pestaña.',
    nonce_mismatch: 'La respuesta de inicio de sesión no corresponde a esta solicitud.',
    issuer_mismatch: 'La respuesta de inicio de sesión proviene de un proveedor inesperado.',
    audience_mismatch: 'La respuesta de inicio de sesión se emitió para otra aplicación.',
    token_expired: 'La respuesta de inicio de sesión caducó.',
    invalid_token_response: 'El proveedor de inicio de sesión devolvió una respuesta incompleta.',
    invalid_callback: 'Esta página no es una respuesta de inicio de sesión válida.',
    provider_metadata_invalid: 'La configuración del proveedor de inicio de sesión no coincide con esta aplicación.',
    provider_error: 'El proveedor de inicio de sesión devolvió un error.',
    timeout: 'El proveedor de inicio de sesión no respondió a tiempo.',
    network: 'No se pudo conectar con el proveedor de inicio de sesión. Revisa tu conexión.',
    unavailable: 'El inicio de sesión no está disponible por el momento.',
  },
};

export function authCopy(locale: AuthLocale = 'en'): AuthCopy {
  return locale === 'es' ? es : en;
}

import type { AuthAccessProblem, AuthErrorCode, SignedOutReason } from './controller';
import type { DirectSignInProvider } from './config';

export type AuthLocale = 'en' | 'es';

interface AccessProblemCopy {
  heading: string;
  message: string;
}

interface AuthCopy {
  heading: string;
  signIn: string;
  signOut: string;
  companyAccount: string;
  or: string;
  redirecting: string;
  completing: string;
  retry: string;
  tryAgain: string;
  useAnotherAccount: string;
  acceptInvitation: string;
  chooseCompany: string;
  chooseCompanyMessage: string;
  switchingCompany: string;
  companyLabel: string;
  home: string;
  localDemo: string;
  unconfigured: string;
  disabled: string;
  invalidConfig: string;
  directSignIn: Record<DirectSignInProvider, string>;
  signedOut: Record<SignedOutReason, string>;
  accessProblems: Record<AuthAccessProblem, AccessProblemCopy>;
  errors: Record<AuthErrorCode, string>;
}

const en: AuthCopy = {
  heading: 'Sign in to DataVIZ',
  signIn: 'Sign in',
  signOut: 'Sign out',
  companyAccount: 'Use my company account',
  or: 'or',
  redirecting: 'Opening the sign-in page…',
  completing: 'Finishing sign-in…',
  retry: 'Start sign-in again',
  tryAgain: 'Try again',
  useAnotherAccount: 'Use another account',
  acceptInvitation: 'Accept invitation',
  chooseCompany: 'Choose a company',
  chooseCompanyMessage: 'Your account belongs to more than one company. Choose which one to open.',
  switchingCompany: 'Opening company workspace…',
  companyLabel: 'Company',
  home: 'Back to home',
  localDemo: 'Local demo mode. No account is used and nothing is shared.',
  unconfigured: 'Sign-in is not configured for this environment.',
  disabled: 'Sign-in is turned off for this environment.',
  invalidConfig: 'Sign-in is unavailable because its configuration is invalid. Contact your administrator.',
  directSignIn: {
    google: 'Sign in with Google',
    microsoft: 'Sign in with Microsoft',
  },
  signedOut: {
    initial: 'Sign in to open your workspaces.',
    user: 'You signed out.',
    expired: 'Your session expired. Sign in again to continue.',
    rejected: 'The server did not accept your session. Sign in again to continue.',
    replaced: 'Another account signed in in another tab. Sign in again to continue.',
  },
  accessProblems: {
    no_company: {
      heading: 'No company assigned',
      message: 'Your account does not belong to a company yet. Ask your administrator to add you, or use another account.',
    },
    no_role: {
      heading: 'No role assigned yet',
      message: 'Your account does not have a role in DataVIZ yet. Ask an administrator for access, accept an invitation, or use another account.',
    },
    access_denied: {
      heading: 'Access not available',
      message: 'This account cannot open DataVIZ with the current sign-in method. Try again, use another account, or contact your administrator.',
    },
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
    timeout: 'The identity service did not respond in time. Try again in a moment.',
    network: 'Could not reach the identity service. Check your connection and try again.',
    unavailable: 'The identity service is temporarily unavailable. Try again in a moment.',
  },
};

const es: AuthCopy = {
  heading: 'Inicia sesión en DataVIZ',
  signIn: 'Iniciar sesión',
  signOut: 'Cerrar sesión',
  companyAccount: 'Usar mi cuenta de empresa',
  or: 'o',
  redirecting: 'Abriendo la página de inicio de sesión…',
  completing: 'Completando el inicio de sesión…',
  retry: 'Iniciar sesión de nuevo',
  tryAgain: 'Volver a intentar',
  useAnotherAccount: 'Usar otra cuenta',
  acceptInvitation: 'Aceptar invitación',
  chooseCompany: 'Elige una empresa',
  chooseCompanyMessage: 'Tu cuenta pertenece a varias empresas. Elige cuál quieres abrir.',
  switchingCompany: 'Abriendo espacio de trabajo…',
  companyLabel: 'Empresa',
  home: 'Volver al inicio',
  localDemo: 'Modo de demostración local. No se usa ninguna cuenta ni se comparte nada.',
  unconfigured: 'El inicio de sesión no está configurado en este entorno.',
  disabled: 'El inicio de sesión está desactivado en este entorno.',
  invalidConfig: 'El inicio de sesión no está disponible porque su configuración no es válida. Contacta al administrador.',
  directSignIn: {
    google: 'Entrar con Google',
    microsoft: 'Entrar con Microsoft',
  },
  signedOut: {
    initial: 'Inicia sesión para abrir tus espacios de trabajo.',
    user: 'Cerraste la sesión.',
    expired: 'Tu sesión caducó. Inicia sesión de nuevo para continuar.',
    rejected: 'El servidor no aceptó tu sesión. Inicia sesión de nuevo para continuar.',
    replaced: 'Se inició sesión con otra cuenta en otra pestaña. Inicia sesión de nuevo para continuar.',
  },
  accessProblems: {
    no_company: {
      heading: 'Sin empresa asignada',
      message: 'Tu cuenta todavía no pertenece a ninguna empresa. Pide a tu administrador que te agregue o usa otra cuenta.',
    },
    no_role: {
      heading: 'Sin rol asignado',
      message: 'Tu cuenta todavía no tiene un rol en DataVIZ. Pide acceso a un administrador, acepta una invitación o usa otra cuenta.',
    },
    access_denied: {
      heading: 'Acceso no disponible',
      message: 'Esta cuenta no puede abrir DataVIZ con el método de inicio de sesión actual. Vuelve a intentarlo, usa otra cuenta o contacta a tu administrador.',
    },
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
    timeout: 'El servicio de identidad no respondió a tiempo. Vuelve a intentarlo en un momento.',
    network: 'No se pudo conectar con el servicio de identidad. Revisa tu conexión y vuelve a intentarlo.',
    unavailable: 'El servicio de identidad no está disponible en este momento. Vuelve a intentarlo en un momento.',
  },
};

export function authCopy(locale: AuthLocale = 'en'): AuthCopy {
  return locale === 'es' ? es : en;
}

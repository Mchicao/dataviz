export interface PrintReportDescriptor {
  readonly method: 'browser_print_dialog';
  readonly programmaticPdfExport: false;
  readonly reportTitle: string;
  readonly pageTitle: string;
  readonly invoked: boolean;
  readonly reason?: string;
}

export interface PrintCurrentReportOptions {
  readonly reportTitle: string;
  readonly pageTitle: string;
  readonly printImpl?: (() => void) | null;
}

function defaultBrowserPrint(): (() => void) | null {
  if (typeof window === 'undefined') {return null;}
  if (typeof window.print === 'function') {
    return () => window.print();
  }
  return null;
}

export function triggerNativeReportPrint(options: PrintCurrentReportOptions): PrintReportDescriptor {
  const printFn = options.printImpl === undefined
    ? defaultBrowserPrint()
    : options.printImpl;

  if (!printFn) {
    return {
      invoked: false,
      method: 'browser_print_dialog',
      pageTitle: options.pageTitle,
      programmaticPdfExport: false,
      reason: 'La impresión nativa del navegador no está disponible en este entorno.',
      reportTitle: options.reportTitle,
    };
  }

  printFn();
  return {
    invoked: true,
    method: 'browser_print_dialog',
    pageTitle: options.pageTitle,
    programmaticPdfExport: false,
    reportTitle: options.reportTitle,
  };
}

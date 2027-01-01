/**
 * pdf.js fetches part of its data only when a PDF needs it: the character maps
 * (CMaps) of Chinese, Japanese and Korean fonts, and the JPEG 2000 decoder that
 * many scanned pages use. Without them that text or image is left out of the
 * page. Vite does not bundle these files, so the `pdfjs-assets` plugin in
 * vite.config.ts serves and copies them, and the PDF preview passes the
 * matching options to pdf.js.
 */

/** Where the files live below the app's base URL. */
export const PDFJS_ASSETS_DIR = "assets/pdfjs";

/**
 * True for a file of the `pdfjs-dist` package (relative path) that we ship.
 * pdf.js uses the plain JS build of the decoder where wasm is not available.
 */
export function isPdfjsAsset(file: string): boolean {
  return /^(?:cmaps\/(?:[\w-]+\.bcmap|LICENSE)|wasm\/(?:openjpeg\.wasm|openjpeg_nowasm_fallback\.js|LICENSE(?:_PDFJS)?_OPENJPEG))$/.test(
    file,
  );
}

/** pdf.js document options that point at the shipped files. */
export function pdfjsAssetOptions(baseUrl: string) {
  const root = `${baseUrl.replace(/\/*$/, "/")}${PDFJS_ASSETS_DIR}/`;
  return {
    cMapUrl: `${root}cmaps/`,
    cMapPacked: true,
    wasmUrl: `${root}wasm/`,
  };
}

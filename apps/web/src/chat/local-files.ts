export type OpenLocalFile = (path: string) => Promise<void>;

/** Recognize local references; the native process verifies type and workspace containment. */
export function localFilePath(reference: string, encoded = false): string | undefined {
  let path: string;
  try {
    if (/^file:/i.test(reference)) {
      const url = new URL(reference);
      if (url.protocol !== "file:" || url.hostname && url.hostname !== "localhost" || url.search || url.hash) return;
      path = decodeURIComponent(url.pathname);
      if (/^\/[a-z]:\//i.test(path)) path = path.slice(1);
    } else {
      if (/^[a-z][a-z\d+.-]*:/i.test(reference) && !/^[a-z]:[\\/]/i.test(reference) || reference.startsWith("//") || /[?#]/.test(reference)) return;
      path = encoded ? decodeURIComponent(reference) : reference;
    }
  } catch { return; }
  if (!path || /[\u0000-\u001f\u007f?#]/.test(path) || /^[\\/]{2}/.test(path)) return;
  if (/^[a-z][a-z\d+.-]*:/i.test(path) && !/^[a-z]:[\\/]/i.test(path)) return;
  // A Markdown destination is explicit. In inline code, require some path syntax.
  if (!encoded && !/[\\/]/.test(path) && !/\.[a-z\d]{1,12}$/i.test(path)) return;
  return path;
}

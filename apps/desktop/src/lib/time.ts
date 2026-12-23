/**
 * The local UTC offset in seconds. The Rust side uses it to date output file names in the
 * user's local time; the webview knows it reliably on every OS.
 */
export function localTzOffsetSeconds(): number {
  return -new Date().getTimezoneOffset() * 60;
}

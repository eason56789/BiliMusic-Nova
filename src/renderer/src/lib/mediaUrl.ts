/**
 * bmedia 自定义协议 URL 形态适配。
 *
 * - Electron: `bmedia://img/?url=...` 是 privileged scheme,直接可用。
 * - Tauri(Windows/WebView2): 自定义协议以 `http://bmedia.localhost/` 形态才会
 *   路由到 Rust handler(wry 在拦截后还原为 `bmedia://localhost/...`),
 *   `bmedia://` 顶层形态不会命中 handler(实测 net::ERR_FAILED)。
 *
 * 统一在 URL 构造处经本函数转换;判定依据:Tauri 渲染层存在
 * `window.__TAURI_INTERNALS__`,Electron 渲染层没有。
 */
export function bmUrl(url: string): string {
  if (!url.startsWith('bmedia://')) return url
  if (isTauri()) {
    return url.replace(/^bmedia:\/\//, 'http://bmedia.localhost/')
  }
  return url
}

/** 是否运行在 Tauri(WebView2)宿主;Electron 渲染层为 false。 */
export function isTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
}

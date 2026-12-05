/** 听歌识别(渲染层部分):委托 Rust 侧 WASAPI 回环采集系统声音 → AudD 识别。
 *
 * Electron 版在渲染层用 `desktopCapturer` + `getUserMedia(desktop)` 抓整段系统声音,
 * 再用 WebAudio 采样 8 秒、重采样到 16kHz 单声道并打包 WAV。WebView2 没有
 * desktopCapturer,这条链路在 Tauri 下不可用。
 *
 * 现在采集与编码都在 Rust 侧(`src-tauri/src/audio_capture.rs`)完成:
 * `api.recognizeAudio({ seconds: 8 })` 一次调用内完成「录 8 秒 → POST AudD」。
 * 这里只负责把阶段回调(recording/sending)转给 UI,错误文案由 Rust 侧给出。
 */
import type { RecognizedSong } from '@shared/types'
import { api } from './api'

/** 录音时长(秒),与 UI 倒计时展示一致 */
const CAPTURE_SECONDS = 8
/** 用于在采集结束、网络请求开始时切到「识别中」的阶段提示(近似值) */
const CAPTURE_MS = CAPTURE_SECONDS * 1000

export type RecognizeStage = 'recording' | 'encoding' | 'sending'

/**
 * 采集系统声音并识别。
 * onStage 用于 UI 状态反馈:recording(采集中)→ sending(已采集,正在查询)。
 */
export async function recognizeSystemAudio(
  onStage?: (s: RecognizeStage) => void
): Promise<RecognizedSong> {
  onStage?.('recording')
  // 采集由 Rust 侧阻塞式完成;8 秒后切到查询阶段,让 UI 从倒计时转到 Spinner。
  let sendingTimer: number | null = null
  sendingTimer = window.setTimeout(() => {
    onStage?.('sending')
  }, CAPTURE_MS)
  try {
    return await api.recognizeAudio({ seconds: CAPTURE_SECONDS })
  } finally {
    if (sendingTimer !== null) window.clearTimeout(sendingTimer)
  }
}

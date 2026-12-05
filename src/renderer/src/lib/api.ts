/**
 * 渲染层 Tauri 2 桥 — 替代 Electron 的 src/preload/index.ts(preload 不再参与渲染层)。
 *
 * 与 Electron 版的对应关系(命令对照见 .w/tauri-contract.md):
 * - ipcRenderer.invoke('api:biliSearch', ...args) → invoke('api_bili_search', { args: [...args] }),
 *   命令名 = channel 的 snake_case(共 139 个),位置参数按原顺序放入 args 数组。
 *   契约表中未列出的 4 个 channel 按同一命名规则推导:
 *   bili:favFolders→bili_fav_folders / netease:playRecord→netease_play_record /
 *   auth:biliQRPoll→auth_bili_qrpoll / auth:neQRPoll→auth_ne_qrpoll
 * - 原 ipcRenderer.send(...) 的 11 个 fire-and-forget 命令(见各方法)改为 invoke 并吞掉
 *   结果/错误,与 send 的"无返回、永不失败"语义一致(避免 P0 stub 返回 Err 时刷 unhandled rejection)
 * - ipcRenderer.on('<事件>') → listen('<事件名原样>'),事件名与 Electron 完全一致
 * - DesktopApi 的类型与行为和 preload 版本 1:1 对齐;window.api 与本模块导出的 api 是同一对象
 */
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import type {
  ApiResponse,
  ArtistPlatform,
  AudioLoadProgress,
  BiliPage,
  ChartCatalog,
  ChartDetail,
  CommentsResult,
  DesktopApi,
  DisguisePresetInfo,
  DownloadRecord,
  FloatControlCmd,
  FloatLyricState,
  FloatMenuState,
  HighlightPoint,
  KugouUserPlaylistBrief,
  Library,
  ListenStats,
  LyricsResult,
  NeteaseArtistBrief,
  NeteaseArtistDetail,
  NeteasePlaylistBrief,
  NeteasePlaylistMeta,
  NeteaseSearchResult,
  NeteaseSongWiki,
  Playlist,
  PreparedAudio,
  RecognizedSong,
  Settings,
  Song,
  SongHotResult,
  SourceArtistBrief,
  SourcePlaylistBrief,
  SourcePlaylistDetail,
  UnifiedArtistDetail,
  UpdateCheckResult,
  UpdateInfo
} from '@shared/types'

declare global {
  interface Window {
    api: DesktopApi
  }
}

/** 统一 invoke:Rust 侧命令签名恒为 fn(app, args: Value),args 恒为位置参数数组(对应 ipcRenderer.invoke 的第 2..n 个参数,按原顺序) */
const tinvoke = <T>(cmd: string, positional: unknown[] = []): Promise<T> =>
  invoke(cmd, { args: positional })

/**
 * 事件订阅:listen 返回 Promise<UnlistenFn>,而 DesktopApi 的 onXxx 要求同步返回 () => void。
 * 返回的闭包在 listen 解析后注销监听;若调用方在解析前就取消,则解析时立即注销,不留悬空监听。
 */
const onEvent = <T>(name: string, cb: (payload: T) => void): (() => void) => {
  let unlisten: (() => void) | null = null
  let cancelled = false
  listen<T>(name, (e) => cb(e.payload))
    .then((fn) => {
      if (cancelled) {
        fn()
        return
      }
      unlisten = fn
    })
    .catch((err) => {
      // listen 失败(如 P0 窗口不存在):不能留 unhandled promise rejection
      console.warn(`[api] listen(${name}) failed:`, err)
    })
  return () => {
    cancelled = true
    const fn = unlisten
    unlisten = null
    fn?.()
  }
}

const bridge: DesktopApi = {
  biliSearch: (keyword, page, order) => tinvoke<Song[]>('api_bili_search', [keyword, page, order]),
  biliSuggest: (keyword) => tinvoke<string[]>('api_bili_suggest', [keyword]),
  searchSuggest: (source, keyword) => tinvoke<string[]>('search_suggest', [source, keyword]),
  neteaseSearch: (keyword, offset) =>
    tinvoke<ApiResponse<NeteaseSearchResult>>('api_netease_search', [keyword, offset]),
  neteaseSearchPlaylists: (keyword) =>
    tinvoke<ApiResponse<NeteasePlaylistBrief[]>>('api_netease_search_playlists', [keyword]),
  neteaseSearchArtists: (keyword) =>
    tinvoke<ApiResponse<NeteaseArtistBrief[]>>('api_netease_search_artists', [keyword]),
  neteaseFindArtist: (name) => tinvoke<ApiResponse<number | null>>('api_netease_find_artist', [name]),
  neteaseArtistSongs: (artistId) => tinvoke<ApiResponse<Song[]>>('api_netease_artist_songs', [artistId]),
  artistDetail: (platform, id) => tinvoke<ApiResponse<UnifiedArtistDetail>>('api_artist_detail', [platform, id]),
  findArtist: (name) => tinvoke<ApiResponse<{ platform: ArtistPlatform; id: string }>>('api_find_artist', [name]),
  artistSongs: (platform, id) => tinvoke<ApiResponse<Song[]>>('api_artist_songs', [platform, id]),
  neteasePlaylistSongs: (id) => tinvoke<ApiResponse<Song[]>>('api_netease_playlist_songs', [id]),
  neteasePersonalized: () => tinvoke<ApiResponse<NeteasePlaylistBrief[]>>('api_netease_personalized'),
  qqSearch: (keyword, page) => tinvoke<ApiResponse<Song[]>>('api_qq_search', [keyword, page]),
  qqSearchPlaylists: (keyword, page) =>
    tinvoke<ApiResponse<SourcePlaylistBrief[]>>('api_qq_search_playlists', [keyword, page]),
  qqSearchArtists: (keyword, page) =>
    tinvoke<ApiResponse<SourceArtistBrief[]>>('api_qq_search_artists', [keyword, page]),
  qqArtistSongs: (artistId) => tinvoke<ApiResponse<Song[]>>('api_qq_artist_songs', [artistId]),
  kugouSearch: (keyword, page) => tinvoke<ApiResponse<Song[]>>('api_kugou_search', [keyword, page]),
  kugouSearchPlaylists: (keyword, page) =>
    tinvoke<ApiResponse<SourcePlaylistBrief[]>>('api_kugou_search_playlists', [keyword, page]),
  kugouSearchArtists: (keyword, page) =>
    tinvoke<ApiResponse<SourceArtistBrief[]>>('api_kugou_search_artists', [keyword, page]),
  kugouArtistSongs: (artistId) => tinvoke<ApiResponse<Song[]>>('api_kugou_artist_songs', [artistId]),
  sourcePlaylistSongs: (platform, id) =>
    tinvoke<ApiResponse<SourcePlaylistDetail>>('api_source_playlist_songs', [platform, id]),
  libraryImportSourcePlaylist: (platform, id, name) =>
    tinvoke<ApiResponse<{ id: string; name: string; count: number }>>('library_import_source_playlist', [platform, id, name]),
  songClimax: (song) => tinvoke<HighlightPoint[] | null>('api_song_climax', [song]),
  songHot: (song) => tinvoke<ApiResponse<SongHotResult>>('api_song_hot', [song]),
  chartCatalog: (platform) => tinvoke<ApiResponse<ChartCatalog>>('api_chart_catalog', [platform]),
  chartSongs: (platform, chartId) => tinvoke<ApiResponse<ChartDetail>>('api_chart_songs', [platform, chartId]),
  neteasePlaylistMeta: (id) => tinvoke<ApiResponse<NeteasePlaylistMeta>>('api_netease_playlist_meta', [id]),
  neteaseArtistDetail: (id) => tinvoke<ApiResponse<NeteaseArtistDetail>>('api_netease_artist_detail', [id]),

  audioPrepare: (song: Song, html5Fallback?: boolean) =>
    tinvoke<PreparedAudio>('audio_prepare', [song, html5Fallback]),
  onAudioProgress: (cb) => onEvent<AudioLoadProgress>('audio:progress', cb),
  lyricsGet: (song: Song) => tinvoke<LyricsResult>('lyrics_get', [song]),
  lyricSetOffset: (songId: string, ms: number | null) =>
    tinvoke<boolean>('lyrics_set_song_offset', [songId, ms]),
  pagesGet: (bvid: string) => tinvoke<BiliPage[]>('pages_get', [bvid]),
  commentsGet: (song, offset, order, platform, aggregate) =>
    tinvoke<ApiResponse<CommentsResult>>('api_comments', [song, offset, order, platform, aggregate]),
  songDetail: (song) => tinvoke<ApiResponse<Record<string, string>>>('api_song_detail', [song]),
  songWiki: (song) => tinvoke<ApiResponse<NeteaseSongWiki>>('api_song_wiki', [song]),
  appCopy: (text) => tinvoke<void>('app_copy', [text]),
  appOpenExternal: (url) => tinvoke<void>('app_open_external', [url]),
  appPickLyricFile: () => tinvoke<string | null>('app_pick_lyric_file'),
  windowSetEffect: (effect) => tinvoke<boolean>('app_set_window_effect', [effect]),

  libraryGet: () => tinvoke<Library>('library_get'),
  libraryAddSong: (song: Song) => tinvoke<void>('library_add_song', [song]),
  libraryCreatePlaylist: (name, description) =>
    tinvoke<Playlist>('library_create_playlist', [name, description]),
  libraryDeletePlaylist: (id) => tinvoke<void>('library_delete_playlist', [id]),
  libraryUpdatePlaylist: (p) => tinvoke<void>('library_update_playlist', [p]),
  libraryAddToPlaylist: (playlistId, songs) =>
    tinvoke<Playlist[]>('library_add_to_playlist', [playlistId, songs]),
  libraryRemoveFromPlaylist: (playlistId, songId) =>
    tinvoke<Playlist[]>('library_remove_from_playlist', [playlistId, songId]),
  libraryAddRecent: (song) => tinvoke<void>('library_add_recent', [song]),
  libraryClearRecent: () => tinvoke<void>('library_clear_recent'),
  // 原 ipcRenderer.send('playback:saveResume') 等 11 个 fire-and-forget:
  // 改为 invoke + 吞掉结果(与 send 的无返回语义一致,P0 stub 返回 Err 也不产生 unhandled rejection)
  playbackSaveResume: (r) => {
    void tinvoke('playback_save_resume', [r]).catch(() => {})
  },
  libraryToggleFavorite: (song) =>
    tinvoke<{ favorited: boolean; favoriteIds: string[] }>('library_toggle_favorite', [song]),
  libraryGetFavorites: () => tinvoke<Song[]>('library_get_favorites'),
  libraryDedupeFavorites: () => tinvoke<{ removed: number; total: number }>('library_dedupe_favorites'),
  libraryAddSearchHistory: (q) => tinvoke<void>('library_add_search_history', [q]),
  libraryRemoveSearchHistory: (q) => tinvoke<void>('library_remove_search_history', [q]),
  libraryClearSearchHistory: () => tinvoke<void>('library_clear_search_history'),
  librarySetSetting: (key, value) => tinvoke<Settings>('library_set_setting', [key, value]),
  libraryResetSettings: (sections?: string[]) => tinvoke<Settings>('library_reset_settings', [sections]),
  libraryAddListenTime: (ms) => tinvoke<ListenStats>('library_add_listen_time', [ms]),

  importBiliFavorites: (folderId, folderName) =>
    tinvoke<Playlist | null>('bili_import_fav', [folderId, folderName]),
  biliFavFolders: () =>
    tinvoke<{ id: number; title: string; coverUrl?: string; songCount: number }[]>('bili_fav_folders'),
  biliFavPage: (folderId, page) =>
    tinvoke<{ songs: Song[]; total: number; hasMore: boolean }>('bili_fav_page', [folderId, page]),
  biliHistoryPage: (max, viewAt) =>
    tinvoke<{ songs: Song[]; nextMax: string; nextViewAt: string; hasMore: boolean; notLoggedIn: boolean }>(
      'bili_history_page',
      [max, viewAt]
    ),
  importNeteasePlaylist: (id, name) => tinvoke<Playlist | null>('netease_import_playlist', [id, name]),
  neteaseUserPlaylists: () =>
    tinvoke<ApiResponse<{ id: number; name: string; coverUrl?: string; count: number }[]>>('netease_user_playlists'),
  qqUserPlaylists: () =>
    tinvoke<ApiResponse<{ id: number; name: string; coverUrl?: string; count: number }[]>>('qq_user_playlists'),
  qqImportPlaylist: (id, name) => tinvoke<Playlist | null>('qq_import_playlist', [id, name]),
  biliImportHistory: () => tinvoke<ApiResponse<{ id: string; count: number }>>('bili_import_history'),
  // 播放记录:上报(打卡/观看历史)与网易云云端读取
  neteaseScrobble: (songId, seconds) =>
    tinvoke<ApiResponse<{ ok: boolean; code?: number; error?: string }>>('netease_scrobble', [songId, seconds]),
  biliReportWatch: (bvid, cid, seconds) =>
    tinvoke<ApiResponse<{ ok: boolean; code?: number; error?: string }>>('bili_report_watch', [bvid, cid, seconds]),
  qqReportRecently: (songId) =>
    tinvoke<ApiResponse<{ ok: boolean; code?: number; error?: string }>>('qq_report_recently', [songId]),
  qqRecentPlay: () =>
    tinvoke<ApiResponse<{ ok: boolean; notLoggedIn?: boolean; songs: Song[]; error?: string }>>('qq_recent_play'),
  neteasePlayRecord: () =>
    tinvoke<ApiResponse<{ songs: Song[]; notLoggedIn: boolean; error?: string }>>('netease_play_record'),
  librarySyncPlaylist: (id) =>
    tinvoke<ApiResponse<{ added: number; removed: number; total: number }>>('library_sync_playlist', [id]),
  playlistImportByLink: (url) =>
    tinvoke<ApiResponse<{ id: string; name: string; count: number }>>('playlist_import_by_link', [url]),

  biliQRStart: () => tinvoke<{ imageDataUrl: string; key: string } | null>('auth_bili_qrstart'),
  biliQRPoll: (key) =>
    tinvoke<{ status: 'waiting' | 'scanned' | 'ok' | 'expired' | 'error'; message: string }>(
      'auth_bili_qrpoll',
      [key]
    ),
  biliLogout: () => tinvoke<void>('auth_bili_logout'),
  /** 打开内嵌官方登录窗口(密码/短信/滑块全由B站页面处理) */
  biliWebLogin: () => tinvoke<{ ok: boolean; message: string }>('auth_bili_web_login'),
  biliCookieLogin: (cookie) => tinvoke<{ ok: boolean; message: string }>('auth_bili_cookie_login', [cookie]),
  /** 打开内嵌网易云网页登录窗口(扫码/验证码/密码全由官方页面处理) */
  neteaseWebLogin: () => tinvoke<{ ok: boolean; message: string }>('auth_ne_web_login'),
  neteaseQRStart: () => tinvoke<{ imageDataUrl: string; key: string } | null>('auth_ne_qrstart'),
  neteaseQRPoll: (key) =>
    tinvoke<{ status: 'waiting' | 'scanned' | 'ok' | 'expired' | 'error'; message: string }>(
      'auth_ne_qrpoll',
      [key]
    ),
  neteaseSendCaptcha: (phone) => tinvoke<{ ok: boolean; message: string }>('auth_ne_captcha', [phone]),
  neteaseLoginCaptcha: (phone, captcha) =>
    tinvoke<{ ok: boolean; message: string }>('auth_ne_login_captcha', [phone, captcha]),
  neteaseLoginPassword: (phone, password) =>
    tinvoke<{ ok: boolean; message: string }>('auth_ne_login_password', [phone, password]),
  neteaseLogout: () => tinvoke<void>('auth_ne_logout'),
  // 汽水音乐(字节)
  qishuiRequest: <T>(operation: string, params?: Record<string, unknown>) =>
    tinvoke<{ ok: true; data: T } | { ok: false; error: { code: string; message: string } }>(
      'qishui_request',
      [operation, params]
    ),
  qishuiSearch: (keyword, limit) => tinvoke<ApiResponse<Song[]>>('qishui_search', [keyword, limit]),
  qishuiPlaylistTracks: (id, limit, offset, ownerId) =>
    tinvoke<ApiResponse<{ songs: Song[]; hasMore: boolean }>>('qishui_playlist_tracks', [id, limit, offset, ownerId]),
  qishuiAccount: () => tinvoke<ApiResponse<{ userId: string; nickname: string; avatar: string } | null>>('qishui_account'),
  qishuiLogout: () => tinvoke<boolean>('qishui_logout'),
  qishuiUserPlaylists: () =>
    tinvoke<ApiResponse<{ id: string; name: string; coverUrl?: string; count: number }[]>>('qishui_user_playlists'),
  qishuiImportPlaylist: (id, name) =>
    tinvoke<ApiResponse<Playlist | null>>('qishui_import_playlist', [id, name]),
  qqWebLogin: (kind) => tinvoke<{ ok: boolean; message: string }>('auth_qq_web_login', [kind]),
  qqLogout: () => tinvoke<void>('auth_qq_logout'),
  kugouQRStart: (platform) => tinvoke<{ imageDataUrl: string; key: string } | null>('auth_kg_qrstart', [platform]),
  kugouQRPoll: (platform, key) =>
    tinvoke<{ status: 'waiting' | 'scanned' | 'ok' | 'expired' | 'error'; message: string }>(
      'auth_kg_qrpoll',
      [platform, key]
    ),
  kugouLogout: (platform) => tinvoke<void>('auth_kg_logout', [platform]),
  kugouUserPlaylists: (platform) =>
    tinvoke<ApiResponse<KugouUserPlaylistBrief[]>>('kugou_user_playlists', [platform]),
  kugouImportPlaylist: (platform, id, name) =>
    tinvoke<Playlist | null>('kugou_import_playlist', [platform, id, name]),

  downloadAdd: (songs) => tinvoke<void>('download_add', [songs]),
  downloadCancel: (id) => tinvoke<void>('download_cancel', [id]),
  downloadRemoveRecord: (id) => tinvoke<void>('download_remove_record', [id]),
  downloadClear: (failedOnly?: boolean) => tinvoke<void>('download_clear', [failedOnly]),
  downloadOpenDir: () => tinvoke<void>('download_open_dir'),
  downloadChooseDir: () => tinvoke<string | null>('download_choose_dir'),
  settingsPickImage: () => tinvoke<string | null>('settings_pick_image'),
  downloadOpenFile: (recordId) => tinvoke<void>('download_open_file', [recordId]),

  appOpenCacheDir: () => tinvoke<void>('app_open_cache_dir'),
  appClearCache: () => tinvoke<number>('app_clear_cache'),
  appVersion: () => tinvoke<{ version: string; electron: string; platform: string }>('app_version'),
  appPickLocalAudio: () => tinvoke<string[]>('app_pick_local_audio'),
  checkUpdate: () => tinvoke<UpdateCheckResult>('app_check_update'),
  onUpdateAvailable: (cb) => onEvent<UpdateInfo>('update:available', cb),
  onUpdateLatest: (cb) => onEvent<string>('update:latest', cb),
  appBackupCreate: () => tinvoke<ApiResponse<{ path: string; audioCount: number }>>('app_backup_create'),
  appRestoreBackup: () => tinvoke<ApiResponse<{ message: string }>>('app_restore_backup'),
  appFactoryReset: () => tinvoke<boolean>('app_factory_reset'),
  appRelaunch: () => tinvoke<boolean>('app_relaunch'),
  windowMinimize: () => {
    void tinvoke('window_minimize').catch(() => {})
  },
  windowMaximizeToggle: () => {
    void tinvoke('window_maximize_toggle').catch(() => {})
  },
  windowClose: () => {
    void tinvoke('window_close').catch(() => {})
  },
  windowToggleFullscreen: () => tinvoke<boolean>('window_toggle_fullscreen'),
  windowIsFullscreen: () => tinvoke<boolean>('window_is_fullscreen'),
  windowSetFullscreen: (on: boolean) => tinvoke<boolean>('window_set_fullscreen', [on]),
  // 关闭窗口询问(主进程 → 渲染层弹窗)
  onWindowCloseAsk: (cb) => onEvent<unknown>('window:closeAsk', () => cb()),
  windowCloseDecide: (action) => tinvoke<void>('window_close_decide', [action]),

  onDlUpdate: (cb: (record: DownloadRecord) => void) => onEvent<DownloadRecord>('dl:update', cb),

  // 内嵌网页登录的后台结果(窗口是异步的,结果靠事件推回来)
  onWebLoginResult: (cb) =>
    onEvent<{ label: string; ok: boolean; message: string }>('auth:webLoginResult', cb),

  // 悬浮歌词窗
  floatShow: (show) => tinvoke<boolean>('float_show', [show]),
  /** 悬浮窗接收"鼠标是否在窗口内"(主进程轮询;拖动区收不到 mousemove) */
  onFloatHover: (cb) => onEvent<boolean>('float:hover', cb),
  floatPostState: (state) => {
    void tinvoke('float_state', [state]).catch(() => {})
  },
  onFloatState: (cb) => onEvent<FloatLyricState>('float:state', cb),
  floatSendControl: (cmd) => {
    void tinvoke('float_control', [cmd]).catch(() => {})
  },
  onFloatControl: (cb) => onEvent<FloatControlCmd>('float:control', cb),
  floatOpenMain: () => tinvoke<void>('float_open_main'),
  /** 缩放手柄拖动结果:主进程夹到工作区并落盘 */
  floatSetBounds: (b) => {
    void tinvoke('float_set_bounds', [b]).catch(() => {})
  },
  /** 歌词过长时请求加宽(null=恢复基准宽度) */
  floatFitWidth: (needed) => {
    void tinvoke('float_fit_width', [needed]).catch(() => {})
  },
  /** 恢复默认位置/尺寸(QQ音乐式底部居中) */
  floatResetBounds: () => tinvoke<void>('float_reset_bounds'),
  /** 打开悬浮窗设置菜单 */
  floatMenuOpen: () => {
    void tinvoke('float_menu_open').catch(() => {})
  },
  floatMenuClose: () => {
    void tinvoke('float_menu_close').catch(() => {})
  },
  floatMenuGet: () => tinvoke<FloatMenuState>('float_menu_get'),
  /** 菜单窗接收主进程回推的最新设置(改完后菜单立即刷新,不用重开) */
  onFloatMenuState: (cb) => onEvent<FloatMenuState>('float:menuState', cb),
  /** 菜单内改设置(主窗口统一落盘) */
  floatMenuSet: (key, value) => {
    void tinvoke('float_menu_set', [key, value]).catch(() => {})
  },
  /** 主窗口接收菜单设置变更 */
  onFloatMenuSet: (cb) => onEvent<{ key: string; value: unknown }>('float:menuSet', cb),

  // 听歌识别
  desktopSources: () => tinvoke<{ id: string; name: string }[]>('api_desktop_sources'),
  // 首选 {seconds:N}:由 Rust 侧 WASAPI 回环采集。过渡期仍兼容传入 ArrayBuffer(Tauri IPC
  // 走 JSON,ArrayBuffer 无法直传,转字节数组由 Rust 还原)。
  recognizeAudio: (input) =>
    tinvoke<RecognizedSong>(
      'api_recognize_audio',
      [input instanceof ArrayBuffer ? Array.from(new Uint8Array(input)) : input]
    ),
  getRecognizeToken: () => tinvoke<string>('api_get_recognize_token'),
  setRecognizeToken: (token) => tinvoke<void>('api_set_recognize_token', [token]),

  // 快捷方式伪装
  disguisePresets: () => tinvoke<DisguisePresetInfo[]>('disguise_presets'),
  disguisePresetIcon: (id) => tinvoke<string>('disguise_icon', [id]),
  disguiseCreate: (presetId, customName) =>
    tinvoke<{ ok: boolean; path?: string; error?: string }>('disguise_create', [presetId, customName])
}

// Tauri 没有 contextBridge:桥对象直接挂到 window.api,~5 处 window.api.* 直用的代码保持可用
;(window as Window).api = bridge

export const api = window.api

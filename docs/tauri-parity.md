# Tauri 2 重构 — 功能对照清单（Electron → Rust）

> 唯一契约：`src/shared/types.ts` 的 `DesktopApi`（~160 方法）。渲染层经 `window.api` 桥接，接口形状不变。
> 状态图例：[ ] 未开始 · [~] 进行中 · [x] 已移植并实测验证 · [d] 已知差异（附说明）

## P0 骨架
- [x] tauri 分支 scaffold（vite + src-tauri，渲染层 UI 完整渲染，CDP 实测）
- [x] `window.api` Tauri 桥（153 方法全量映射；事件 10 个 listen；send 型 11 个；typecheck 零错误）
- [x] 主窗（无边框 1280×860 min 960×640、拖拽区 data-tauri-drag-region、窗口按钮命令实作）
- [x] library.json 只读直读（serde Value 透传，107 项设置/10 歌单/200 最近播放实测）
- [d] 调试口：additionalBrowserArgs 带 --remote-debugging-port=9231（wry 忽略环境变量，配置化；**P5 发版前改为 dev-only**）
- [d] 主题：nativeTheme.themeSource 未接（Tauri set_theme，P4）；windowEffect no-op（vibrancy P4）
- [d] debug 构建加载 devUrl(5173)，需 vite dev server 同跑（tauri 标准行为；release 用 frontendDist）

## P1 播放链路
- [x] `bmedia://img/` 封面代理（CDN 白名单 + Referer + https→http 回退）— Rust 实测 200,封面端到端渲染
- [x] `bmedia://local/` 本地文件（路径白名单 + Range 含 `bytes=-N` 后缀区间）— 16 项单测含端到端
- [x] `bmedia://proxy/` 远程流代理（Range 透传）
- [x] 渲染层 URL 形态适配（bmUrl helper:Tauri→http://bmedia.localhost,Electron 保持 bmedia://;6 处接入点）+ CSP 放行
- [x] 网易云加密内核（weapi/eapi/linuxapi 对拍字节级一致 + 真机 search/getSongUrl 通过）
- [x] audio:prepare — NETEASE（真机播放 E2E:CDP 实测位置 0:02→0:05 前进,经 proxy 流式）
- [x] audio:prepare — BILIBILI（WBI 对拍字节级一致 + 真机 320k DASH 解析 + mp4 缓存下载 + local 206 服务;真机播放 E2E）
- [x] audio:prepare — QQMUSIC（musicu.fcg vkey 真机取链通过;UI 验证待 P2 搜索接入）
- [x] audio:prepare — KUGOU（getSongInfo 真机取链通过;UI 验证待 P2 搜索接入）
- [x] audio:prepare — QISHUI（直链代理 + 试听标记;注:匿名响应不含 player_info,播放需扫码登录(=Electron 同款上游限制)）
- [x] audio:prepare — LOCAL（注册白名单 + local 服务）
- [x] 音频缓存 512MB LRU（mtime 淘汰、占用文件容忍;下载后自动 prune;app:clearCache 命令待接）
- [x] prepare 抢占（generation 计数器等价 AbortController）+ audio:progress 事件（resolving/downloading/done）
- [d] B站 m4s:WebView2 <audio> 不支持 DASH 音频 fMP4(实测 code 4,Electron 可播)→ Tauri 下 B站歌直接走 html5 mp4(Rust html5_fallback 跳过 m4s 缓存 + 渲染层 isTauri 直接 prefer),免去错误重试往返
- [ ] 渲染层 Web Audio（EQ/变调 worklet/频谱）在 WebView2 实测
- [ ] mediaSession（SMTC）实测

## P2 内容面
- [x] api:neteaseSearch（search_songs 归一化 + 封面批量补齐 + ApiResponse 包装;UI 实测 30 行真机结果）
- [x] api:neteasePlaylistSongs/Meta/Personalized/ArtistSongs/ArtistDetail（6 项真机联调:热歌榜 200 首/推荐 12/周杰伦 591 歌 1930 万粉丝/海阔天空明细）
- [x] 接线约定:api:* 命令一律包 ApiResponse({ok,data}/{ok:false,error}),与 ipc.ts ok/err 对齐
- [x] api:biliSearch（真机 19 条结果）/ biliSuggest（真机 10 条联想）— WBI 签名 + buvid 引导
- [x] api:chartCatalog / chartSongs（网易云/B站/酷狗,30min TTL;排行榜 UI 真机渲染完整榜单）
- [x] api:songHot（真机 2 平台热度）/ api:songWiki（真机 摇滚·流行 + Beyond）
- [x] api:findArtist / artistDetail / artistSongs（跨平台统一,真机命中网易云 6452)
- [x] 跨平台匹配引擎 findNeteaseMatch / findQqMatch(真机匹配原曲海阔天空)
- [~] B站评论 gRPC + AI 字幕:客户端(gRPC 帧/protobuf/字幕)已移植,命令接线待下批
- [ ] api:neteaseSearch(+Playlists/Artists) / neteaseFindArtist / neteaseArtistSongs
- [x] api:qqSearch(+Playlists/Artists) / qqArtistSongs（musicu.fcg,真机 30 行;2001 配额抖动为 QQ 侧已知特性）
- [x] api:kugouSearch / kugouArtistSongs（song_search_v2 真机;Kugou 歌单/歌手搜索待后续）
- [x] api:songClimax（酷狗高潮点,真机 12900ms;不包 ApiResponse 与 ipc.ts 原样对齐）
- [~] api:comments — 网易云原生(真机热评 15 条)+ QQ 原生(mid→数字 id 解析)+ 聚合模式(ne+qq 混排去重)已接;B站评论与跨平台匹配待 P2 后续
- [~] search:suggest — netease 官方联想(三段降级);返回空需修;其余来源待后续
- [ ] api:findArtist / artistDetail / artistSongs（跨平台统一）
- [ ] api:neteasePlaylistSongs/Meta/ArtistDetail/Personalized
- [ ] api:sourcePlaylistSongs（QQ/酷狗歌单预览）
- [ ] api:songClimax（酷狗高潮）/ songHot / chartCatalog / chartSongs（30min TTL）
- [ ] api:songDetail / songWiki（4 匿名接口）
- [ ] api:comments（聚合 bili+ne+qq）
- [ ] api:pages:get（B站分P）
- [ ] search:suggest（联合）
- [x] lyrics:get — LRC/YRC 解析（含行 JSON YRC）+ 时间轴健全性（15 项对拍字节级一致）
- [x] lyrics:get — QQ QRC（hex→3DES-ECB 自研位序逐字节一致 + flate2 zlib 解压接线;真机 rich:true 逐字）
- [x] lyrics:get — 聚合层（网易云精确 ID / QQ 原生 / QQ·酷狗经网易云搜索匹配 + 逐字补齐来源 1/2 + 200 条缓存;三条路径真机通过）
- [~] lyrics:get — QQ 跨平台找词 findQqRichLyrics（等 QQ 搜索接入）/ B站 AI 字幕（P2 后续）
- [ ] lyrics:get — 汽水歌词（P5）
- [ ] lyrics:setSongOffset（P3 曲库写入）

## P3 曲库/导入/登录
- [x] store 模块（library.json 原子写 + 300ms 防抖 + 102 键默认设置内嵌 + 退出强制 flush）
- [x] library:* 20 命令 + playback:saveResume + lyrics:setSongOffset（真机：白名单拒绝注入、收藏切换、歌单创建、搜索历史、歌词偏移全通）
- [x] 收藏页/设置页 UI 解锁（真机 7 行收藏 + 设置完整渲染,不再卡加载圈）
- [x] B站评论 gRPC 真机（total 23）+ 歌词 B站 AI 字幕 hook 解耦接入
- [x] Web Audio 真机（AudioContext + 频谱 128bin 真实能量）+ mediaSession metadata
- [ ] 凭据加密（keyring）+ 平台导入 + 登录流程
- [x] secrets：keyring(Windows 凭据管理器,cmdkey 验证持久化)+ 旧 enc: DPAPI 归档迁移(明确告知需重登一次)
- [ ] app:backupCreate / appRestoreBackup（tar→zip crate + 回滚 + relaunch）
- [x] bili:favFolders/favPage/historyPage/importFav/importHistory(未登录优雅返回)
- [x] netease:userPlaylists/importPlaylist(正常);scrobble/playRecord 待 P5
- [x] qq:userPlaylists/importPlaylist(未登录优雅报错);上报待 P5
- [x] kugou:userPlaylists/importPlaylist（Rs/Bs 签名逐字节对拍一致）
- [x] qishui:7 命令（Rust 重实现 3.5k 行;CSR/DER/ECDSA 签名被真实服务接受;搜索/歌单/艺人/feed 真机通过）
- [x] playlist:importByLink（23 个 URL 对拍字节一致,含 6 种短链 + 4 种拒绝用例）
- [x] library:syncPlaylist（computeSyncPlan 12 用例对拍一致,保留手动加入歌曲）
- [x] auth B站：QR 真机出码(3.7KB PNG)+轮询/CookieLogin/Logout;**WebLogin 内嵌窗已实装**
- [x] auth 网易：QR 真机出码 + 验证码/密码登录链路(真机 -462/405 证明加密与会话接通);风控验证窗待接
- [x] auth QQ：Logout 已实装;**WebLogin 内嵌窗已实装**(QQ互联/微信 OAuth 二选一,判据 qm_keyst)
- [x] auth 酷狗：QR 真机出码 + Bs 签名逐字节对拍 + 设备 mid 管理 + Logout
- [x] 登录窗 cookie 采集（webview2-com `ICoreWebView2CookieManager`,含 HttpOnly;
  bili/netease/qq 三通道 + 网易云 -462 风控验证窗全部接通,见 `src/weblogin.rs`）
- [ ] 登出清除站点数据

## P4 窗口/系统集成
- [x] 悬浮歌词窗（透明/置顶/skipTaskbar/120ms 光标轮询 + 锁定热区穿透 + fitWidth + 位置记忆 + #float 路由,真机创建并渲染）
- [x] float:* 11 条命令接线（show/state/control/openMain/setBounds/fitWidth/resetBounds/menu*）
- [d] 关键坑:WebView2 同用户数据目录只允许一个环境 → 多窗口必须共享同一 additionalBrowserArgs（否则 HRESULT 0x8007139F）
- [ ] 悬浮设置菜单窗（300×352 + 1200ms 离开自动关）+ float:menu* 事件组
- [ ] float:show/state/control/openMain/setBounds/fitWidth/resetBounds
- [ ] 托盘（首 hide 时创建、菜单、click 唤回）
- [ ] close-behavior 状态机（quit/tray/ask + window:closeAsk/closeDecide）
- [ ] window:minimize/maximizeToggle/close/toggleFullscreen/isFullscreen/setFullscreen
- [x] Mica/Acrylic（window-vibrancy）+ windowSetEffect（真机三档切换 + 浅色半透视觉确认）
- [x] 托盘（打开主窗口/退出/左键唤回）+ single-instance（二次启动聚焦）
- [x] close-ask 状态机（quit/tray/ask + window:closeAsk 事件 + closeDecide）
- [ ] 主题联动（set_theme light/dark/system）
- [x] download:7 命令 + 3 并发队列 + 空闲60s超时 + dl:update 进度事件 + 同名唯一命名 + stale 收尾（真机:B站歌下载落盘 52%→100% 完整事件流）
- [ ] single-instance（二次启动聚焦）
- [ ] disguise:*（COM lnk + PrivateExtractIcons + PNG→ICO，去掉 PowerShell）
- [x] app:checkUpdate（GitHub Releases 语义比较,真机"已最新"判定正确;8s 超时）
- [x] app:clearCache（真机释放 610MB）/ openCacheDir / relaunch / factoryReset
- [x] app:pickLocalAudio / pickLyricFile（tauri-plugin-dialog 文件选择）
- [ ] app:copy（剪贴板插件）/ update:available 启动推送
- [ ] settings:pickImage + registerLocalPath 白名单副作用

## P5 长尾/验收
- [x] 听歌识别：WASAPI loopback 采集 → 16k WAV → AudD（真机验证:440Hz 测试音 peak 0.3662/RMS 0.2589 与理论值一致）
- [x] desktopSources 兼容返回（单虚拟 loopback 源）
- [x] token 存 keyring;未配置时给出与 TS 相同的引导文案
- [x] 汽水 Rust 重实现（32 测试,7 项真机:搜索30条/45个场景/艺人1735首/游标分页不重复/QR 出码/CSR 被接受）
- [ ] parity 全清单勾完 + CDP 回归（歌手页/百科/动效/悬浮词/五平台播放）
- [x] NSIS 安装包（tauri bundler,9.84 MiB）+ v2.0.0-alpha.1 release
  ⚠️ 必须用 `tauri build`;`cargo build --release` 的裸二进制指向 devUrl 打不开页面
- [ ] 移除 Electron 残留（src/main、src/preload、electron 依赖、旧构建配置）

## 渲染层适配点（最小集）
- [ ] lib/api.ts：window.api → Tauri invoke/listen（唯一大改，其余 100+ 文件零改动）
- [ ] App.tsx:334 拖拽区 → data-tauri-drag-region
- [ ] recognize.ts：loopback 改走 Rust 命令
- [ ] index.html CSP：+ ipc:// http://ipc.localhost connect-src
- [ ] vite.config.ts（root src/renderer、base ./、alias @shared/@renderer）

## 已知差异（拟）
- [d] appVersion.electron 字段 → 返回引擎标识 "tauri"
- [d] 登录分区（persist:bili-login 等）→ WebView2 单 UDF + cookie 管理器定向清除
- [d] macOS vibrancy 保持可编译，不承诺实测（本机 Windows）

## 本轮修复（v2.0.0-alpha.1）

用户反馈「哔哩哔哩无法搜索、网易云搜不了、很多功能与原版有差异」的逐项结论：

- [x] **api:biliSearch 返回值形状** — 曾被包成 `{ok,data}`,但 `DesktopApi` 声明
  `Promise<Song[]>`;渲染层 `.filter()` 对对象调用直接抛异常 → 改回裸数组
- [x] **tsconfig.node.json 缺失** — 根 tsconfig 仍引用它,导致 `tauri build`
  的前端打包 500(源码无法构建)→ 已补回
- [x] **网易云 -462 静默吞掉** — 服务端风控原先被转成 `{songs:[],total:0}`,
  用户只看到「无结果」→ 改为明确报错(46ms 返回,不阻塞)。
  验证窗只用于登录流程(与 Electron 原版一致),**不进搜索路径**
- [x] **18 个 P0 桩全部实装** — songDetail(`src/song_detail.rs` 逐字段复刻)、
  pages:get、backupCreate/restoreBackup(`src/backup.rs`,zip 与旧版互通)、
  搜索类、播放上报、快捷方式伪装
- [x] **内嵌网页登录** — `src/weblogin.rs`,WebView2 CookieManager 采 HttpOnly
  cookie(SESSDATA / MUSIC_U / qm_keyst 都是 HttpOnly,`document.cookie` 读不到)

### 验收

- Rust 测试 285 通过 / 0 失败 / 8 ignored(需外网的诊断探针)
- `tsc --noEmit` 零错误
- 全 API 冒烟(75 方法):0 个 stub、0 处抛异常
  剩余 ok:false 均为真实状态(风控 / 未登录 / 歌单失效)
- 发布版启动截图确认界面完整渲染,日志无 panic

### 踩过的坑(供后续参考)

- 在 async 命令里调 `tauri::async_runtime::block_on` → `runtime within runtime` panic。
  同步命令(Tauri 放线程池)+ 独立阻塞线程跑登录轮询是正确形态。
- `with_webview` 闭包在 UI 线程执行,而 `GetCookies` 回调也由 UI 线程派发,
  闭包内阻塞等待必然死锁 → 闭包只发请求,在闭包外轮询共享缓冲。

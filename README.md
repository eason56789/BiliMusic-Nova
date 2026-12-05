# BiliMusic Nova

基于 **Rust (Tauri 2)** 重构的五平台聚合音乐播放器，客户端覆盖
**哔哩哔哩 / 网易云音乐 / QQ 音乐 / 酷狗音乐 / 汽水音乐**。
前端沿用 Fluent UI (React)，后端为纯 Rust 实现。

> 仅供学习交流，音频资源来自各平台公开接口，请支持正版。

## 技术架构

| 层 | 实现 |
|---|---|
| 后端 | Rust + Tauri 2（Windows WebView2） |
| 前端 | React 18 + Fluent UI v9 + zustand |
| 音频 | Web Audio（10 段 EQ / 变调 worklet / 频谱）+ 自定义 `bmedia://` 流协议 |
| 可视化 | PIXI 8（WebGL2）+ three.js |
| 凭据 | Windows 凭据管理器（keyring） |

**相对 Electron 版**：安装包 120MB → **9.3MB**，主进程内存 ~150MB → **~46MB**。

## 功能

### 搜索与内容
- 五平台搜索（歌曲 / 歌单 / 歌手），平台间可自由切换
- 排行榜：网易云、B站、酷狗（30 分钟缓存）
- 歌曲百科：曲风语种、BPM、获奖记录、创作团队、相似歌曲、相关歌单
- 歌曲评论：网易云 + B站，支持热度/时间排序与混合展示
- 跨平台原曲匹配（同名曲按艺人 + 时长评分）

### 播放
- 全屏播放页、逐字歌词（网易云 YRC / QQ QRC / B站 AI 字幕）
- 19 款歌词排版样式（群唱、莫奈、钟摆、绘光、花火、雾笺、诗节、镜台、町景等）
- 10 段均衡器、倍速、变调（独立于倍速）
- 更换音源（保留标题/封面/歌词，仅换音频流）
- 媒体键支持（SMTC）

### 桌面特性
- Mica / 亚克力窗口材质
- 悬浮歌词窗（置顶、鼠标穿透锁定、歌词过长自动加宽）
- 托盘常驻、后台播放、单实例
- 下载管理（3 并发、实时进度、自动唯一命名）
- 听歌识别（WASAPI loopback 抓取系统声音 → AudD）
- 歌单导入（链接粘贴 / 短链解析 / 五平台账号导入）
- 登录：三平台扫码、网易云验证码/密码、B站 Cookie 粘贴
- 备份恢复、缓存清理、出厂重置

## 开发

```bash
npm install

# 开发（前端 vite + Rust，带调试端口）
npm run dev:tauri

# 构建安装包
npm run bundle:win
```

需要：Node 18+、Rust（MSVC toolchain）、WebView2 运行时。

> 构建必须用 MSVC 工具链：
> `cargo +stable-x86_64-pc-windows-msvc build`

## 测试

```bash
cd src-tauri
cargo +stable-x86_64-pc-windows-msvc test
```

245 项测试，含加密对拍（网易云 weapi/eapi、B站 WBI、QQ QRC 3DES、酷狗 Bs/Rs、
汽水 CSR 与签名）与真机联调。

## 目录

```
src/renderer/      前端（React + Fluent UI）
src/shared/        前后端共享类型（DesktopApi 契约）
src-tauri/         Rust 后端
  src/api/         五平台客户端 + 加密 + 登录 + 导入
  src/media/       bmedia 协议 + 音频缓存 + 取流编排
  src/store.rs     曲库持久化
  src/float.rs     悬浮歌词窗
  src/downloads.rs 下载引擎
docs/tauri-parity.md  功能对照清单
```

## 许可

MIT

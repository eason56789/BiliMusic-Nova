//! 快捷方式伪装(Rust 移植自 Electron `src/main/disguise.ts`)。
//!
//! 在桌面生成一个图标/名称看起来像别的程序的快捷方式,双击后启动本应用。
//! 图标优先从本机已安装的同名程序里取(最像),没装则用随包分发的官方图标,
//! 两者都没有时按品牌色画一个占位。
//!
//! 实现方式与 TS 一致:生成带 UTF-8 BOM 的 `.ps1`,用
//! `powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File` 执行。
//! (PowerShell 5.1 只有看到 BOM 才会按 UTF-8 解析中文;不把参数拼进命令行,
//! 避免系统 ANSI 码页转码导致中文路径偶发失败。)
//!
//! `.lnk` 由 `WScript.Shell` COM 创建,exe 图标由 `PrivateExtractIcons` P/Invoke 提取,
//! 占位图标由 `System.Drawing` 绘制——全部沿用 TS 脚本,不引入 `windows` crate。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde_json::{json, Value};

/// 伪装目标预设(TS `DisguisePreset`,资源字段不下发给渲染层)。
pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    /// 内置官方图标文件名(resources/disguise/*.png)
    pub bundled_icon: &'static str,
    /// 可能的安装路径:找到就用它 exe 里的真实图标(比内置的更新)
    pub exe_candidates: Vec<PathBuf>,
    /// 描述(资源管理器悬停提示)
    pub description: &'static str,
}

fn env_path(key: &str, fallback: &str) -> PathBuf {
    let value = std::env::var(key).unwrap_or_else(|_| fallback.to_string());
    if value.is_empty() {
        PathBuf::from(fallback)
    } else {
        PathBuf::from(value)
    }
}

/// 全部预设(TS `PRESETS`,顺序一致)。
pub fn preset_list() -> Vec<Preset> {
    let pf = env_path("ProgramFiles", r"C:\Program Files");
    let pf86 = env_path("ProgramFiles(x86)", r"C:\Program Files (x86)");
    let local = env_path("LOCALAPPDATA", "");

    let j = |base: &Path, parts: &[&str]| {
        let mut p = base.to_path_buf();
        for part in parts {
            p.push(part);
        }
        p
    };

    vec![
        Preset {
            id: "wechat",
            name: "微信",
            bundled_icon: "wechat.png",
            exe_candidates: vec![
                j(&pf, &["Tencent", "Weixin", "Weixin.exe"]),
                j(&pf, &["Tencent", "WeChat", "WeChat.exe"]),
                j(&pf86, &["Tencent", "WeChat", "WeChat.exe"]),
            ],
            description: "微信",
        },
        Preset {
            id: "qq",
            name: "QQ",
            bundled_icon: "qq.png",
            exe_candidates: vec![
                j(&pf, &["Tencent", "QQNT", "QQ.exe"]),
                j(&pf86, &["Tencent", "QQNT", "QQ.exe"]),
                j(&pf86, &["Tencent", "QQ", "Bin", "QQ.exe"]),
            ],
            description: "QQ",
        },
        Preset {
            id: "seewo",
            name: "希沃白板",
            bundled_icon: "seewo.png",
            exe_candidates: vec![
                j(&pf86, &["Seewo", "EasiNote5", "EasiNote.exe"]),
                j(&pf, &["Seewo", "EasiNote5", "EasiNote.exe"]),
                j(&local, &["Seewo", "EasiNote5", "EasiNote.exe"]),
            ],
            description: "希沃白板 5",
        },
        Preset {
            id: "dingtalk",
            name: "钉钉",
            bundled_icon: "dingtalk.png",
            exe_candidates: vec![
                j(&local, &["DingTalk", "main", "current", "DingTalk.exe"]),
                j(&pf86, &["DingDing", "main", "current", "DingTalk.exe"]),
            ],
            description: "钉钉",
        },
        Preset {
            id: "chaoxing",
            name: "学习通",
            bundled_icon: "chaoxing.png",
            exe_candidates: vec![
                j(&pf86, &["Chaoxing", "StudyX", "StudyX.exe"]),
                j(&local, &["Chaoxing", "StudyX", "StudyX.exe"]),
            ],
            description: "超星学习通",
        },
        Preset {
            id: "netease",
            name: "网易云音乐",
            bundled_icon: "netease.png",
            exe_candidates: vec![
                j(&local, &["Programs", "Netease", "cloudmusic", "cloudmusic.exe"]),
                j(&pf86, &["Netease", "cloudmusic", "cloudmusic.exe"]),
            ],
            description: "网易云音乐",
        },
        Preset {
            id: "kugou",
            name: "酷狗音乐",
            bundled_icon: "kugou.png",
            exe_candidates: vec![
                j(&pf86, &["Kugou", "KGMusic", "KuGou.exe"]),
                j(&local, &["Programs", "Kugou", "KGMusic", "KuGou.exe"]),
            ],
            description: "酷狗音乐",
        },
    ]
}

/// TS `getPreset`。
pub fn find_preset(id: &str) -> Option<Preset> {
    if id.is_empty() {
        return None;
    }
    preset_list().into_iter().find(|p| p.id == id)
}

/// 渲染层预设列表(TS `disguise:presets` 的 `{id,name,description}[]`)。
pub fn presets_payload() -> Value {
    Value::Array(
        preset_list()
            .iter()
            .map(|p| {
                json!({
                    "id": p.id,
                    "name": p.name,
                    "description": p.description,
                })
            })
            .collect(),
    )
}

// ============ PowerShell 脚本(TS disguise.ts 原样) ============

/// 从 exe 资源里取 256px 图标另存为 PNG。
/// 类型名必须全限定(`System.Drawing.Icon`),否则 Add-Type 编译报"未找到 Icon"。
const EXTRACT_PS: &str = r##"$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type -ReferencedAssemblies 'System.Drawing' -TypeDefinition @'
using System;
using System.Drawing;
using System.Runtime.InteropServices;
public class BmIconFetch {
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  static extern uint PrivateExtractIcons(string file, int index, int cx, int cy, IntPtr[] icons, uint[] ids, uint count, uint flags);
  [DllImport("user32.dll")]
  static extern bool DestroyIcon(IntPtr h);
  public static bool Save(string path, int size, string outPath) {
    IntPtr[] h = new IntPtr[1];
    uint[] ids = new uint[1];
    uint n = PrivateExtractIcons(path, 0, size, size, h, ids, 1, 0);
    if (n == 0 || h[0] == IntPtr.Zero) return false;
    using (System.Drawing.Icon ico = System.Drawing.Icon.FromHandle(h[0])) {
      using (System.Drawing.Bitmap bmp = ico.ToBitmap()) {
        bmp.Save(outPath, System.Drawing.Imaging.ImageFormat.Png);
      }
    }
    DestroyIcon(h[0]);
    return true;
  }
}
'@
if ([BmIconFetch]::Save($Exe, 256, $Out)) { exit 0 }
if ([BmIconFetch]::Save($Exe, 128, $Out)) { exit 0 }
$ico = [System.Drawing.Icon]::ExtractAssociatedIcon($Exe)
if ($ico -eq $null) { exit 2 }
$bmp = $ico.ToBitmap()
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()
$ico.Dispose()
"##;

/// 没装对应程序时的占位图:品牌色圆角方块 + 一个字。
const DRAW_PS: &str = r##"$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$size = 256
$bmp = New-Object System.Drawing.Bitmap($size, $size)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
$g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit
$g.Clear([System.Drawing.Color]::Transparent)
$brush = New-Object System.Drawing.SolidBrush ([System.Drawing.ColorTranslator]::FromHtml($Color))
$path = New-Object System.Drawing.Drawing2D.GraphicsPath
$r = 58
$path.AddArc(0, 0, $r, $r, 180, 90)
$path.AddArc($size - $r, 0, $r, $r, 270, 90)
$path.AddArc($size - $r, $size - $r, $r, $r, 0, 90)
$path.AddArc(0, $size - $r, $r, $r, 90, 90)
$path.CloseFigure()
$g.FillPath($brush, $path)
$font = New-Object System.Drawing.Font('Microsoft YaHei', 118, [System.Drawing.FontStyle]::Bold, [System.Drawing.GraphicsUnit]::Pixel)
$fmt = New-Object System.Drawing.StringFormat
$fmt.Alignment = [System.Drawing.StringAlignment]::Center
$fmt.LineAlignment = [System.Drawing.StringAlignment]::Center
$white = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::White)
$rect = New-Object System.Drawing.RectangleF(0, 0, $size, $size)
$g.DrawString($Text, $font, $white, $rect, $fmt)
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose()
$bmp.Dispose()
"##;

/// 创建 `.lnk`(WScript.Shell COM)。
const SHORTCUT_PS: &str = r##"$ErrorActionPreference = 'Stop'
$shell = New-Object -ComObject WScript.Shell
$sc = $shell.CreateShortcut($Lnk)
$sc.TargetPath = $Target
if ($ExtraArgs -ne '') { $sc.Arguments = $ExtraArgs }
if ($Icon -ne '') { $sc.IconLocation = $Icon }
if ($WorkDir -ne '') { $sc.WorkingDirectory = $WorkDir }
if ($Desc -ne '') { $sc.Description = $Desc }
$sc.Save()
"##;

/// 生成并执行 `.ps1`(见模块头说明)。
fn run_ps1(name: &str, body: &str, vars: &[(&str, String)]) -> Result<(), String> {    let dir = std::env::temp_dir().join("bm-disguise");
    fs::create_dir_all(&dir).map_err(|e| format!("创建临时目录失败: {e}"))?;
    // 文件名必须唯一:同时生成多个预设时,同名脚本会被另一路调用的清理逻辑删掉
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let file = dir.join(format!(
        "{name}-{}-{unique}-{}.ps1",
        std::process::id(),
        rand::random::<u32>()
    ));
    let mut content = String::from("\u{FEFF}");
    for (k, v) in vars {
        content.push('$');
        content.push_str(k);
        content.push_str(" = '");
        content.push_str(&v.replace('\'', "''"));
        content.push_str("'\n");
    }
    content.push_str(body);
    fs::write(&file, content).map_err(|e| format!("写入脚本失败: {e}"))?;

    let mut cmd = Command::new("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
    ])
    .arg(&file)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW:不弹控制台窗口(等价 TS `windowsHide: true`)
        cmd.creation_flags(0x0800_0000);
    }

    let mut child = cmd.spawn().map_err(|e| format!("启动 PowerShell 失败: {e}"))?;
    let started = SystemTime::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed().map(|d| d > Duration::from_secs(30)).unwrap_or(false) {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = fs::remove_file(&file);
                    return Err("PowerShell 脚本超时".to_string());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = fs::remove_file(&file);
                return Err(format!("等待 PowerShell 失败: {e}"));
            }
        }
    };
    let _ = fs::remove_file(&file);
    if !status.success() {
        return Err(format!("PowerShell 退出码 {:?}", status.code()));
    }
    Ok(())
}

// ============ 图标生成 ============

/// PNG → ICO(PNG 压缩单条目;宽高写 0 表示 256)。TS `pngToIco`。
pub fn png_to_ico(png: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(22 + png.len());
    out.extend_from_slice(&[0, 0]); // reserved
    out.extend_from_slice(&[1, 0]); // type = icon
    out.extend_from_slice(&[1, 0]); // count = 1
    out.extend_from_slice(&[0, 0, 0, 0]); // width/height 0 = 256
    out.extend_from_slice(&[1, 0]); // planes
    out.extend_from_slice(&[32, 0]); // bit count
    out.extend_from_slice(&(png.len() as u32).to_le_bytes()); // bytes in resource
    out.extend_from_slice(&22u32.to_le_bytes()); // image offset
    out.extend_from_slice(png);
    out
}

/// 内置官方图标路径。打包后落在 resource_dir,开发态在仓库根 `resources/disguise`。
fn bundled_icon_path(file: &str, resources_dir: Option<&Path>, exe_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = resources_dir {
        candidates.push(dir.join("disguise").join(file));
        candidates.push(dir.join(file));
    }
    // 开发态:cargo run 时 CARGO_MANIFEST_DIR 指向 src-tauri(仅 debug 构建,
    // 避免把构建机绝对路径带进发布二进制)
    #[cfg(debug_assertions)]
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("resources")
            .join("disguise")
            .join(file),
    );
    if let Some(dir) = exe_dir {
        candidates.push(dir.join("resources").join("disguise").join(file));
        if let Some(parent) = dir.parent() {
            candidates.push(parent.join("resources").join("disguise").join(file));
            if let Some(grand) = parent.parent() {
                candidates.push(grand.join("resources").join("disguise").join(file));
            }
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

pub struct EnsuredIcon {
    pub preset_id: String,
    pub ico_path: PathBuf,
    pub png_path: PathBuf,
    pub source: &'static str,
}

/// 生成(或复用)某个预设的图标文件,返回 ICO 路径(TS `ensureIcon`)。
pub fn ensure_icon(
    preset_id: &str,
    icons_dir: &Path,
    resources_dir: Option<&Path>,
    exe_dir: Option<&Path>,
) -> Result<EnsuredIcon, String> {
    let preset = find_preset(preset_id).ok_or_else(|| format!("未知的伪装目标:{preset_id}"))?;
    fs::create_dir_all(icons_dir).map_err(|e| format!("创建图标目录失败: {e}"))?;
    let png_path = icons_dir.join(format!("{}.png", preset.id));
    let ico_path = icons_dir.join(format!("{}.ico", preset.id));
    let mark_path = icons_dir.join(format!("{}.src", preset.id));

    // 已生成过就直接复用(标记文件记录来源)
    if png_path.is_file() && ico_path.is_file() && mark_path.is_file() {
        let src = fs::read_to_string(&mark_path).unwrap_or_default();
        let source = match src.trim() {
            "exe" => "exe",
            "drawn" => "drawn",
            _ => "bundled",
        };
        return Ok(EnsuredIcon {
            preset_id: preset.id.to_string(),
            ico_path,
            png_path,
            source,
        });
    }

    let mut source = "drawn";

    // 1) 本机装了该程序:用 exe 里的图标
    if let Some(real_exe) = preset.exe_candidates.iter().find(|p| p.is_file()) {
        let exe_arg = real_exe.to_string_lossy().to_string();
        let out_arg = png_path.to_string_lossy().to_string();
        let vars = [("Exe", exe_arg), ("Out", out_arg)];
        if run_ps1("extract-icon", EXTRACT_PS, &vars).is_ok() && png_path.is_file() {
            source = "exe";
        }
    }

    // 2) 没装:用随包分发的官方图标
    if source != "exe" {
        if let Some(bundled) = bundled_icon_path(preset.bundled_icon, resources_dir, exe_dir) {
            if fs::copy(&bundled, &png_path).is_ok() {
                source = "bundled";
            }
        }
    }

    // 3) 两者都没有:画一个占位
    if source == "drawn" || !png_path.is_file() {
        let initial = preset
            .name
            .chars()
            .next()
            .map(|c| c.to_string())
            .unwrap_or_default();
        let out_arg = png_path.to_string_lossy().to_string();
        let vars = [
            ("Out", out_arg),
            ("Color", "#5b6b7c".to_string()),
            ("Text", initial),
        ];
        run_ps1("draw-icon", DRAW_PS, &vars)?;
        source = "drawn";
    }

    let png = fs::read(&png_path).map_err(|e| format!("读取图标失败: {e}"))?;
    fs::write(&ico_path, png_to_ico(&png)).map_err(|e| format!("写入 ICO 失败: {e}"))?;
    let _ = fs::write(&mark_path, source);
    Ok(EnsuredIcon {
        preset_id: preset.id.to_string(),
        ico_path,
        png_path,
        source,
    })
}

/// 预设图标的 data URL(设置页预览用;失败返回空串,等价 TS `iconDataUrl`)。
pub fn icon_data_url(
    preset_id: &str,
    icons_dir: &Path,
    resources_dir: Option<&Path>,
    exe_dir: Option<&Path>,
) -> String {
    match ensure_icon(preset_id, icons_dir, resources_dir, exe_dir) {
        Ok(icon) => match fs::read(&icon.png_path) {
            Ok(png) => format!("data:image/png;base64,{}", BASE64.encode(png)),
            Err(_) => String::new(),
        },
        Err(_) => String::new(),
    }
}

// ============ 快捷方式 ============

/// 在桌面创建快捷方式。目标始终是本应用 exe:双击后启动的还是 BiliMusic,
/// 只是外观像所选程序(TS `createShortcut`)。
///
/// 返回 `(lnk 路径, 去掉非法字符后的名称)`。
pub fn create_shortcut(
    preset_id: &str,
    custom_name: Option<&str>,
    icons_dir: &Path,
    resources_dir: Option<&Path>,
    exe_dir: Option<&Path>,
    desktop_dir: &Path,
    target_exe: &Path,
    work_dir: &Path,
) -> Result<(PathBuf, String), String> {
    let preset = find_preset(preset_id).ok_or_else(|| "未知的伪装目标".to_string())?;
    let icon = ensure_icon(preset_id, icons_dir, resources_dir, exe_dir)?;
    let name = custom_name.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(preset.name);
    let safe: String = name
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let safe = {
        let trimmed = safe.trim();
        if trimmed.is_empty() { "快捷方式".to_string() } else { trimmed.to_string() }
    };
    let lnk = desktop_dir.join(format!("{safe}.lnk"));

    let lnk_arg = lnk.to_string_lossy().to_string();
    let target_arg = target_exe.to_string_lossy().to_string();
    let icon_arg = icon.ico_path.to_string_lossy().to_string();
    let work_arg = work_dir.to_string_lossy().to_string();
    let vars = [
        ("Lnk", lnk_arg),
        ("Target", target_arg),
        ("ExtraArgs", String::new()),
        ("Icon", icon_arg),
        ("WorkDir", work_arg),
        ("Desc", preset.description.to_string()),
    ];
    run_ps1("make-lnk", SHORTCUT_PS, &vars)?;
    if !lnk.is_file() {
        return Err("快捷方式创建失败(可能被杀毒软件拦截)".to_string());
    }
    Ok((lnk, safe))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_stable_and_unique() {
        let list = preset_list();
        assert!(list.len() >= 7);
        let mut ids: Vec<&str> = list.iter().map(|p| p.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), list.len(), "预设 id 必须唯一");
        assert!(find_preset("wechat").is_some());
        assert!(find_preset("nope").is_none());
    }

    #[test]
    fn png_to_ico_sets_header_and_offsets() {
        let ico = png_to_ico(&[1, 2, 3, 4]);
        assert_eq!(ico.len(), 22 + 4);
        assert_eq!(&ico[0..4], &[0, 0, 1, 0]);
        assert_eq!(ico[4], 1, "one image entry");
        assert_eq!(&ico[8..10], &[0, 0], "0x0 means 256");
        assert_eq!(&ico[14..18], &[4, 0, 0, 0], "png length little-endian");
        assert_eq!(&ico[18..22], &[22, 0, 0, 0], "image offset");
        assert_eq!(&ico[22..], &[1, 2, 3, 4]);
    }
}

//! 播放记录上报 / 快捷方式伪装的集成测试。
//!
//! 覆盖范围:
//! - 伪装预设列表形状(`disguise::presets_payload`)非空且每项 id/name/description 齐全;
//! - 预设图标生成(`disguise::ensure_icon` / `icon_data_url`)产出 PNG/ICO 或 data URL;
//! - `pick_image_from` 把选中图片登记进 `bmedia://local` 白名单并原样返回路径;
//! - 四个上报函数(网易云打卡 / 网易云云端记录 / B站 heartbeat / QQ 最近播放)
//!   在未登录环境下**优雅失败**(返回 ok:false + error,不 panic、不发请求)。
//!
//! 说明:上报接口都要求登录态,这里只断言形状与降级行为;真实上报需真机登录。
//! 对话框无法在测试中驱动,故测 `pick_image_from` 这一纯逻辑分支。
//!
//! 运行:`cargo test --test report_disguise`(在 src-tauri/ 下)。

#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use bilimusic_lib::api::{bilibili, netease, qq_search};
use bilimusic_lib::{disguise, pick_image_from};
use serde_json::Value;

/// 临时目录(测试结束不清理会留在 %TEMP%,名称唯一避免互相覆盖)。
fn temp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "bm-report-disguise-{tag}-{}-{n}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn disguise_presets_are_non_empty_and_shaped() {
    let payload = disguise::presets_payload();
    let list = payload.as_array().expect("presets 必须是数组");
    assert!(!list.is_empty(), "预设列表不能为空");
    for preset in list {
        for key in ["id", "name", "description"] {
            let v = preset
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default();
            assert!(!v.is_empty(), "预设 {preset:?} 缺少 {key}");
        }
    }
    // 渲染层的下拉框默认选 wechat,必须存在
    assert!(list
        .iter()
        .any(|p| p.get("id").and_then(Value::as_str) == Some("wechat")));
}

#[test]
fn disguise_icon_returns_data_url_or_icon_file() {
    // 仓库内 resources/disguise/*.png 随包分发:不依赖本机安装对应程序,
    // 也不应触发 PowerShell(exe 候选路径在本机通常不存在)。
    let icons_dir = temp_dir("icons");
    let icon = disguise::ensure_icon("wechat", &icons_dir, None, None)
        .expect("wechat 预设图标应生成成功");
    assert!(icon.png_path.is_file(), "PNG 未生成: {:?}", icon.png_path);
    assert!(icon.ico_path.is_file(), "ICO 未生成: {:?}", icon.ico_path);
    let png = std::fs::read(&icon.png_path).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "不是 PNG 文件");
    let ico = std::fs::read(&icon.ico_path).unwrap();
    assert_eq!(&ico[4..6], &[1, 0], "ICO 类型字段应为 1");

    let url = disguise::icon_data_url("wechat", &icons_dir, None, None);
    assert!(
        url.starts_with("data:image/png;base64,"),
        "icon data URL 形状异常: {url}"
    );
    assert!(url.len() > "data:image/png;base64,".len() + 16);

    // 未知预设:不 panic,返回空串(TS iconDataUrl 的 catch 分支)
    assert_eq!(disguise::icon_data_url("nope", &icons_dir, None, None), "");

    let _ = std::fs::remove_dir_all(&icons_dir);
}

/// 端到端验证 PowerShell + WScript.Shell COM 的 .lnk 生成(不真的放到桌面:
/// 用临时目录代替 desktop_dir)。Windows 以外跳过。
#[cfg(windows)]
#[test]
fn disguise_create_shortcut_writes_lnk_via_powershell() {
    let icons_dir = temp_dir("lnk-icons");
    let desktop_dir = temp_dir("lnk-desktop");
    let target_exe = std::env::var("COMSPEC")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"C:\Windows\System32\cmd.exe"));
    let work_dir = std::env::temp_dir();

    let (lnk, name) = disguise::create_shortcut(
        "netease",
        Some("音乐"),
        &icons_dir,
        None,
        None,
        &desktop_dir,
        &target_exe,
        &work_dir,
    )
    .expect("快捷方式应创建成功");
    assert_eq!(name, "音乐");
    assert_eq!(lnk.file_name().unwrap(), "音乐.lnk");
    assert!(lnk.is_file(), ".lnk 未生成: {:?}", lnk);
    let size = std::fs::metadata(&lnk).unwrap().len();
    assert!(size > 0, ".lnk 为空文件");

    // 非法字符被剔除;纯非法名回落到「快捷方式」
    let (lnk2, name2) = disguise::create_shortcut(
        "wechat",
        Some(r#"a/b:c*?"<>|"#),
        &icons_dir,
        None,
        None,
        &desktop_dir,
        &target_exe,
        &work_dir,
    )
    .expect("非法字符名也应创建成功");
    assert_eq!(name2, "abc");
    assert!(lnk2.is_file());

    // 未知预设:直接报错,不建文件
    let err = disguise::create_shortcut(
        "nope",
        None,
        &icons_dir,
        None,
        None,
        &desktop_dir,
        &target_exe,
        &work_dir,
    );
    assert!(err.is_err());

    let _ = std::fs::remove_dir_all(&desktop_dir);
    let _ = std::fs::remove_dir_all(&icons_dir);
}

#[test]
fn pick_image_from_whitelists_and_returns_path() {
    let dir = temp_dir("pick");
    let file = dir.join("bg.png");
    std::fs::write(&file, b"\x89PNG\r\n\x1a\nfake").unwrap();

    let picked = pick_image_from(&file).expect("有效图片应返回路径");
    assert_eq!(picked, file.to_string_lossy());
    assert!(
        bilimusic_lib::media::cache::is_local_allowed(&picked),
        "选中的背景图必须进入 bmedia://local 白名单"
    );

    // 不存在的路径 / 目录:返回 None,且不登记
    assert!(pick_image_from(&dir.join("missing.png")).is_none());
    assert!(pick_image_from(&dir).is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn netease_scrobble_fails_gracefully_without_login() {
    let r = netease::scrobble(347230, 30).await;
    assert_eq!(r.get("ok").and_then(Value::as_bool), Some(false), "{r}");
    assert!(
        r.get("error").and_then(Value::as_str).is_some(),
        "未登录应带 error: {r}"
    );
}

#[tokio::test]
async fn netease_play_record_reports_not_logged_in() {
    let r = netease::get_play_record().await;
    assert_eq!(r.get("notLoggedIn").and_then(Value::as_bool), Some(true), "{r}");
    assert_eq!(
        r.get("songs").and_then(Value::as_array).map(|a| a.len()),
        Some(0),
        "{r}"
    );
}

#[tokio::test]
async fn qq_report_and_recent_play_fail_gracefully_without_login() {
    let report = qq_search::report_recently(102065756).await;
    assert_eq!(report.get("ok").and_then(Value::as_bool), Some(false), "{report}");
    assert!(
        report.get("error").and_then(Value::as_str).is_some(),
        "未登录应带 error: {report}"
    );

    let recent = qq_search::recent_play(50).await;
    assert_eq!(recent.get("ok").and_then(Value::as_bool), Some(false), "{recent}");
    assert_eq!(
        recent.get("notLoggedIn").and_then(Value::as_bool),
        Some(true),
        "{recent}"
    );
    assert_eq!(
        recent.get("songs").and_then(Value::as_array).map(|a| a.len()),
        Some(0),
        "{recent}"
    );
}

#[tokio::test]
async fn bili_report_watch_fails_gracefully_without_login() {
    let r = bilibili::report_watch("BV1xx411c7mD", 12345, 45).await;
    assert_eq!(r.get("ok").and_then(Value::as_bool), Some(false), "{r}");
    assert_eq!(
        r.get("error").and_then(Value::as_str),
        Some("未登录哔哩哔哩"),
        "{r}"
    );

    // 空 bvid/cid 且未登录:同样走未登录分支(与 TS 顺序一致)
    let bad = bilibili::report_watch("", 0, 0).await;
    assert_eq!(bad.get("ok").and_then(Value::as_bool), Some(false), "{bad}");
}

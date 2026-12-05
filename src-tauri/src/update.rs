//! 更新检查(Electron `src/main/update.ts` 移植)。
//!
//! GitHub Releases 语义比较:`update`(有新版本)/ `latest`(已最新)/ `error`(检查失败)。
//! 区分"没有新版本"与"没查到",渲染层才能如实提示。

use std::time::Duration;

use serde_json::{json, Value};

const OWNER: &str = "eason56789";
const REPO: &str = "Bilimusic-Desktop";
/// 当前版本(编译期取自 Cargo.toml,不写死)。
///
/// 写死的话每次发版都会忘记改:更新检查会拿旧版本号去比,已经是最新的用户
/// 仍会被提示"发现新版本"。
const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// 语义化版本比较:a>b 返回 1,a<b 返回 -1,相等 0(忽略 v 前缀与非数字后缀)。
pub fn compare_versions(a: &str, b: &str) -> i32 {
    let parse = |v: &str| -> Vec<i64> {
        v.trim_start_matches(['v', 'V'])
            .split(['.', '-', '+'])
            .map(|x| x.parse::<i64>().unwrap_or(0))
            .collect()
    };
    let (pa, pb) = (parse(a), parse(b));
    let len = pa.len().max(pb.len());
    for i in 0..len {
        let x = *pa.get(i).unwrap_or(&0);
        let y = *pb.get(i).unwrap_or(&0);
        if x > y {
            return 1;
        }
        if x < y {
            return -1;
        }
    }
    0
}

/// 检查更新(8s 超时)。返回 UpdateCheckResult 形状。
pub async fn check_update() -> Result<Value, String> {
    let client = crate::api::http::client();
    let resp = tokio::time::timeout(
        Duration::from_secs(8),
        client
            .get(format!(
                "https://api.github.com/repos/{OWNER}/{REPO}/releases/latest"
            ))
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "BiliMusic")
            .send(),
    )
    .await
    .map_err(|_| "网络请求超时".to_string())?
    .map_err(|e| format!("网络请求失败(可能无网络或无法访问 GitHub): {e}"))?;

    // 404 = 仓库还没有任何 release:当作"暂无新版本"
    if resp.status().as_u16() == 404 {
        return Ok(json!({ "status": "latest", "version": CURRENT }));
    }
    if !resp.status().is_success() {
        return Ok(json!({
            "status": "error",
            "message": format!("GitHub 返回 HTTP {}", resp.status().as_u16())
        }));
    }
    let text = resp.text().await.map_err(|e| e.to_string())?;
    let json_v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let tag = json_v.get("tag_name").and_then(Value::as_str).unwrap_or("");
    if tag.is_empty() {
        return Ok(json!({ "status": "latest", "version": CURRENT }));
    }
    if compare_versions(tag, CURRENT) <= 0 {
        return Ok(json!({ "status": "latest", "version": CURRENT }));
    }
    // 只认 .exe 安装包资产;没有就退回 release 页面
    let html_url = json_v
        .get("html_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let exe_url = json_v
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|assets| {
            assets.iter().find(|a| {
                a.get("name")
                    .and_then(Value::as_str)
                    .map(|n| n.to_ascii_lowercase().ends_with(".exe"))
                    .unwrap_or(false)
            })
        })
        .and_then(|a| a.get("browser_download_url"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let url = exe_url.unwrap_or_else(|| {
        if html_url.is_empty() {
            format!("https://github.com/{OWNER}/{REPO}/releases")
        } else {
            html_url
        }
    });
    Ok(json!({
        "status": "update",
        "info": {
            "version": tag.trim_start_matches(['v', 'V']),
            "url": url,
            "notes": json_v.get("body").and_then(Value::as_str).unwrap_or(""),
            "publishedAt": json_v.get("published_at").and_then(Value::as_str)
        }
    }))
}

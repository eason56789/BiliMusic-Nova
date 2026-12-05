//! 一次性诊断:网易云搜索接口在当前环境的原始返回。
//! 用于区分「代码缺陷」与「服务端风控」——不纳入常规回归(默认 ignore)。

use bilimusic_lib::api::netease;

#[tokio::test]
#[ignore = "需要外网;诊断用,手动 --ignored 运行"]
async fn probe_search_get_raw() {
    let json = netease::weapi_post_for_probe(
        "/search/get",
        r#"{"s":"周杰伦","type":"1","limit":"30","offset":"0"}"#,
    )
    .await
    .expect("weapi 请求失败");
    println!("code = {:?}", json.get("code"));
    println!("msg  = {:?}", json.get("message"));
    println!("keys = {:?}", json.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()));
    println!("result = {}", serde_json::to_string_pretty(json.get("result").unwrap_or(&serde_json::Value::Null)).unwrap_or_default().chars().take(600).collect::<String>());
    if let Some(r) = json.get("result") {
        println!("songCount = {:?}", r.get("songCount"));
        println!("songs_len = {:?}", r.get("songs").and_then(|s| s.as_array()).map(|a| a.len()));
    }
}

#[tokio::test]
#[ignore = "需要外网;诊断用"]
async fn probe_risk_control_state() {
    println!("risk_control_active = {}", netease::is_risk_control_active().await);
}

#[tokio::test]
#[ignore = "需要外网;诊断用"]
async fn probe_search_songs_structured() {
    match netease::search_songs("周杰伦", 30, 0).await {
        Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default().chars().take(800).collect::<String>()),
        Err(e) => println!("ERR: {}", e.0),
    }
}

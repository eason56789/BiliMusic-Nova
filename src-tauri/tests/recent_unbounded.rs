
use bilimusic_lib::store;
use serde_json::json;

#[test]
fn integration_add_recent_beyond_200() {
    let dir = std::env::temp_dir().join(format!("bm-recent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    store::init(dir.clone()).unwrap();
    for i in 0..250 {
        store::add_recent(&json!({ "id": format!("s-{i}"), "title": format!("t{i}") }));
    }
    let lib = store::get_library();
    let recent = lib.get("recentPlays").and_then(|v| v.as_array()).unwrap();
    assert_eq!(recent.len(), 250, "最近播放必须保留全部 250 条,实际 {}", recent.len());
    assert_eq!(recent[0]["song"]["id"], json!("s-249"));
    store::save_now();
    // 落盘后再读一次确认
    let text = std::fs::read_to_string(dir.join("library.json")).unwrap();
    let disk: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(disk.get("recentPlays").and_then(|v| v.as_array()).unwrap().len(), 250);
    let _ = std::fs::remove_dir_all(&dir);
}

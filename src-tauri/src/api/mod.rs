//! 平台 API 客户端层(P1/P2)。
//!
//! 已挂载于 lib.rs(`pub mod api;`),由 media/prepare.rs 与 commands.rs 调用。
//! 各模块与 TS 源文件的对应关系见各自模块头注释;对拍/联调测试在 src-tauri/tests/。
#![allow(dead_code)]

pub mod artist;
pub mod auth;
pub mod bilibili;
pub mod bilibili_grpc;
pub mod charts;
pub mod http;
pub mod importer;
pub mod kugou_login;
pub mod kugou_search;
pub mod kugou_url;
pub mod link_import;
pub mod lyrics;
pub mod matching;
pub mod netease;
pub mod netease_crypto;
pub mod netease_lyric;
pub mod qq_comments;
pub mod qq_lyrics;
pub mod qq_search;
pub mod qishui;
pub mod qishui_session;
pub mod qq_url;
pub mod recognize;
pub mod secrets;
pub mod song_hot;
pub mod sync_delta;
pub mod wbi;
pub mod wiki;

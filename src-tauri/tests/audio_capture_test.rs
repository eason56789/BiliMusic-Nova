//! 听歌识别采集侧测试:
//!
//! 1. `record_loopback(0.5)` 必须产出合法的 16kHz / 单声道 / 16-bit PCM WAV,
//!    且长度与时长相符(允许设备 init 失败的测试环境优雅跳过)。
//! 2. 若凭据管理器里配置了 AudD token,则把采到的声音真发一次 AudD 请求;
//!    未配置时打印说明并跳过(CI/无声环境不产生外部依赖与失败)。

use bilimusic_lib::audio_capture::{record_loopback, wav_peak_rms};
use bilimusic_lib::api::recognize;

/// 解析并校验 WAV 头,返回 (sample_rate, channels, bits, data_len)。
fn parse_wav_header(wav: &[u8]) -> (u32, u16, u16, u32) {
    assert!(wav.len() >= 44, "WAV 太短: {} 字节", wav.len());
    assert_eq!(&wav[0..4], b"RIFF", "缺少 RIFF 标识");
    assert_eq!(&wav[8..12], b"WAVE", "缺少 WAVE 标识");
    assert_eq!(&wav[12..16], b"fmt ", "缺少 fmt chunk");
    let fmt_size = u32::from_le_bytes([wav[16], wav[17], wav[18], wav[19]]);
    assert_eq!(fmt_size, 16, "fmt chunk 应为 16 字节(PCM)");
    let audio_format = u16::from_le_bytes([wav[20], wav[21]]);
    assert_eq!(audio_format, 1, "应为 PCM(1),实际 {audio_format}");
    let channels = u16::from_le_bytes([wav[22], wav[23]]);
    let sample_rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
    let byte_rate = u32::from_le_bytes([wav[28], wav[29], wav[30], wav[31]]);
    let block_align = u16::from_le_bytes([wav[32], wav[33]]);
    let bits = u16::from_le_bytes([wav[34], wav[35]]);
    assert_eq!(&wav[36..40], b"data", "缺少 data chunk");
    let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);

    // 交叉校验头部字段自洽
    assert_eq!(block_align, channels * bits / 8, "block_align 与声道/位深不符");
    assert_eq!(byte_rate, sample_rate * block_align as u32, "byte_rate 不符");
    assert_eq!(data_len as usize + 44, wav.len(), "data 长度与缓冲区不符");
    (sample_rate, channels, bits, data_len)
}

#[test]
fn record_loopback_returns_valid_wav() {
    let seconds = 0.5f32;
    let wav = match record_loopback(seconds) {
        Ok(w) => w,
        Err(e) => {
            // 无音频输出设备 / 测试环境不能初始化 WASAPI:按约定优雅跳过。
            eprintln!("skip: 当前环境无法采集系统回环声音: {e}");
            return;
        }
    };

    let (rate, channels, bits, data_len) = parse_wav_header(&wav);
    assert_eq!(rate, 16_000, "采样率应为 16000");
    assert_eq!(channels, 1, "应为单声道");
    assert_eq!(bits, 16, "应为 16-bit");
    assert_eq!(
        data_len as usize,
        (seconds as f64 * 16_000.0).round() as usize * 2,
        "data 长度应等于 0.5 秒 @16kHz/16bit"
    );
    assert!(wav.len() > 1000, "字节长度过小: {}", wav.len());

    let (peak, rms) = wav_peak_rms(&wav);
    println!(
        "record_loopback({seconds}s): {} 字节, data={} 字节, 峰值={peak:.4}, RMS={rms:.4}",
        wav.len(),
        data_len
    );
}

/// 只在配置了 AudD token 时跑的真实识别;否则跳过。
#[tokio::test]
async fn audd_live_recognize_if_token_configured() {
    let token = recognize::get_token();
    if token.trim().is_empty() {
        eprintln!(
            "skip: 未配置 AudD token(设置 → 听歌识别,或凭据管理器条目 songRecognizeToken),跳过真实识别测试"
        );
        return;
    }
    let wav = match record_loopback(2.0) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("skip: 无法采集系统回环声音: {e}");
            return;
        }
    };
    let (peak, rms) = wav_peak_rms(&wav);
    println!("采集完成: {} 字节, 峰值={peak:.4}, RMS={rms:.4}", wav.len());
    if peak < 0.005 {
        eprintln!("skip: 采集期间系统没有播放声音,跳过真实识别(需播放音乐)");
        return;
    }
    match recognize::recognize_wav(&wav).await {
        Ok(r) => {
            println!("AudD 识别结果: {r}");
            assert!(r.get("title").and_then(|v| v.as_str()).is_some(), "结果缺少 title");
        }
        Err(e) => {
            // 真实网络/服务错误打印出来,但不判红:避免外部服务波动导致本地测试失败。
            eprintln!("AudD 请求失败(环境/网络/服务原因,不判定测试失败): {e}");
        }
    }
}

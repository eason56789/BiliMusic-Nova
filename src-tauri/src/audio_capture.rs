//! 系统回环录音(WASAPI loopback)—— 听歌识别采集侧的 Tauri 替代实现。
//!
//! ## 与 Electron 的对应关系
//!
//! Electron 版 `src/renderer/src/lib/recognize.ts` 用
//! `desktopCapturer.getSources({types:['screen']})` +
//! `getUserMedia({audio:{mandatory:{chromeMediaSource:'desktop'}}})` 拿整段系统声音,
//! 再由 WebAudio 采样 8 秒、重采样到 16kHz 单声道、打包 WAV 传主进程。
//!
//! WebView2 没有 `desktopCapturer`,这条链路在 Tauri 下不可用。这里改为直接在 Rust 侧
//! 用 WASAPI 的回环模式采集「默认音频输出设备」正在播放的声音:
//!
//! 1. `get_default_device(&Direction::Render)` 取默认扬声器(渲染端点);
//! 2. 以该端点的 **render 方向** 申请 client,但用 `Direction::Capture` 初始化 ——
//!    `wasapi` crate 据此自动加上 `AUDCLNT_STREAMFLAGS_LOOPBACK`,即回环采集
//!    (拿到的就是这台机器所有程序混音后的输出);
//! 3. 按设备 mix format(通常是 48kHz / 32-bit float / 立体声)轮询读取 PCM;
//! 4. 下混为单声道 → **线性插值**重采样到 16kHz(足够 AudD 做指纹;
//!    不是带限重采样,高频会有轻微混叠,对识别没有实质影响)→ 16-bit PCM WAV。
//!
//! 采集在 `spawn_blocking` 里跑(见 `commands::api_recognize_audio`),不阻塞 UI 线程。
//!
//! ## 静音处理
//!
//! 回环在「系统完全没在放声音」时通常一个 packet 都不给。这里不直接报错,
//! 而是把缺的时长**补零**到目标长度(`record_loopback` 的返回值永远是完整时长的 WAV),
//! 由命令层用 [`wav_peak`] 判断是否真的没声音,再给出与 Electron 版一致的
//! 「没有检测到系统声音」提示 —— 这样也方便测试在无声环境里校验 WAV 头部。

use std::time::{Duration, Instant};

use wasapi::{get_default_device, initialize_mta, Direction, SampleType, StreamMode, WaveFormat};

/// 目标采样率(AudD 对 16kHz 单声道支持最好,与 Electron 版一致)。
const TARGET_RATE: usize = 16_000;

/// 采集一段系统回环声音,返回完整的 16kHz / 单声道 / 16-bit PCM WAV 字节。
///
/// - `seconds`: 目标时长,clamp 到 `[0.1, 30]` 秒;
/// - 失败(没有输出设备 / WASAPI 初始化失败等)返回可直接展示的中文错误。
///
/// 该函数是阻塞的,必须在 `spawn_blocking` 之类的后台线程里调用。
pub fn record_loopback(seconds: f32) -> Result<Vec<u8>, String> {
    let seconds = if seconds.is_finite() {
        seconds.clamp(0.1, 30.0)
    } else {
        8.0
    };
    let target_samples = (seconds as f64 * TARGET_RATE as f64).round() as usize;

    // COM:WASAPI 要求调用线程初始化 COM。tokio blocking 线程可能被复用,
    // S_FALSE(已初始化)也算成功;RPC_E_CHANGED_MODE(线程已是 STA)下 WASAPI 同样可用,
    // 因此这里只在明显失败时打日志、不中断。不在结束时 CoUninitialize ——
    // 线程可能被其他 tokio 任务复用,贸然反初始化会破坏别人的 COM 状态。
    let hr = initialize_mta();
    if hr.is_err() {
        eprintln!("[AudioCapture] initialize_mta 失败({hr:?}),继续尝试 WASAPI");
    }

    let (raw, mix_format) = capture_raw(seconds)?;
    let mono = decode_to_mono(&raw, &mix_format);
    let mut resampled = resample_linear(&mono, mix_format.get_samplespersec() as usize, TARGET_RATE);

    // 回环静默时可能一帧都没收到:补零到目标长度,保证 WAV 时长完整。
    if resampled.len() < target_samples {
        resampled.resize(target_samples, 0.0);
    } else {
        resampled.truncate(target_samples);
    }

    Ok(encode_wav(&resampled, TARGET_RATE))
}

/// 从默认渲染端点(扬声器)回环采集 `seconds` 秒的原始字节。
fn capture_raw(seconds: f32) -> Result<(Vec<u8>, WaveFormat), String> {
    let device = get_default_device(&Direction::Render)
        .map_err(|e| format!("没有找到音频输出设备(系统声音采集不可用): {e}"))?;
    let mut audio_client = device
        .get_iaudioclient()
        .map_err(|e| format!("初始化系统声音采集失败(IAudioClient): {e}"))?;

    // 回环必须用设备 mix format(共享模式下唯一保证被接受的格式)。
    let mix_format = audio_client
        .get_mixformat()
        .map_err(|e| format!("读取音频设备格式失败: {e}"))?;
    let block_align = mix_format.get_blockalign() as usize;
    if block_align == 0 || mix_format.get_nchannels() == 0 {
        return Err("音频设备返回了无效的采样格式".to_string());
    }

    let (def_period, _min_period) = audio_client
        .get_device_period()
        .map_err(|e| format!("读取音频设备周期失败: {e}"))?;

    // 轮询共享模式:比事件模式更耐受「静默期间回环不送事件」的情况,
    // 而且改造自 Electron 的定长录音足够用。
    let mode = StreamMode::PollingShared {
        autoconvert: false,
        buffer_duration_hns: def_period,
    };
    // 注意方向:设备是 Render,初始化传 Capture → crate 自动加 LOOPBACK 标志。
    audio_client
        .initialize_client(&mix_format, &Direction::Capture, &mode)
        .map_err(|e| format!("初始化系统声音采集失败: {e}"))?;

    let capture = audio_client
        .get_audiocaptureclient()
        .map_err(|e| format!("获取采集客户端失败: {e}"))?;
    let buffer_frames = audio_client.get_buffer_size().unwrap_or(0) as usize;
    let mut packet = vec![0u8; block_align * buffer_frames.max(1024)];

    audio_client
        .start_stream()
        .map_err(|e| format!("启动系统声音采集失败: {e}"))?;

    let mut raw: Vec<u8> = Vec::with_capacity(
        (seconds as f64 * mix_format.get_avgbytespersec() as f64) as usize,
    );
    let deadline = Instant::now() + Duration::from_secs_f32(seconds);
    loop {
        // 把当前队列里的 packet 全部取出(可能一次攒了多包)。
        loop {
            match capture.get_next_packet_size() {
                Ok(Some(0)) | Ok(None) => break,
                Ok(Some(frames)) => {
                    let need = frames as usize * block_align;
                    if packet.len() < need {
                        packet.resize(need, 0);
                    }
                    match capture.read_from_device(&mut packet) {
                        Ok((0, _)) => break,
                        Ok((read, _)) => {
                            raw.extend_from_slice(&packet[..read as usize * block_align]);
                        }
                        Err(e) => {
                            // 读失败(设备被拔/格式切换)按已采集部分收尾,不整段失败
                            eprintln!("[AudioCapture] read_from_device 失败: {e}");
                            break;
                        }
                    }
                }
                Err(e) => {
                    eprintln!("[AudioCapture] get_next_packet_size 失败: {e}");
                    break;
                }
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    audio_client.stop_stream().ok();
    Ok((raw, mix_format))
}

/// 把设备原始 PCM 下混为单声道 f32(`[-1.0, 1.0]`),支持 float32 / 8/16/24/32-bit int。
fn decode_to_mono(raw: &[u8], fmt: &WaveFormat) -> Vec<f32> {
    let block_align = fmt.get_blockalign() as usize;
    let channels = fmt.get_nchannels() as usize;
    if block_align == 0 || channels == 0 {
        return Vec::new();
    }
    let bytes_per_sample = block_align / channels;
    let sample_type = fmt.get_subformat().unwrap_or(SampleType::Float);
    let bits = fmt.get_bitspersample() as usize;

    let mut mono = Vec::with_capacity(raw.len() / block_align);
    for frame in raw.chunks_exact(block_align) {
        let mut sum = 0.0f32;
        for ch in 0..channels {
            let start = ch * bytes_per_sample;
            let end = start + bytes_per_sample;
            sum += sample_to_f32(&frame[start..end], sample_type, bits);
        }
        mono.push(sum / channels as f32);
    }
    mono
}

/// 单样本 → f32(`[-1.0, 1.0]`,越界按饱和处理)。
fn sample_to_f32(bytes: &[u8], sample_type: SampleType, _bits: usize) -> f32 {
    let v = match sample_type {
        SampleType::Float => match bytes.len() {
            4 => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            8 => f64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]) as f32,
            _ => 0.0,
        },
        SampleType::Int => match bytes.len() {
            1 => (bytes[0] as f32 - 128.0) / 128.0,
            2 => i16::from_le_bytes([bytes[0], bytes[1]]) as f32 / 32768.0,
            3 => {
                // 24-bit:符号扩展到 i32
                let v = ((bytes[2] as i32) << 16) | ((bytes[1] as i32) << 8) | bytes[0] as i32;
                let v = (v << 8) >> 8;
                v as f32 / 8_388_608.0
            }
            4 => i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32
                / 2_147_483_648.0,
            _ => 0.0,
        },
    };
    v.clamp(-1.0, 1.0)
}

/// 简单的线性插值重采样(监听用途,不做带限滤波 —— 见模块头注释)。
fn resample_linear(input: &[f32], from: usize, to: usize) -> Vec<f32> {
    if input.is_empty() || from == 0 {
        return Vec::new();
    }
    if from == to {
        return input.to_vec();
    }
    let ratio = from as f64 / to as f64;
    let out_len = (input.len() as f64 / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let x = i as f64 * ratio;
        let i0 = x.floor() as usize;
        let i1 = (i0 + 1).min(input.len() - 1);
        let f = (x - i0 as f64) as f32;
        out.push(input[i0] * (1.0 - f) + input[i1] * f);
    }
    out
}

/// 16kHz / 单声道 / 16-bit PCM WAV 打包(与 Electron 版 encodeWav 字节布局一致)。
fn encode_wav(samples: &[f32], sample_rate: usize) -> Vec<u8> {
    let data_len = samples.len() * 2;
    let mut buf = Vec::with_capacity(44 + data_len);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&(sample_rate as u32).to_le_bytes());
    buf.extend_from_slice(&((sample_rate * 2) as u32).to_le_bytes()); // byte rate
    buf.extend_from_slice(&2u16.to_le_bytes()); // block align
    buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&(data_len as u32).to_le_bytes());
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * if s < 0.0 { 0x8000 as f32 } else { 0x7fff as f32 }) as i32;
        buf.extend_from_slice(&(v as i16).to_le_bytes());
    }
    buf
}

/// 计算 WAV 的峰值(0..1)与 RMS(0..1),用于命令层判断「有没有声音」。
///
/// 只理解本模块产出的 16-bit PCM(44 字节头);非法长度返回 `(0.0, 0.0)`。
pub fn wav_peak_rms(wav: &[u8]) -> (f32, f32) {
    if wav.len() <= 44 {
        return (0.0, 0.0);
    }
    let mut peak = 0.0f32;
    let mut sum_sq = 0.0f64;
    let mut count = 0usize;
    for chunk in wav[44..].chunks_exact(2) {
        let v = i16::from_le_bytes([chunk[0], chunk[1]]) as f32 / 32768.0;
        peak = peak.max(v.abs());
        sum_sq += (v as f64) * (v as f64);
        count += 1;
    }
    let rms = if count == 0 {
        0.0
    } else {
        (sum_sq / count as f64).sqrt() as f32
    };
    (peak, rms)
}

/// 便利函数:WAV 峰值。
pub fn wav_peak(wav: &[u8]) -> f32 {
    wav_peak_rms(wav).0
}

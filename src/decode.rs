//! 统一解码前端: 容器识别、编解码器分派与恒定内存的流式 PCM 输出。
//!
//! 三套解码内核共用同一套命令行语义与进度显示规格:
//!
//! - ATRAC3plus: `atrac3plus::stream::DecodeStream` (R179 冻结参考的纯 Rust 移植);
//! - ATRAC3 LP2 / LP4: `decoder::atrac3::Atrac3`;
//! - ATRAC3 (SP / ATRAC1): `decoder::atrac1::Atrac1`。
//!
//! 进度条与收尾排版沿用 `cli_plus` 既有的 ATRAC3plus 解码分支, 但输出改为边解边写,
//! 并支持 header-first 的 WAV 标准输出, 于是可以直接管道给播放器:
//! `atrac3 --decode in.oma - | mpv -`。
//!
//! 本模块只读取编码管线的既有文案, 不改动任何编码路径的语义。

use std::io::Write;

use crate::atrac3plus::stream::{
    frame_bytes_for_rate, split_oma, DecodeStream, BYTES_PER_SAMPLE_PAIR, HEADER_BYTES, PCM_BYTES,
    STARTUP_SAMPLES, S_OK,
};
use crate::bytes::le_u32;
use crate::decoder::atrac1::Atrac1;
use crate::decoder::atrac3::Atrac3;
use crate::metadata::{Oma, Padding};
use crate::progress::{format_hms, Progress, ProgressMode};
use crate::sha256::Sha256;

/// SP (ATRAC1) 单声道一帧的字节数, 参考 `Atrac1::frame_bytes` = `212 * 声道数`。
const SP_CHANNEL_BYTES: usize = 212;

/// SP 一帧解出的采样数, 参考 `atrac_coder_rs::predict_pcm_len` 中的 512。
const SP_FRAME_SAMPLES: usize = 512;

/// LP2 / LP4 一帧解出的采样数, 参考 `predict_pcm_len` 的 `(n - 1) * 1024 * 2 * 2`。
const ATRAC3_FRAME_SAMPLES: usize = 1024;

/// AEA 容器的固定头长度, 参考 `atrac_coder_rs::decode_auto` 的 AEA 分支。
const AEA_HEADER_BYTES: usize = 2048;

/// AEA 头里的声道字段偏移: `1` 为单声道, 其余按立体声处理。
const AEA_CHANNELS_OFFSET: usize = 264;

/// RIFF/WAVE 中 ATRAC3 的格式标签, 参考 `parse_riff_atrac3` 的 `0x0270`。
const RIFF_FORMAT_ATTRAC3: u16 = 0x0270;

/// LP2 帧长 (384 字节)。
const LP2_FRAME_BYTES: usize = 384;

/// LP4 帧长 (192 字节)。
const LP4_FRAME_BYTES: usize = 192;

/// 码率文案沿用 `main::Profile::bitrate`: LP2 = 132 kbps, LP4 = 66 kbps。
const LP2_KBPS: u32 = 132;
const LP4_KBPS: u32 = 66;

/// 所有解码内核都只输出 44.1 kHz / 16 bit。
const SAMPLE_RATE: u32 = 44100;
const BYTES_PER_SAMPLE: u16 = 2;
const DEFAULT_CHANNELS: u16 = 2;

/// 每批喂给 `DecodeStream::decode_batch` 的帧数, 沿用 `cli_plus` 的 16。
pub const BATCH_FRAMES: usize = 16;

/// 解码器可处理的编解码器。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Lp2,
    Lp4,
    Plus,
    Sp,
}

impl Codec {
    /// 面向用户的编解码器名称。
    pub fn label(self) -> &'static str {
        match self {
            Codec::Lp2 => "LP2",
            Codec::Lp4 => "LP4",
            Codec::Plus => "ATRAC3plus",
            Codec::Sp => "SP",
        }
    }

    /// 进度条标签, 沿用 `[3plus] 解码` 的既有排版。
    pub fn progress_label(self) -> &'static str {
        match self {
            Codec::Lp2 => "[LP2] 解码",
            Codec::Lp4 => "[LP4] 解码",
            Codec::Plus => "[3plus] 解码",
            Codec::Sp => "[SP] 解码",
        }
    }
}

/// 输入容器。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    /// Reference EA3 / .oma, 可带 ID3v2 前缀。
    Oma,
    /// RIFF/WAVE 外壳封装的 ATRAC3 (fmt tag `0x0270`)。
    Riff,
    /// Reference AEA (MSAT), 承载 SP。
    Aea,
    /// 无任何容器的裸码流。
    Raw,
}

impl Container {
    pub fn name(self) -> &'static str {
        match self {
            Container::Oma => "EA3/OMA",
            Container::Riff => "RIFF/WAVE",
            Container::Aea => "AEA",
            Container::Raw => "裸码流",
        }
    }
}

/// `--format` 的容器指定方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatHint {
    Auto,
    Oma,
    Riff,
    Aea,
    Raw,
}

impl Default for FormatHint {
    fn default() -> FormatHint {
        FormatHint::Auto
    }
}

impl FormatHint {
    pub fn name(self) -> &'static str {
        match self {
            FormatHint::Auto => "auto",
            FormatHint::Oma => "oma",
            FormatHint::Riff => "riff",
            FormatHint::Aea => "aea",
            FormatHint::Raw => "raw",
        }
    }

    /// 解析 `--format` 取值, 接受常见的容器别名。
    pub fn parse(text: &str) -> Option<FormatHint> {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Some(FormatHint::Auto),
            "oma" | "ea3" => Some(FormatHint::Oma),
            "riff" | "wav" | "wave" => Some(FormatHint::Riff),
            "aea" => Some(FormatHint::Aea),
            "raw" | "pcm" => Some(FormatHint::Raw),
            _ => None,
        }
    }

    fn container(self) -> Option<Container> {
        match self {
            FormatHint::Auto => None,
            FormatHint::Oma => Some(Container::Oma),
            FormatHint::Riff => Some(Container::Riff),
            FormatHint::Aea => Some(Container::Aea),
            FormatHint::Raw => Some(Container::Raw),
        }
    }
}

/// 解码命令行收集到的请求。
#[derive(Debug, Clone)]
pub struct Request {
    pub format: FormatHint,
    pub codec_hint: Option<Codec>,
    /// 裸 ATRAC3plus 码流的码率 (kbps), 由 `--plus` 提供。
    pub plus_rate: Option<u32>,
    pub sp_in_channels: u16,
    pub sp_out_channels: u16,
    pub sp_tail_zero: bool,
    /// `--keep-tags`: 把源容器的标签写进输出 WAV 的 `id3 ` 旁挂块。
    pub keep_tags: bool,
}

impl Default for Request {
    fn default() -> Request {
        Request {
            format: FormatHint::Auto,
            codec_hint: None,
            plus_rate: None,
            sp_in_channels: 2,
            sp_out_channels: 2,
            sp_tail_zero: false,
            keep_tags: false,
        }
    }
}

/// 解码前算出的完整计划: 编解码器、载荷区间与预测输出长度。
#[derive(Debug, Clone)]
pub struct Plan {
    pub codec: Codec,
    pub container: Container,
    pub frame_bytes: usize,
    pub frames: usize,
    pub channels: u16,
    pub rate_kbps: Option<u32>,
    pub sp_tail_zero: bool,
    pub payload_start: usize,
    pub payload_end: usize,
}

impl Plan {
    /// 预测解码后的 PCM 字节数, 用于 header-first 写出与收尾一致性断言。
    pub fn pcm_bytes(&self) -> usize {
        let bytes_per_frame =
            ATRAC3_FRAME_SAMPLES * usize::from(DEFAULT_CHANNELS) * usize::from(BYTES_PER_SAMPLE);
        match self.codec {
            // 首帧只建立重叠缓冲, 不产出 PCM: 参考 `(n - 1) * 1024 * 2 * 2`。
            Codec::Lp2 | Codec::Lp4 => self.frames.saturating_sub(1) * bytes_per_frame,
            // 补零尾帧同样计入处理帧数, 参考 `processed = frames + tail_zero`。
            Codec::Sp => {
                let processed = self.frames + usize::from(self.sp_tail_zero);
                let per_frame =
                    SP_FRAME_SAMPLES * usize::from(self.channels) * usize::from(BYTES_PER_SAMPLE);
                processed.saturating_sub(1) * per_frame
            }
            // R179 首帧的启动延迟样本不输出, 其余每帧 8192 字节。
            Codec::Plus => {
                let emitted = self.frames.saturating_sub(1) * PCM_BYTES;
                let startup = STARTUP_SAMPLES * BYTES_PER_SAMPLE_PAIR;
                emitted.saturating_sub(startup)
            }
        }
    }

    /// 进度条的总单元数 (SP 含补零尾帧)。
    pub fn progress_units(&self) -> usize {
        self.frames + usize::from(self.sp_tail_zero)
    }

    pub fn rate_label(&self) -> String {
        match self.rate_kbps {
            Some(rate) => format!("{rate} kbps"),
            None => "码率未知".to_string(),
        }
    }
}
// ---------------------------------------------------------------------------
// 容器识别与计划
// ---------------------------------------------------------------------------

/// 小端 16 位读取。
fn le_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

/// 只看文件头判容器, 顺序 RIFF → AEA → OMA → 裸码流。
///
/// RIFF 与 AEA 不可能带 EA3 头, 先判可省掉一次整段拷贝;
/// `Oma::parse` 只在魔法与帧对齐全部通过之后才复制载荷。
fn detect(raw: &[u8]) -> Container {
    if is_riff(raw) {
        Container::Riff
    } else if is_aea(raw) {
        Container::Aea
    } else if Oma::parse(raw).is_ok() {
        Container::Oma
    } else {
        Container::Raw
    }
}

fn is_riff(raw: &[u8]) -> bool {
    raw.len() >= 12 && &raw[..4] == b"RIFF" && &raw[8..12] == b"WAVE"
}

fn is_aea(raw: &[u8]) -> bool {
    raw.len() >= AEA_HEADER_BYTES && &raw[..4] == &[0x00, 0x08, 0x00, 0x00]
}

/// SP 码率 = 帧长 × 8 × 采样率 ÷ 每帧采样数: 立体声 292 kbps, 单声道 146 kbps。
fn sp_bitrate(frame_bytes: usize) -> u32 {
    let bits = frame_bytes as u64 * 8 * SAMPLE_RATE as u64;
    (bits / SP_FRAME_SAMPLES as u64 / 1000) as u32
}

/// 参考 `atrac_coder_rs::parse_riff_atrac3`: 遍历 RIFF 链, 只接受 ATRAC3 的 fmt。
/// 返回 (帧长, data 起始偏移, data 声明长度)。
fn parse_riff_atrac3(raw: &[u8]) -> Result<(usize, usize, usize), String> {
    let mut position = 12usize;
    let mut format = 0u16;
    let mut block_align = 0u16;
    let mut data: Option<(usize, usize)> = None;
    while position + 8 <= raw.len() {
        let id = &raw[position..position + 4];
        let size = le_u32(raw, position + 4) as usize;
        let body = position + 8;
        if id == b"fmt " && body + 14 <= raw.len() {
            format = le_u16(raw, body);
            block_align = le_u16(raw, body + 12);
        }
        if id == b"data" {
            data = Some((body, size));
            break;
        }
        position = body.saturating_add(size).saturating_add(size & 1);
    }
    if format != RIFF_FORMAT_ATTRAC3 {
        return Err(format!("不支持的 WAVE 格式 0x{format:04X} (不是 ATRAC3)"));
    }
    let frame_bytes = usize::from(block_align);
    if frame_bytes != LP2_FRAME_BYTES && frame_bytes != LP4_FRAME_BYTES {
        return Err(format!("不支持的 ATRAC3 block align {block_align}"));
    }
    let (offset, declared) = data.ok_or("RIFF/WAVE: 缺少 data 块")?;
    Ok((frame_bytes, offset, declared))
}

/// 命令行指定的编解码器与容器实测不符时报错, 语义等同参考的 EA3 mode mismatch。
fn check_codec(container: Container, codec: Codec, request: &Request) -> Result<(), String> {
    if let Some(hint) = request.codec_hint {
        if hint != codec {
            return Err(format!(
                "{} mode mismatch: 容器是 {}, 命令行指定了 {}",
                container.name(),
                codec.label(),
                hint.label()
            ));
        }
    }
    Ok(())
}

/// 识别容器并算出完整解码计划。
pub fn plan(raw: &[u8], request: &Request) -> Result<Plan, String> {
    if !(1..=2).contains(&request.sp_in_channels) || !(1..=2).contains(&request.sp_out_channels) {
        return Err("SP 的输入 / 输出声道数只能是 1 或 2".to_string());
    }
    let detected = detect(raw);
    let container = match request.format.container() {
        None => detected,
        Some(wanted) => {
            if detected != Container::Raw && detected != wanted {
                return Err(format!(
                    "容器冲突: 文件看起来是 {}, 但 --format 指定了 {}",
                    detected.name(),
                    request.format.name()
                ));
            }
            wanted
        }
    };
    match container {
        Container::Oma => plan_oma(raw, request),
        Container::Riff => plan_riff(raw, request),
        Container::Aea => plan_aea(raw, request),
        Container::Raw => plan_raw(raw, request),
    }
}

/// EA3 / OMA: 编解码器与帧长取自 `metadata::Oma::parse`, ATRAC3plus 码率取自 96 字节头。
fn plan_oma(raw: &[u8], request: &Request) -> Result<Plan, String> {
    let oma = Oma::parse(raw)?;
    let codec = match oma.codec.as_str() {
        "ATRAC3 LP2" => Codec::Lp2,
        "ATRAC3 LP4" => Codec::Lp4,
        "ATRAC3plus" => Codec::Plus,
        other => return Err(format!("EA3 容器声明了不支持的编解码器 {other}")),
    };
    check_codec(Container::Oma, codec, request)?;
    // 标签块长度即原样保留的标签字节数, 不重新序列化。
    let tag_bytes = oma.tag.original.as_ref().map_or(0, |bytes| bytes.len());
    let frames = oma.frames();
    let rate_kbps = match codec {
        Codec::Lp2 => LP2_KBPS,
        Codec::Lp4 => LP4_KBPS,
        // 公式对 32 kbps 会推成 33, 必须以 EA3 头里的码率字段为准。
        Codec::Plus => {
            split_oma(&oma.audio)
                .map_err(|error| error.message())?
                .0
                .rate
        }
        Codec::Sp => return Err("EA3 容器不承载 SP 码流".to_string()),
    };
    Ok(Plan {
        codec,
        container: Container::Oma,
        frame_bytes: oma.frame_bytes,
        frames,
        channels: DEFAULT_CHANNELS,
        rate_kbps: Some(rate_kbps),
        sp_tail_zero: false,
        payload_start: tag_bytes + HEADER_BYTES,
        payload_end: raw.len(),
    })
}

/// RIFF/WAVE 封装的 ATRAC3: block align 即帧长, 声明长度与实际可读取小。
fn plan_riff(raw: &[u8], request: &Request) -> Result<Plan, String> {
    let (frame_bytes, offset, declared) = parse_riff_atrac3(raw)?;
    let codec = if frame_bytes == LP4_FRAME_BYTES {
        Codec::Lp4
    } else {
        Codec::Lp2
    };
    check_codec(Container::Riff, codec, request)?;
    let available = raw.len().saturating_sub(offset);
    let whole = declared.min(available) / frame_bytes * frame_bytes;
    Ok(Plan {
        codec,
        container: Container::Riff,
        frame_bytes,
        frames: whole / frame_bytes,
        channels: DEFAULT_CHANNELS,
        rate_kbps: Some(if codec == Codec::Lp4 {
            LP4_KBPS
        } else {
            LP2_KBPS
        }),
        sp_tail_zero: false,
        payload_start: offset,
        payload_end: offset + whole,
    })
}

/// AEA: 声道数取自头字段, 参考实现固定补一个全零尾帧。
fn plan_aea(raw: &[u8], request: &Request) -> Result<Plan, String> {
    check_codec(Container::Aea, Codec::Sp, request)?;
    let channels: u16 = if raw.get(AEA_CHANNELS_OFFSET) == Some(&1) {
        1
    } else {
        DEFAULT_CHANNELS
    };
    let frame_bytes = SP_CHANNEL_BYTES * usize::from(channels);
    let frames = raw.len().saturating_sub(AEA_HEADER_BYTES) / frame_bytes;
    Ok(Plan {
        codec: Codec::Sp,
        container: Container::Aea,
        frame_bytes,
        frames,
        channels,
        rate_kbps: Some(sp_bitrate(frame_bytes)),
        sp_tail_zero: true,
        payload_start: AEA_HEADER_BYTES,
        payload_end: AEA_HEADER_BYTES + frames * frame_bytes,
    })
}

/// 裸码流: 没有任何自描述信息, 必须由命令行指明编解码器。
fn plan_raw(raw: &[u8], request: &Request) -> Result<Plan, String> {
    let codec = request.codec_hint.ok_or_else(|| {
        "裸码流必须用 --lp2 / --lp4 / --sp / --plus <kbps> 指明编解码器".to_string()
    })?;
    let frame_bytes;
    let channels;
    let tail_zero;
    let rate_kbps;
    match codec {
        Codec::Lp2 => {
            frame_bytes = LP2_FRAME_BYTES;
            channels = DEFAULT_CHANNELS;
            tail_zero = false;
            rate_kbps = LP2_KBPS;
        }
        Codec::Lp4 => {
            frame_bytes = LP4_FRAME_BYTES;
            channels = DEFAULT_CHANNELS;
            tail_zero = false;
            rate_kbps = LP4_KBPS;
        }
        Codec::Sp => {
            frame_bytes = SP_CHANNEL_BYTES * usize::from(request.sp_in_channels);
            channels = request.sp_out_channels;
            tail_zero = request.sp_tail_zero;
            rate_kbps = sp_bitrate(frame_bytes);
        }
        Codec::Plus => {
            let rate = request
                .plus_rate
                .ok_or_else(|| "裸 ATRAC3plus 码流必须用 --plus <kbps> 指明码率".to_string())?;
            frame_bytes = frame_bytes_for_rate(rate)
                .ok_or_else(|| format!("无法从码率 {rate} kbps 推导 ATRAC3plus 帧长"))?;
            channels = DEFAULT_CHANNELS;
            tail_zero = false;
            rate_kbps = rate;
        }
    }
    let frames = raw.len() / frame_bytes;
    Ok(Plan {
        codec,
        container: Container::Raw,
        frame_bytes,
        frames,
        channels,
        rate_kbps: Some(rate_kbps),
        sp_tail_zero: tail_zero,
        payload_start: 0,
        payload_end: frames * frame_bytes,
    })
}

// ---------------------------------------------------------------------------
// 流式解码: 边解边写, 恒定内存
// ---------------------------------------------------------------------------

/// 按计划把整个载荷解成 PCM 写入 `sink`, 返回收尾摘要。
///
/// 写出的字节数必须与 `Plan::pcm_bytes` 完全一致, 否则视为解码异常 ——
/// header-first 的 WAV 已经落盘, 长度不一致会让下游播放器拿到坏头。
pub fn run<W: Write>(
    raw: &[u8],
    plan: &Plan,
    sink: &mut W,
    mode: ProgressMode,
) -> Result<Summary, String> {
    let started = std::time::Instant::now();
    let payload = raw
        .get(plan.payload_start..plan.payload_end)
        .ok_or_else(|| "解码载荷区间越界".to_string())?;
    let mut progress =
        Progress::with_mode(plan.progress_units(), plan.codec.progress_label(), mode);
    progress.set_extra(&plan.rate_label());
    let outcome = match plan.codec {
        Codec::Plus => run_plus(payload, plan, &mut *sink, &mut progress),
        Codec::Lp2 | Codec::Lp4 => run_atrac3(payload, plan, &mut *sink, &mut progress),
        Codec::Sp => run_sp(payload, plan, &mut *sink, &mut progress),
    };
    let expected = plan.pcm_bytes();
    let written = match outcome {
        Ok(bytes) if bytes == expected => bytes,
        Ok(bytes) => {
            progress.abort();
            return Err(format!(
                "解码长度与预测不一致: 实际 {bytes} 字节, 预测 {expected} 字节"
            ));
        }
        Err(error) => {
            progress.abort();
            return Err(error);
        }
    };
    progress.finish();
    Ok(Summary {
        codec_label: plan.codec.label(),
        rate_label: plan.rate_label(),
        frame_bytes: plan.frame_bytes,
        frames: plan.frames,
        channels: plan.channels,
        pcm_bytes: written,
        elapsed_seconds: started.elapsed().as_secs_f64(),
    })
}

/// ATRAC3plus: 逐批复刻 `cli_plus::decode_oma` 的 R179 解码语义, 只把内存缓冲换成写出。
fn run_plus(
    payload: &[u8],
    plan: &Plan,
    sink: &mut dyn Write,
    progress: &mut Progress,
) -> Result<usize, String> {
    let mut stream = DecodeStream::new(plan.frame_bytes).map_err(|error| error.message())?;
    let mut written = 0usize;
    let mut done = 0usize;
    let mut failure: Option<String> = None;
    for chunk in payload.chunks(plan.frame_bytes * BATCH_FRAMES) {
        let outcome = stream.decode_batch(chunk, false);
        done += chunk.len() / plan.frame_bytes;
        progress.update(done);
        match outcome {
            Ok(result) => {
                if result.status != S_OK {
                    failure = Some(format!("R179 Decode8 status 0x{:08x}", result.status));
                    break;
                }
                if let Err(error) = write_pcm(sink, &result.pcm) {
                    failure = Some(error);
                    break;
                }
                written += result.pcm.len();
            }
            Err(error) => {
                failure = Some(error.message());
                break;
            }
        }
    }
    stream.close();
    match failure {
        Some(error) => Err(error),
        None => Ok(written),
    }
}

/// ATRAC3 LP2 / LP4: 首帧只建立重叠缓冲不产出 PCM, 其余每帧 4096 字节。
fn run_atrac3(
    payload: &[u8],
    plan: &Plan,
    sink: &mut dyn Write,
    progress: &mut Progress,
) -> Result<usize, String> {
    let mut decoder = Atrac3::new(plan.codec == Codec::Lp4);
    let mut written = 0usize;
    for (index, frame) in payload.chunks(plan.frame_bytes).enumerate() {
        let pcm = decoder
            .decode_frame(frame)
            .map_err(|error| format!("第 {} 帧解码失败: {error}", index + 1))?;
        write_pcm(sink, &pcm)?;
        written += pcm.len();
        progress.update(index + 1);
    }
    Ok(written)
}

/// SP (ATRAC1): 帧长即 `212 x 输入声道数`, 无需额外字段; 补零尾帧由计划决定是否追加。
fn run_sp(
    payload: &[u8],
    plan: &Plan,
    sink: &mut dyn Write,
    progress: &mut Progress,
) -> Result<usize, String> {
    let in_channels = plan.frame_bytes / SP_CHANNEL_BYTES;
    let mut decoder = Atrac1::new(in_channels, usize::from(plan.channels));
    let mut written = 0usize;
    for (index, frame) in payload.chunks(plan.frame_bytes).enumerate() {
        let pcm = decoder
            .frame(frame)
            .map_err(|error| format!("第 {} 帧解码失败: {error}", index + 1))?;
        write_pcm(sink, &pcm)?;
        written += pcm.len();
        progress.update(index + 1);
    }
    if plan.sp_tail_zero {
        let pcm = decoder
            .frame(&vec![0u8; plan.frame_bytes])
            .map_err(|error| format!("补零尾帧解码失败: {error}"))?;
        write_pcm(sink, &pcm)?;
        written += pcm.len();
        progress.update(plan.progress_units());
    }
    Ok(written)
}

/// 写出一段 PCM 并立即 flush。
///
/// 解码到 stdout 时, 下游播放器需要尽快看到每一帧; 文件输出时 flush 只是
/// 把 BufWriter 的内容交给操作系统, 不改变任何字节。
fn write_pcm(sink: &mut dyn Write, pcm: &[u8]) -> Result<(), String> {
    sink.write_all(pcm)
        .and_then(|()| sink.flush())
        .map_err(|error| format!("写入解码数据失败: {error}"))
}
// ---------------------------------------------------------------------------
// 输出辅助: 进度改道 / WAV 头 / 旁路哈希
// ---------------------------------------------------------------------------

/// stdout 被音频占用时, `Progress: NN%` 必须改道 stderr, 否则会污染 WAV 流。
pub fn sink_mode(mode: ProgressMode, to_stdout: bool) -> ProgressMode {
    if to_stdout && mode == ProgressMode::Percent {
        ProgressMode::PercentStderr
    } else {
        mode
    }
}

/// RIFF 的 `size` / `data` 字段都是 32 位小端整数。超过这个范围时不能写出
/// 一个悄悄回绕的头, 必须在任何写入之前让调用方拿到明确的错误。
fn riff_lengths(data_bytes: usize, extra: u64) -> Result<(u32, u32), String> {
    let data = u64::try_from(data_bytes).map_err(|_| {
        format!("PCM 数据 {data_bytes} 字节超过 WAV/RIFF 的 32 位长度上限; 请改用 --raw-pcm")
    })?;
    let body = data
        .checked_add(extra)
        .ok_or_else(|| "WAV 输出长度溢出; 请改用 --raw-pcm".to_string())?;
    let riff = body
        .checked_add(36)
        .ok_or_else(|| "WAV 输出长度溢出; 请改用 --raw-pcm".to_string())?;
    let riff = u32::try_from(riff).map_err(|_| {
        "PCM 数据与容器开销合计超过 WAV/RIFF 的 32 位长度上限; 请改用 --raw-pcm".to_string()
    })?;
    let data = u32::try_from(data).map_err(|_| {
        format!("PCM 数据 {data_bytes} 字节超过 WAV/RIFF 的 32 位长度上限; 请改用 --raw-pcm")
    })?;
    Ok((riff, data))
}

/// 与 Python `wave` 模块逐字节一致的 44 字节 canonical PCM WAV 头。
pub fn wav_header(data_bytes: usize, channels: u16) -> Result<Vec<u8>, String> {
    let (riff_len, data_len) = riff_lengths(data_bytes, 0)?;
    let block_align = channels * BYTES_PER_SAMPLE;
    let byte_rate = SAMPLE_RATE * u32::from(block_align);
    let mut out: Vec<u8> = Vec::with_capacity(44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&(BYTES_PER_SAMPLE * 8).to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    Ok(out)
}

/// `--keep-tags`: 从源容器取出标签, 生成带 `id3 ` 旁挂块的 WAV 头。
///
/// `ea3` 前缀属于 OMA 容器, WAV 的 `id3 ` 块要求 `ID3`, 因此这里清掉
/// “未改动即原样返回”的缓存, 强制按 `ID3` 前缀重新序列化。返回头字节与一句
/// 说明 —— 源容器不承载标签时说明原因, 而不是让调用方猜为什么没有标签。
pub fn wav_header_with_tags(raw: &[u8], plan: &Plan) -> Result<(Vec<u8>, Option<String>), String> {
    let plain = wav_header(plan.pcm_bytes(), plan.channels)?;
    let tag = match plan.container {
        Container::Oma => match Oma::parse(raw) {
            Ok(oma) => Some(oma.tag),
            Err(error) => {
                return Ok((
                    plain,
                    Some(format!("提示 标签读取失败, 本次未写入: {error}")),
                ))
            }
        },
        Container::Riff => match crate::tag_source::load_bytes(raw) {
            Ok((tag, _)) => Some(tag),
            Err(error) => {
                return Ok((
                    plain,
                    Some(format!("提示 标签读取失败, 本次未写入: {error}")),
                ))
            }
        },
        Container::Aea | Container::Raw => {
            return Ok((
                plain,
                Some(format!(
                    "提示 {} 不承载标签, 本次未写入 id3 块",
                    plan.container.name()
                )),
            ))
        }
    };
    let Some(mut tag) = tag else {
        return Ok((plain, None));
    };
    tag.original = None;
    tag.original_frames.clear();
    let body = match tag.serialize_with_magic(Padding::None, b"ID3") {
        Ok(body) => body,
        Err(error) => {
            return Ok((
                plain,
                Some(format!("提示 标签序列化失败, 本次未写入: {error}")),
            ))
        }
    };
    if body.is_empty() {
        return Ok((
            plain,
            Some("提示 源容器没有标签, 输出保持无标签 WAV".to_string()),
        ));
    }
    Ok((tagged_header(plan.pcm_bytes(), plan.channels, &body)?, None))
}

/// 在标准 44 字节头之后、`data` 之前插入一个 `id3 ` 块。
///
/// 布局为 `RIFF/fmt /id3 /data`: 标签放在 `data` 之前, 这样任何只认前 44 字节的
/// 播放器仍然能定位 PCM, 只是 RIFF 长度比标准头多出一个 `id3 ` 块。
fn tagged_header(data_bytes: usize, channels: u16, tag: &[u8]) -> Result<Vec<u8>, String> {
    let pad = tag.len() % 2;
    let tag_len = u32::try_from(tag.len()).map_err(|_| {
        "标签块超过 WAV/RIFF 的 32 位长度上限, 本次未写入; 请移除过大的封面".to_string()
    })?;
    let block_align = channels * BYTES_PER_SAMPLE;
    let byte_rate = SAMPLE_RATE * u32::from(block_align);
    let extra = 8u64 + u64::from(tag_len) + pad as u64;
    let (riff_len, data_len) = riff_lengths(data_bytes, extra)?;
    let mut out: Vec<u8> = Vec::with_capacity(riff_len as usize + 8);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&(BYTES_PER_SAMPLE * 8).to_le_bytes());
    out.extend_from_slice(b"id3 ");
    out.extend_from_slice(&tag_len.to_le_bytes());
    out.extend_from_slice(tag);
    out.resize(out.len() + pad, 0);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    Ok(out)
}

/// 转发给下游的同时累计 PCM 的哈希, 保证 `PCM SHA256` 不含 WAV 头。
pub struct HashWriter<'h, W: Write> {
    inner: &'h mut W,
    hash: Sha256,
}

impl<'h, W: Write> HashWriter<'h, W> {
    pub fn new(inner: &'h mut W) -> HashWriter<'h, W> {
        HashWriter {
            inner,
            hash: Sha256::new(),
        }
    }

    /// 消费包装器, 返回被哈希的字节数之外的最终摘要。
    pub fn finish_hex(self) -> String {
        self.hash.finish_hex()
    }
}

impl<W: Write> Write for HashWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.hash.update(&buf[..written]);
        Ok(written)
    }

    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.inner.write_all(buf)?;
        self.hash.update(buf);
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// 解码完成后的摘要, 排版沿用 `cli_plus::report_decode`。
#[derive(Debug, Clone)]
pub struct Summary {
    pub codec_label: &'static str,
    pub rate_label: String,
    pub frame_bytes: usize,
    pub frames: usize,
    pub channels: u16,
    pub pcm_bytes: usize,
    pub elapsed_seconds: f64,
}

impl Summary {
    /// PCM 对应的音频时长 (秒)。
    pub fn seconds_audio(&self) -> f64 {
        let bytes_per_second =
            f64::from(SAMPLE_RATE) * f64::from(BYTES_PER_SAMPLE) * f64::from(self.channels);
        self.pcm_bytes as f64 / bytes_per_second
    }

    /// 收尾打印, 与 LP2 / LP4 / ATRAC3plus 既有编码收尾风格一致。
    ///
    /// 目标流由调用方给出: 音频走管道时 stdout 属于 PCM, 摘要必须改道 stderr。
    pub fn report<W: Write>(&self, written_bytes: usize, sink: &mut W) -> std::io::Result<()> {
        let elapsed = std::time::Duration::from_secs_f64(self.elapsed_seconds);
        writeln!(
            sink,
            "--------------------------------------------------------"
        )?;
        writeln!(sink, "完成 {} {} 解码", self.codec_label, self.rate_label)?;
        writeln!(
            sink,
            "压缩帧 {} ({} 字节/帧)   音频时长 {}",
            self.frames,
            self.frame_bytes,
            format_hms(std::time::Duration::from_secs_f64(self.seconds_audio()))
        )?;
        writeln!(sink, "PCM {} 字节 · {} 声道", written_bytes, self.channels)?;
        writeln!(
            sink,
            "耗时 {}   平均 {:.1} fps   100.0%",
            format_hms(elapsed),
            if self.elapsed_seconds > 0.0 {
                self.frames as f64 / self.elapsed_seconds
            } else {
                0.0
            }
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{tagged_header, wav_header};

    /// Largest `data` chunk whose canonical 44-byte header still fits `u32`.
    const MAX_RIFF_DATA: usize = u32::MAX as usize - 36;

    #[test]
    fn plain_header_accepts_exactly_the_u32_boundary() {
        let header = wav_header(MAX_RIFF_DATA, 2).expect("exact boundary fits");
        assert_eq!(header.len(), 44);
        assert_eq!(
            u32::from_le_bytes(header[4..8].try_into().unwrap()),
            u32::MAX
        );
        assert_eq!(
            u32::from_le_bytes(header[40..44].try_into().unwrap()),
            (u32::MAX - 36) as u32
        );
        assert!(wav_header(MAX_RIFF_DATA + 1, 2).is_err());
    }

    #[test]
    fn tagged_header_refuses_to_wrap_the_riff_length() {
        let tag = vec![0u8; 64];
        let error = tagged_header(MAX_RIFF_DATA, 2, &tag).unwrap_err();
        assert!(error.contains("32 位长度上限"), "{error}");

        let header = tagged_header(1234, 2, &[1, 2, 3]).expect("small payload fits");
        assert_eq!(header.len(), 44 + 8 + 4);
        assert_eq!(&header[36..40], b"id3 ");
        assert_eq!(u32::from_le_bytes(header[52..56].try_into().unwrap()), 1234);
    }
}

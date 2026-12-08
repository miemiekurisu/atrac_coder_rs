//! `--metadata-from` / `--keep-tags` 的容器发现层。
//!
//! [`crate::metadata::load_source_tag_bytes`] 是参考导入器的逐字节移植, 它只见过
//! 三种源容器, 因此对 RIFF/WAVE 直接报错。那是一个*发现*问题而不是帧问题: WAV 把
//! 标签放在旁挂块里, 帧本身与 ID3v2.3 完全同源。本模块遍历 RIFF 块表, 取出
//! `id3 ` 与 `LIST/INFO`, 归一化到目标容器使用的 ID3v2.3 帧集合。
//!
//! 映射表遵循 LAME 与 rune 的共识做法: 有标准帧的走标准帧, 没有标准帧的文本键降级为
//! `TXXX`, 任何没有进入结果的帧都会在 [`SourceReport`] 里点名, 不允许静默丢弃。

use crate::metadata::{
    be_u24, decode_text, flac_picture, is_frame_id, latin1_decode, slice_at, split_encoded,
    sync_decode, text_frame, utf16be_encode, Frame, MetaResult, Picture, Tag,
};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// 单次块表遍历承认的块数上限, 防止损坏文件让循环失去边界。
const MAX_CHUNKS: usize = 4096;
/// 单个标签块允许读取的字节上限。
const MAX_CHUNK_BYTES: u64 = 1 << 28;
/// `LIST` 容器实际解析的上限, 超出部分只可能是被塞进 LIST 的封面。
const MAX_LIST_BYTES: u64 = 1 << 22;

/// 一组导入帧的来源容器。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// `fLaC` 流里的 Vorbis comment。
    Flac,
    /// 裸 `ea3`/`ID3` 标签块或 EA3 (ATRAC3plus) 容器。
    Id3,
    /// RIFF/WAVE 旁挂块。
    Riff,
}

impl SourceKind {
    /// [`SourceReport::render`] 使用的短标签。
    pub fn label(self) -> &'static str {
        match self {
            SourceKind::Flac => "FLAC",
            SourceKind::Id3 => "ID3/EA3",
            SourceKind::Riff => "RIFF/WAVE",
        }
    }
}

/// 发现层实际做了什么, 保证没有一个源字段无声消失。
#[derive(Clone, Debug, Default)]
pub struct SourceReport {
    /// 识别出的源容器。
    pub kind: Option<SourceKind>,
    /// 找到并读取过的标签块, 例如 `LIST/INFO`、`id3 (ID3v2.3.0)`。
    pub containers: Vec<String>,
    /// 形如 `IART -> TPE1` 的键映射记录。
    pub mapped: Vec<String>,
    /// 原样透传的目标帧 ID。
    pub carried: Vec<String>,
    /// 源键与它没有进入结果的原因。
    pub skipped: Vec<(String, String)>,
    /// 值得和标签摘要一起展示的补充说明。
    pub notes: Vec<String>,
}

impl SourceReport {
    fn container(&mut self, text: impl Into<String>) {
        self.containers.push(text.into());
    }

    fn map(&mut self, key: &str, target: &str) {
        self.mapped.push(format!("{key} -> {target}"));
    }

    fn carry(&mut self, frame_id: &str) {
        self.carried.push(frame_id.to_string());
    }

    fn skip(&mut self, key: impl Into<String>, reason: impl Into<String>) {
        self.skipped.push((key.into(), reason.into()));
    }

    fn note(&mut self, text: impl Into<String>) {
        self.notes.push(text.into());
    }

    /// 没有发现任何标签内容。
    ///
    /// 只看内容和报告项: 认出一个容器但没有可用标签 (`kind` 已置位) 同样算空。
    pub fn is_empty(&self) -> bool {
        self.containers.is_empty()
            && self.mapped.is_empty()
            && self.carried.is_empty()
            && self.skipped.is_empty()
            && self.notes.is_empty()
    }

    /// 追加在 CLI 元数据摘要之后的人类可读块。
    pub fn render(&self) -> String {
        let mut out = String::new();
        if let Some(kind) = self.kind {
            out.push_str(&format!("--- 源容器 ---\n{}", kind.label()));
            if !self.containers.is_empty() {
                out.push_str(&format!(": {}", self.containers.join(", ")));
            }
            out.push('\n');
        }
        if !self.mapped.is_empty() {
            out.push_str(&format!("--- 字段映射 ---\n{}\n", self.mapped.join("\n")));
        }
        if !self.carried.is_empty() {
            out.push_str(&format!("--- 原样保留 ---\n{}\n", self.carried.join(" ")));
        }
        for (key, reason) in &self.skipped {
            out.push_str(&format!("跳过 {key}: {reason}\n"));
        }
        for note in &self.notes {
            out.push_str(&format!("提示 {note}\n"));
        }
        out
    }
}

/// 随机读取的字节来源, 让内存切片与磁盘文件共用同一套遍历逻辑。
trait ByteSource {
    fn length(&self) -> u64;
    fn read(&mut self, offset: u64, size: u64) -> Option<Vec<u8>>;
}

impl ByteSource for File {
    fn length(&self) -> u64 {
        self.metadata().map_or(0, |meta| meta.len())
    }

    fn read(&mut self, offset: u64, size: u64) -> Option<Vec<u8>> {
        if size > MAX_CHUNK_BYTES {
            return None;
        }
        let mut buffer = vec![0u8; size as usize];
        self.seek(SeekFrom::Start(offset)).ok()?;
        if buffer.is_empty() {
            return Some(buffer);
        }
        self.read_exact(&mut buffer).ok()?;
        Some(buffer)
    }
}

struct ByteArray<'a> {
    data: &'a [u8],
}

impl ByteSource for ByteArray<'_> {
    fn length(&self) -> u64 {
        self.data.len() as u64
    }

    fn read(&mut self, offset: u64, size: u64) -> Option<Vec<u8>> {
        if size > MAX_CHUNK_BYTES {
            return None;
        }
        let start = usize::try_from(offset).ok()?;
        if start > self.data.len() {
            return None;
        }
        let len = std::cmp::min(size as usize, self.data.len() - start);
        Some(self.data[start..start + len].to_vec())
    }
}

/// RIFF/WAVE 里找不到任何标签块。
const NO_RIFF_TAG: &str = "输入 WAV 不含 id3 或 LIST/INFO 标签块";

/// 读取源文件的标签, 并报告它来自哪个容器。
pub fn load_file(path: &Path) -> MetaResult<(Tag, SourceReport)> {
    let mut file = File::open(path).map_err(|error| format!("读取 {path:?} 失败: {error}"))?;
    if riff_version(&mut file).is_some() {
        let loaded = load_riff(&mut file)?;
        if loaded.1.containers.is_empty() {
            return Err(NO_RIFF_TAG.to_string());
        }
        return Ok(loaded);
    }
    drop(file);
    let raw = std::fs::read(path).map_err(|error| error.to_string())?;
    load_bytes(&raw)
}

/// 只回答“这个文件里有没有标签”, 供编码后的一句提示使用。
pub fn probe(path: &Path) -> MetaResult<SourceReport> {
    let mut file = File::open(path).map_err(|error| format!("读取 {path:?} 失败: {error}"))?;
    if riff_version(&mut file).is_some() {
        return load_riff(&mut file).map(|(_, report)| report);
    }
    Ok(SourceReport::default())
}

/// 从内存中的完整文件识别并导入标签。
pub fn load_bytes(raw: &[u8]) -> MetaResult<(Tag, SourceReport)> {
    if is_riff(raw) {
        let mut source = ByteArray { data: raw };
        let (tag, mut report) = load_riff(&mut source)?;
        if report.containers.is_empty() {
            return Err(NO_RIFF_TAG.to_string());
        }
        report.kind = Some(SourceKind::Riff);
        return Ok((tag, report));
    }
    let tag = crate::metadata::load_source_tag_bytes(raw)?;
    let mut report = SourceReport::default();
    let head = slice_at(raw, 0, 4);
    if head == *b"fLaC" {
        report.kind = Some(SourceKind::Flac);
        report.container("Vorbis comment");
    } else {
        report.kind = Some(SourceKind::Id3);
        report.container(latin1_decode(slice_at(raw, 0, 3)));
    }
    Ok((tag, report))
}

fn is_riff(raw: &[u8]) -> bool {
    raw.len() >= 12 && &raw[0..4] == b"RIFF" && &raw[8..12] == b"WAVE"
}

fn riff_version<S: ByteSource + ?Sized>(source: &mut S) -> Option<[u8; 12]> {
    let head = source.read(0, 12)?;
    if head.len() != 12 || !is_riff(&head) {
        return None;
    }
    let mut fixed = [0u8; 12];
    fixed.copy_from_slice(&head);
    Some(fixed)
}

/// 一个顶层或 LIST 内的子块。
#[derive(Clone, Copy, Debug)]
struct Chunk {
    id: [u8; 4],
    offset: u64,
    size: u64,
}

/// 遍历 `[start, end)` 内的 RIFF 块。
///
/// 与参考前端 `wave.open` 不同, 这里**不**在 `data` 处停下: 标签块在 `data` 之后的
/// 文件很常见。顶层 RIFF 长度字段也经常被事后打标签的工具写坏, 所以真正的边界取
/// 文件实际长度, 声明长度越界时截断并结束遍历。
fn walk<S: ByteSource + ?Sized>(source: &mut S, start: u64, end: u64) -> (Vec<Chunk>, bool) {
    let mut chunks = Vec::new();
    let mut truncated = false;
    let mut pos = start;
    while pos.saturating_add(8) <= end && chunks.len() < MAX_CHUNKS {
        let Some(header) = source.read(pos, 8) else {
            break;
        };
        if header.len() != 8 {
            break;
        }
        let id = [header[0], header[1], header[2], header[3]];
        let declared = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as u64;
        let body = pos + 8;
        if declared.saturating_add(declared & 1) > end.saturating_sub(body) {
            chunks.push(Chunk {
                id,
                offset: body,
                size: end.saturating_sub(body),
            });
            truncated = true;
            break;
        }
        chunks.push(Chunk {
            id,
            offset: body,
            size: declared,
        });
        pos = body + declared + (declared & 1);
    }
    (chunks, truncated)
}

fn chunk_name(id: &[u8; 4]) -> String {
    latin1_decode(id)
}

fn is_id3_chunk(name: &str) -> bool {
    name.eq_ignore_ascii_case("id3 ")
}

/// 一帧占据的"槽位"。
///
/// 大多数帧按 ID 唯一; `TXXX`/`COMM`/`USLT` 是"以短描述为键"的多值帧, 只有
/// (ID, 短描述) 相同才算冲突, 否则 `IENG`/`ISFT`/`IKEY` 三个不同的 `TXXX` 会互相
/// 挤掉。LAME 的 `FrameDataNode`(fid + dsc + txt) 与 rune 的 `TXXX:<desc>` 寻址
/// 都把短描述当作帧身份的一部分, 没有谁按 ID 去过重。
fn frame_slot(frame: &Frame) -> (String, String) {
    let start = match frame.id.as_str() {
        "TXXX" => 1,
        "COMM" | "USLT" => 4,
        _ => return (frame.id.clone(), String::new()),
    };
    let enc = frame.data.first().copied().unwrap_or(0);
    let body = slice_at(&frame.data, start, frame.data.len());
    let description = split_encoded(enc, body)
        .ok()
        .and_then(|(head, _)| decode_text(enc, &head).ok())
        // 解析不出描述时退回原始字节: 宁可看起来奇怪, 也不能把两帧当成一帧。
        .unwrap_or_else(|| latin1_decode(body));
    (frame.id.clone(), description)
}

fn load_riff<S: ByteSource + ?Sized>(source: &mut S) -> MetaResult<(Tag, SourceReport)> {
    let mut report = SourceReport {
        kind: Some(SourceKind::Riff),
        ..SourceReport::default()
    };
    let file_len = source.length();
    let (chunks, truncated) = walk(source, 12, file_len);
    let mut embedded: Vec<Frame> = Vec::new();
    let mut listed: Vec<(String, Frame)> = Vec::new();
    for chunk in chunks {
        let name = chunk_name(&chunk.id);
        if is_id3_chunk(&name) {
            let Some(body) = source.read(chunk.offset, chunk.size) else {
                report.skip(name, "块体读取失败");
                continue;
            };
            report.container(format!("{name} ({})", id3_label(&body)));
            embedded = import_id3(&body, &mut report)?;
        } else if name == "LIST" {
            let Some(body) = source.read(chunk.offset, std::cmp::min(chunk.size, MAX_LIST_BYTES))
            else {
                report.skip(name, "块体读取失败");
                continue;
            };
            if body.len() < 4 || &body[0..4] != b"INFO" {
                continue;
            }
            report.container("LIST/INFO");
            listed = import_info(&body[4..], &mut report);
        }
    }
    if truncated {
        report.note("RIFF 内有块的声明长度越过文件末尾, 之后的块无法读取");
    }
    let mut tag = Tag::new();
    for frame in &embedded {
        report.carry(&frame.id);
        tag.frames.push(frame.clone());
    }
    let mut taken: Vec<((String, String), String)> = embedded
        .iter()
        .map(|frame| (frame_slot(frame), "`id3` 块".to_string()))
        .collect();
    for (key, frame) in listed {
        let slot = frame_slot(&frame);
        if let Some((_, winner)) = taken.iter().find(|(taken, _)| *taken == slot) {
            report.skip(&key, format!("{} 已由 {winner}提供", frame.id));
            continue;
        }
        taken.push((slot, format!("`LIST/INFO` 的 {key}")));
        tag.frames.push(frame);
    }
    Ok((tag, report))
}

fn id3_label(body: &[u8]) -> String {
    if body.len() >= 5 && &body[0..3] == b"ID3" {
        format!("ID3v2.{}.{}", body[3], body[4])
    } else {
        "无 ID3v2 头".to_string()
    }
}

/// 去掉整块 unsynchronisation: `FF 00` -> `FF`。
fn desynchronise(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        out.push(bytes[index]);
        if bytes[index] == 0xFF && bytes.get(index + 1) == Some(&0) {
            index += 2;
        } else {
            index += 1;
        }
    }
    out
}

fn be_u32(bytes: &[u8]) -> MetaResult<usize> {
    let raw: [u8; 4] = bytes
        .get(..4)
        .and_then(|slice| slice.try_into().ok())
        .ok_or_else(|| "ID3 帧头不足 4 字节".to_string())?;
    Ok(u32::from_be_bytes(raw) as usize)
}

/// 把 `id3 ` 块里的 v2.2/v2.3/v2.4 帧归一化成无标志的 ID3v2.3 帧。
fn import_id3(body: &[u8], report: &mut SourceReport) -> MetaResult<Vec<Frame>> {
    if body.len() < 10 || &body[0..3] != b"ID3" {
        report.skip("id3", "块体不是 ID3v2 标签");
        return Ok(Vec::new());
    }
    let major = body[3];
    let flags = body[5];
    if !(2..=4).contains(&major) {
        report.skip("id3", format!("不支持 ID3v2.{major}"));
        return Ok(Vec::new());
    }
    if major == 2 && flags & 0x40 != 0 {
        // v2.2 的 bit 6 表示整个标签体被 zlib 压缩, 没有帧头可走。
        report.skip("id3", "ID3v2.2 压缩标签不支持");
        return Ok(Vec::new());
    }
    let declared = sync_decode(slice_at(body, 6, 4))?;
    let raw_region = slice_at(body, 10, declared).to_vec();
    let global_unsync = flags & 0x80 != 0;
    // v2.2/v2.3 的未同步化作用在整块标签体上; v2.4 明确改为逐帧作用,
    // 头部标志只表示"所有帧都各自未同步化", 先把整块拆一次会让帧边界错位。
    let region = if global_unsync && major < 4 {
        report.note("id3 块使用了整块 unsynchronisation, 已还原");
        desynchronise(&raw_region)
    } else {
        if global_unsync {
            report.note("ID3v2.4 头部 unsynchronisation 标志按帧还原");
        }
        raw_region
    };
    let mut pos = 0usize;
    if major >= 3 && flags & 0x40 != 0 {
        // 扩展头: v2.3 的长度不含长度字段本身, v2.4 用 syncsafe 且含自身。
        let ext = slice_at(&region, 0, 4);
        pos = if major == 3 {
            4 + be_u32(ext)?
        } else {
            sync_decode(ext)?
        }
        .min(region.len());
    }
    let id_len = if major == 2 { 3 } else { 4 };
    let header_len = if major == 2 { 6 } else { 10 };
    let mut frames: Vec<Frame> = Vec::new();
    let mut cleared = 0usize;
    let mut grouped = 0usize;
    let mut dli_stripped = 0usize;
    let mut unsynced = 0usize;
    while pos + header_len <= region.len() {
        if region[pos] == 0 {
            break;
        }
        let raw_id = latin1_decode(slice_at(&region, pos, id_len));
        let size = if major == 2 {
            be_u24(slice_at(&region, pos + 3, 3))
        } else if major == 3 {
            be_u32(slice_at(&region, pos + 4, 4))?
        } else {
            match sync_decode(slice_at(&region, pos + 4, 4)) {
                Ok(size) => size,
                Err(error) => {
                    report.skip(raw_id, format!("帧长度不是 syncsafe: {error}"));
                    break;
                }
            }
        };
        let frame_flags = if major == 2 {
            [0, 0]
        } else {
            [region[pos + 8], region[pos + 9]]
        };
        let data_at = pos + header_len;
        let Some(stop) = data_at.checked_add(size) else {
            report.skip(raw_id, "帧长度越界");
            break;
        };
        if size == 0 || stop > region.len() {
            report.skip(raw_id, "帧长度越界");
            break;
        }
        pos = stop;
        let mut data = region[data_at..stop].to_vec();
        // 压缩/加密无法还原, 只能丢帧并报告。分组标识与数据长度指示 (DLI)
        // 是帧数据前面的定长字段, 可以剥离; 帧级 unsynchronisation 可逆。
        // 其余状态/保留位对无标志的目标容器没有意义, 清零即可。
        if major == 3 {
            if frame_flags[1] & 0xC0 != 0 {
                report.skip(raw_id, "帧带压缩/加密标志, 无法还原");
                continue;
            }
            if frame_flags[1] & 0x20 != 0 {
                if data.is_empty() {
                    report.skip(raw_id, "分组标识缺失");
                    continue;
                }
                data.drain(..1);
                grouped += 1;
            }
            if frame_flags[1] & 0x1F != 0 {
                cleared += 1;
            }
        } else if major == 4 {
            if frame_flags[1] & 0x0C != 0 {
                report.skip(raw_id, "帧带压缩/加密标志, 无法还原");
                continue;
            }
            // 帧头声明的是未同步化之后的长度, 所以先按帧还原再剥前置字段。
            if frame_flags[1] & 0x02 != 0 || global_unsync {
                data = desynchronise(&data);
                unsynced += 1;
            }
            if frame_flags[1] & 0x40 != 0 {
                if data.is_empty() {
                    report.skip(raw_id, "分组标识缺失");
                    continue;
                }
                data.drain(..1);
                grouped += 1;
            }
            if frame_flags[1] & 0x01 != 0 {
                if data.len() < 4 {
                    report.skip(raw_id, "数据长度指示 (DLI) 不完整");
                    continue;
                }
                data.drain(..4);
                dli_stripped += 1;
            }
            if frame_flags[1] & 0x30 != 0 {
                cleared += 1;
            }
        }
        if frame_flags[0] & 0xE0 != 0 {
            cleared += 1;
        }
        let Some((id, payload)) = normalize_frame(major, &raw_id, data, report) else {
            continue;
        };
        match Frame::new(&id, payload) {
            Ok(frame) => frames.push(frame),
            Err(error) => report.skip(id, error),
        }
    }
    if grouped > 0 {
        report.note(format!("{grouped} 帧的分组标识字节已剥离"));
    }
    if dli_stripped > 0 {
        report.note(format!("{dli_stripped} 帧的数据长度指示 (DLI) 已剥离"));
    }
    if unsynced > 0 {
        report.note(format!("{unsynced} 帧的帧级 unsynchronisation 已还原"));
    }
    if cleared > 0 {
        report.note(format!(
            "{cleared} 帧的状态/保留标志位已清零, 目标容器要求无标志帧"
        ));
    }
    Ok(frames)
}

/// v2.2 的三字帧 ID 与 ID3v2.3 的对应关系。
fn expand_v22(id: &str) -> Option<&'static str> {
    Some(match id {
        "TT1" => "TIT1",
        "TT2" => "TIT2",
        "TT3" => "TIT3",
        "TP1" => "TPE1",
        "TP2" => "TPE2",
        "TP3" => "TPE3",
        "TP4" => "TPE4",
        "TCM" => "TCOM",
        "TCO" => "TCON",
        "TCR" => "TCOP",
        "TEN" => "TENC",
        "TLA" => "TLAN",
        "TLE" => "TLEN",
        "TL1" => "TOLY",
        "TMT" => "TMED",
        "TOF" => "TOFN",
        "TOA" => "TOPE",
        "TOL" => "TOLY",
        "TOR" => "TORY",
        "TRK" => "TRCK",
        "TRC" => "TSRC",
        "TSS" => "TSSE",
        "TKE" => "TKEY",
        "TYE" => "TYER",
        "TDA" => "TDAT",
        "TIM" => "TIME",
        "TDT" => "TDRT",
        "IPL" => "IPLS",
        "MVN" => "MVNM",
        "MVI" => "MVIN",
        "WAR" => "WOAR",
        "WCM" => "WCOM",
        "WCP" => "WCOP",
        "WPB" => "WPUB",
        "WAF" => "WOAF",
        "WAS" => "WAUD",
        _ => return None,
    })
}

/// 把源帧变成目标帧 ID + 载荷; `None` 表示已经写进 [`SourceReport::skipped`]。
fn normalize_frame(
    major: u8,
    raw_id: &str,
    data: Vec<u8>,
    report: &mut SourceReport,
) -> Option<(String, Vec<u8>)> {
    if major != 2 {
        if !is_frame_id(raw_id) {
            report.skip(raw_id, "帧 ID 不是 A-Z0-9 四字符");
            return None;
        }
        return Some((raw_id.to_string(), data));
    }
    if raw_id == "PIC" {
        let Some(payload) = picture_from_v22(&data) else {
            report.skip(raw_id, "PIC 帧结构不完整");
            return None;
        };
        return Some(("APIC".to_string(), payload));
    }
    if raw_id == "COM" || raw_id == "ULT" {
        let target = if raw_id == "COM" { "COMM" } else { "USLT" };
        let Some(payload) = comment_from_v22(&data) else {
            report.skip(raw_id, "注释帧结构不完整");
            return None;
        };
        return Some((target.to_string(), payload));
    }
    match expand_v22(raw_id) {
        Some(id) => Some((id.to_string(), data)),
        None => {
            report.skip(raw_id, "ID3v2.2 帧没有 v2.3 对应");
            None
        }
    }
}

fn mime_for(format: &str) -> String {
    let lowered = format.to_ascii_lowercase();
    match lowered.as_str() {
        "jpg" | "jpeg" => "image/jpeg".to_string(),
        "png" => "image/png".to_string(),
        other => format!("image/{other}"),
    }
}

/// ID3v2.2 `PIC` 的数据布局与 v2.3 `APIC` 不同: 三字符图像格式要展开成 MIME。
fn picture_from_v22(data: &[u8]) -> Option<Vec<u8>> {
    let enc = *data.first()?;
    let format = latin1_decode(slice_at(data, 1, 3));
    let kind = *data.get(4)?;
    let (desc_bytes, image) = split_encoded(enc, slice_at(data, 5, data.len())).ok()?;
    let description = decode_text(enc, &desc_bytes).unwrap_or_default();
    let mut out = vec![0x02u8];
    out.extend_from_slice(mime_for(&format).as_bytes());
    out.push(0);
    out.push(kind);
    out.extend_from_slice(&utf16be_encode(&description));
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&image);
    Some(out)
}

/// ID3v2.2 的注释帧没有短描述字段, 补一个空的以凑出 v2.3 布局。
fn comment_from_v22(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 4 {
        return None;
    }
    let enc = data[0];
    let language = slice_at(data, 1, 3).to_vec();
    let text = decode_text(enc, slice_at(data, 4, data.len())).ok()?;
    let mut out = vec![0x02u8];
    out.extend_from_slice(&language);
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&utf16be_encode(&text));
    Some(out)
}

/// `LIST/INFO` 的四字符键与目标帧。第二项非空时该键落到带描述的 `TXXX`。
fn info_mapping(key: &str) -> (&'static str, Option<&'static str>) {
    match key {
        "INAM" => ("TIT2", None),
        "IART" => ("TPE1", None),
        "IPRD" => ("TALB", None),
        "IGNR" => ("TCON", None),
        "ITRK" => ("TRCK", None),
        "ICRD" => ("TYER", None),
        "ICMT" => ("COMM", None),
        "ICOP" => ("TCOP", None),
        "ITLY" => ("USLT", None),
        "ISBJ" => ("TIT3", None),
        "ILNG" => ("TLAN", None),
        "IMED" => ("TMED", None),
        "IENG" => ("TXXX", Some("encoded_by")),
        "ISFT" => ("TXXX", Some("software")),
        "IKEY" => ("TXXX", Some("keywords")),
        _ => ("TXXX", None),
    }
}

/// RIFF INFO 文本的规范编码是单字节, 但写标签的程序大多直接写 UTF-8。
/// 能按 UTF-8 完整解码就按 UTF-8 读, 否则退回单字节 (Latin-1)。
/// 纯 ASCII 时两种读法相同, 所以不存在歧义。
fn clean_info_text(bytes: &[u8]) -> String {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => latin1_decode(bytes),
    };
    let text = text.trim_end_matches('\0');
    text.trim().to_string()
}

fn info_frame(key: &str, value: &str) -> MetaResult<(String, Frame)> {
    let (frame_id, description) = info_mapping(key);
    if frame_id == "TXXX" {
        let label = description.map_or_else(|| key.to_ascii_lowercase(), |name| name.to_string());
        let mut data = vec![0x02u8];
        data.extend_from_slice(&utf16be_encode(&label));
        data.extend_from_slice(&[0, 0]);
        data.extend_from_slice(&utf16be_encode(value));
        return Ok((format!("TXXX:{label}"), Frame::new("TXXX", data)?));
    }
    Ok((frame_id.to_string(), text_frame(frame_id, value)?))
}

/// 解析 `LIST` 里 `INFO` 类型的子块。文本编码见 [`clean_info_text`], 统一写成 UTF16BE。
fn import_info(body: &[u8], report: &mut SourceReport) -> Vec<(String, Frame)> {
    let mut out: Vec<(String, Frame)> = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= body.len() {
        let key = latin1_decode(slice_at(body, pos, 4));
        let size = u32::from_le_bytes([body[pos + 4], body[pos + 5], body[pos + 6], body[pos + 7]])
            as usize;
        let data_at = pos + 8;
        let stop = data_at.saturating_add(size).min(body.len());
        let next = data_at.saturating_add(size + (size & 1));
        if size == 0 || stop <= data_at {
            report.skip(key, "空字段");
            pos = next;
            continue;
        }
        let value = clean_info_text(slice_at(body, data_at, stop - data_at));
        if value.is_empty() {
            report.skip(key, "空字段");
            pos = next;
            continue;
        }
        if out.iter().any(|(seen, _)| *seen == key) {
            report.skip(key, "同名键只取第一次出现");
            pos = next;
            continue;
        }
        match info_frame(&key, &value) {
            Ok((target, frame)) => {
                report.map(&key, &target);
                out.push((key, frame));
            }
            Err(error) => report.skip(key, error),
        }
        pos = next;
    }
    out
}

/// FLAC 的 `PICTURE` 元数据块类型。
const FLAC_BLOCK_PICTURE: u8 = 6;

/// 拷出一份 FLAC 字节, 只剔除写入端真正会拒绝的 `PICTURE` 块。
///
/// 只在导入器因为封面报错之后调用: 封面各自是一个独立的事实, 一张不合格的封面
/// 不该连累整份文本标签, 但一张合格的封面也没有理由被顺手丢掉。逐块判定用的正是
/// 参考解析器自己会走的那条路 ([`flac_picture`] + [`Picture::to_frame`]), 不额外
/// 发明规则, 所以同一张封面在哪里被拒、为什么被拒, 与参考实现完全一致。
/// 剔除块之后必须重算流的最后一个块标志, 否则解析器读不到流的结尾。
/// 不是 FLAC、没有需要剔除的封面、或块结构读不通时返回 `None`。
pub fn flac_without_unusable_pictures(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.len() < 4 || &raw[0..4] != b"fLaC" {
        return None;
    }
    let mut out: Vec<u8> = b"fLaC".to_vec();
    let mut kept: Vec<usize> = Vec::new();
    let mut dropped = 0usize;
    let mut off = 4usize;
    loop {
        if raw.len() - off < 4 {
            return None;
        }
        let header = [raw[off], raw[off + 1], raw[off + 2], raw[off + 3]];
        let last = header[0] & 128 != 0;
        let kind = header[0] & 127;
        let size = be_u24(&header[1..]);
        let body = raw.get(off + 4..off + 4 + size)?;
        off += 4 + size;
        // 判定和搬运必须在同一个分支里做完: 封面是流的最后一块时 (最常见的排布),
        // 提前 continue 会跳过 last 标志, 一路读过流末尾。
        let unusable = kind == FLAC_BLOCK_PICTURE
            && flac_picture(body)
                .and_then(|picture| picture.to_frame())
                .is_err();
        if unusable {
            dropped += 1;
        } else {
            kept.push(out.len());
            out.push(kind);
            out.extend_from_slice(&header[1..]);
            out.extend_from_slice(body);
        }
        if last {
            break;
        }
    }
    if dropped == 0 {
        return None;
    }
    *out.get_mut(*kept.last()?)? |= 128;
    Some(out)
}

/// 只剔除写入端真正会拒绝的 `APIC`。判定的依据正是 `set_picture` 自己会走的那条
/// 校验路径 ([`Picture::from_frame`] + [`Picture::to_frame`]), 不额外发明规则。
/// 文本帧一个都不动, 被丢掉封面的事实记进 [`SourceReport`]。
pub fn drop_unusable_pictures(tag: &mut Tag, report: &mut SourceReport) -> usize {
    let mut dropped = 0usize;
    let mut kept: Vec<Frame> = Vec::with_capacity(tag.frames.len());
    for frame in &tag.frames {
        if frame.id != "APIC" {
            kept.push(frame.clone());
            continue;
        }
        match Picture::from_frame(frame).and_then(|picture| picture.to_frame()) {
            Ok(_) => kept.push(frame.clone()),
            Err(error) => {
                report.skip("APIC", error);
                dropped += 1;
            }
        }
    }
    if dropped != 0 {
        tag.frames = kept;
    }
    dropped
}

/// [`load_file`] 的容错版: 封面写不进目标容器时降级为警告, 文本标签照常导入。
///
/// 先按参考语义原样走一遍 [`load_file`], 只有它真的失败才尝试第二次不含封面的读取,
/// 因此参考路径本身逐字节不变。
pub fn load_file_tolerant(path: &Path) -> MetaResult<(Tag, SourceReport)> {
    let error = match load_file(path) {
        Ok(loaded) => return Ok(skip_unusable_pictures(loaded)),
        Err(error) => error,
    };
    let raw = std::fs::read(path).map_err(|_| error.clone())?;
    match retry_without_pictures(&raw, &error) {
        Some(loaded) => Ok(loaded),
        None => Err(error),
    }
}

/// [`load_bytes`] 的容错版, 语义同 [`load_file_tolerant`]。
pub fn load_bytes_tolerant(raw: &[u8]) -> MetaResult<(Tag, SourceReport)> {
    match load_bytes(raw) {
        Ok(loaded) => return Ok(skip_unusable_pictures(loaded)),
        Err(error) => match retry_without_pictures(raw, &error) {
            Some(loaded) => Ok(loaded),
            None => Err(error),
        },
    }
}

/// 封面把整次导入拖垮时的退路: 只针对 FLAC 摘掉不合格的封面重试一次。
fn retry_without_pictures(raw: &[u8], error: &str) -> Option<(Tag, SourceReport)> {
    let leaner = flac_without_unusable_pictures(raw)?;
    let mut loaded = load_bytes(&leaner).ok()?;
    loaded.1.skip("APIC", error);
    loaded.1.note(format!("封面未导入: {error}"));
    Some(loaded)
}

/// 把导入结果里目标容器写不下的封面摘掉, 并把原因留在报告里。
fn skip_unusable_pictures(loaded: (Tag, SourceReport)) -> (Tag, SourceReport) {
    let (mut tag, mut report) = loaded;
    let dropped = drop_unusable_pictures(&mut tag, &mut report);
    if dropped != 0 {
        report.note(format!(
            "{dropped} 张封面不是目标容器支持的完整 JPEG/PNG, 已跳过; 文本标签照常导入"
        ));
    }
    (tag, report)
}

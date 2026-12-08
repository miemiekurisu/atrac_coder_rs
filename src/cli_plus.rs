//! ATRAC3plus 码率档位与 OMA 元数据适配器的命令行支撑。
//!
//! 只被 `main.rs` 引用, 与 LP2 / LP4 编码管线完全隔离: 本模块不读取也不修改
//! `lp2.rs` / `lp4.rs` / `wav.rs` / `writer.rs` / `bits.rs` 的任何既有语义。

use std::path::{Path, PathBuf};

use atrac3::metadata::{
    self, ApplyOptions, ImportPolicy, ImportSource, Oma, Padding, Picture, Tag,
};
use atrac3::tag_source::{self, SourceKind, SourceReport};

/// 参考实现 `atrac_tool.py` 允许的十档 ATRAC3plus 码率 (kbps)。
pub const RATES: [u32; 10] = [32, 48, 64, 96, 128, 160, 192, 256, 320, 352];

/// 校验码率档位。
pub fn check_rate(rate: u32) -> Result<u32, String> {
    if RATES.contains(&rate) {
        return Ok(rate);
    }
    let list: Vec<String> = RATES.iter().map(|value| value.to_string()).collect();
    Err(format!(
        "不支持的 ATRAC3plus 码率 {rate} kbps, 可选 {}",
        list.join(" / ")
    ))
}

/// 命令行收集到的一组元数据操作。默认全空 —— 即完全不写标签与封面。
#[derive(Clone, Default)]
pub struct MetaRequest {
    pub tags: Vec<(String, Option<String>)>,
    pub metadata_from: Option<PathBuf>,
    pub cover: Option<PathBuf>,
    pub remove_cover: bool,
    pub clear: bool,
    pub disabled: bool,
    /// `--keep-tags`: 编码时把输入 WAV 自带的标签带进输出, 解码时把 OMA 标签
    /// 写进 WAV 的 `id3 ` 旁挂块。默认关闭, 因为参考实现的输出就是无标签的。
    pub keep_tags: bool,
    /// `--tag-policy`: 映射表之外的帧如何处理。
    pub policy: TagPolicyArg,
    /// `--strict-tags`: 标签或封面写入失败时让命令返回失败。默认只警告,
    /// 因为封面能不能落进容器和音频编码本身是两件事。
    pub strict_tags: bool,
}

/// `--tag-policy` 的三种取值。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TagPolicyArg {
    /// FLAC / OMA / 纯 ID3 源沿用参考策略以保证字节级复现, 其余容器用宽松策略。
    #[default]
    Auto,
    /// 只导入参考映射表里的字段。
    Reference,
    /// LAME / rune 共识: 整个文本与 URL 帧族原样保留, 其余逐条报告。
    Lenient,
}

impl TagPolicyArg {
    /// 解析 `--tag-policy` 的取值。
    pub fn parse(raw: &str) -> Result<TagPolicyArg, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(TagPolicyArg::Auto),
            "reference" => Ok(TagPolicyArg::Reference),
            "lenient" => Ok(TagPolicyArg::Lenient),
            other => Err(format!(
                "--tag-policy 只能是 auto / reference / lenient, 收到 '{other}'"
            )),
        }
    }

    /// 参考见过的三种容器保持字节级复现, 新容器没有参考行为可对齐。
    fn resolve(self, kind: Option<SourceKind>) -> ImportPolicy {
        match self {
            TagPolicyArg::Reference => ImportPolicy::Reference,
            TagPolicyArg::Lenient => ImportPolicy::Lenient,
            TagPolicyArg::Auto if kind == Some(SourceKind::Riff) => ImportPolicy::Lenient,
            TagPolicyArg::Auto => ImportPolicy::Reference,
        }
    }
}

impl MetaRequest {
    /// 是否真的需要执行一次元数据写入。
    pub fn pending(&self) -> bool {
        !self.disabled
            && (!self.tags.is_empty()
                || self.metadata_from.is_some()
                || self.cover.is_some()
                || self.remove_cover
                || self.clear
                || self.keep_tags)
    }

    /// `--tag NAME=VALUE`
    pub fn push_tag(&mut self, raw: &str) -> Result<(), String> {
        match raw.find('=') {
            Some(at) => {
                let name = raw[..at].trim();
                let value = &raw[at + 1..];
                if name.is_empty() {
                    return Err("--tag 的字段名为空".to_string());
                }
                self.push_assignment(name, Some(value))?;
                Ok(())
            }
            None => Err(format!("--tag 需要 NAME=VALUE 形式, 收到 '{raw}'")),
        }
    }

    /// `--remove-tag NAME`
    pub fn push_removal(&mut self, raw: &str) -> Result<(), String> {
        let name = raw.trim();
        if name.is_empty() {
            return Err("--remove-tag 的字段名为空".to_string());
        }
        self.push_assignment(name, None)
    }

    fn push_assignment(&mut self, name: &str, value: Option<&str>) -> Result<(), String> {
        if let Some(text) = value {
            if text.contains('\0') {
                return Err("标签文本不能包含 NUL 字符".to_string());
            }
            self.tags.push((name.to_string(), Some(text.to_string())));
        } else {
            self.tags.push((name.to_string(), None));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 元数据: 查看 / 写入
// ---------------------------------------------------------------------------

/// 目标容器对 ID3 标签块的支持程度。
///
/// 当前只有 OMA / EA3 有可定位的标签区。AEA (ATRAC1) 与裸码流没有标签区，
/// RIFF/WAVE 的写法与 OMA 完全不同且尚未实现；对这些容器，元数据操作应当是
/// “安全结束”，而不是让一次成功的音频编码因为封面写不进去而失败。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TagTarget {
    Oma,
    Aea,
    Riff,
    Raw,
}

impl TagTarget {
    /// 只按文件头分类，顺序与解码器的容器探测保持一致。
    fn classify(raw: &[u8]) -> TagTarget {
        if Oma::parse(raw).is_ok() {
            TagTarget::Oma
        } else if raw.len() >= 12 && &raw[..4] == b"RIFF" && &raw[8..12] == b"WAVE" {
            TagTarget::Riff
        } else if raw.len() >= 2048 && raw[..4] == [0x00, 0x08, 0x00, 0x00] {
            TagTarget::Aea
        } else {
            TagTarget::Raw
        }
    }

    fn label(self) -> &'static str {
        match self {
            TagTarget::Oma => "OMA/EA3",
            TagTarget::Aea => "AEA (ATRAC1)",
            TagTarget::Riff => "RIFF/WAVE",
            TagTarget::Raw => "裸码流",
        }
    }

    fn holds_tags(self) -> bool {
        matches!(self, TagTarget::Oma)
    }
}

/// 参考 `atrac_tool.py inspect`: 输出容器的元数据摘要。
pub fn inspect(raw: &[u8]) -> Result<String, String> {
    let oma = Oma::parse(raw)?;
    let info = oma.info();
    let mut out = String::new();
    out.push_str(&format!("codec        {}\n", info.codec));
    out.push_str(&format!("ea3_offset   {}\n", info.ea3_offset));
    out.push_str(&format!(
        "frame_bytes  {}   frames {}\n",
        info.frame_bytes, info.frames
    ));
    out.push_str(&format!("audio_sha256 {}\n", info.audio_sha256));
    out.push_str(&format!("payload_sha256 {}\n", info.payload_sha256));
    out.push_str(&format!(
        "tag_bytes    {}\n",
        oma.tag.original.as_ref().map_or(0, |bytes| bytes.len())
    ));
    out.push_str("--- 文本 ---\n");
    if info.tag.text.is_empty() {
        out.push_str("(空)\n");
    }
    for (key, values) in &info.tag.text {
        if values.is_empty() {
            out.push_str(&format!("{key}: (空槽)\n"));
        } else {
            out.push_str(&format!("{key}: {}\n", values.join(" | ")));
        }
    }
    out.push_str("--- 图片 ---\n");
    if info.tag.pictures.is_empty() {
        out.push_str("(空)\n");
    }
    for picture in &info.tag.pictures {
        out.push_str(&format!(
            "APIC kind={} mime={} desc={:?} bytes={} sha256={}\n",
            picture.kind, picture.mime, picture.description, picture.len, picture.sha256
        ));
    }
    if !info.tag.opaque.is_empty() {
        out.push_str("--- 未解析帧 ---\n");
        for frame in &info.tag.opaque {
            out.push_str(&format!(
                "{} len={} flags={} unparsed={}\n",
                frame.id, frame.len, frame.flags, frame.unparsed
            ));
        }
    }
    Ok(out)
}

/// 从源文件读取标签: 参考认识的容器走参考导入器, RIFF/WAVE 由发现层取旁挂块。
pub fn load_source(path: &Path) -> Result<(Tag, SourceReport), String> {
    tag_source::load_file_tolerant(path).map_err(|error| format!("{}: {error}", path.display()))
}

/// 编码前的一句提示: 输入 WAV 自带标签, 但这一次不会写进输出。
pub fn keep_tags_hint(input: &Path, request: &MetaRequest) -> Option<String> {
    if request.keep_tags || request.metadata_from.is_some() || request.clear {
        return None;
    }
    if !has_tags(input) {
        return None;
    }
    let report = tag_source::probe(input).ok()?;
    Some(format!(
        "提示 输入自带标签 ({}) — 默认不写入输出; 需要带上请加 --keep-tags,\n\
         提示 或用 --metadata-from {} 显式导入。",
        report.containers.join(", "),
        input.display()
    ))
}

/// 源文件里是否真的找得到标签块。
pub fn has_tags(path: &Path) -> bool {
    tag_source::probe(path).is_ok_and(|report| !report.containers.is_empty())
}

/// 把 `--keep-tags` 落实成一次真正的导入; 源文件里没有标签时把开关关掉,
/// 免得为一个空标签重写一遍输出文件。
pub fn resolve_keep_tags(request: &mut MetaRequest, input: &Path) {
    if !request.keep_tags || request.metadata_from.is_some() {
        return;
    }
    if has_tags(input) {
        request.metadata_from = Some(input.to_path_buf());
    } else {
        request.keep_tags = false;
    }
}

/// 对已存在的 OMA 文件就地执行元数据操作, 原子替换。
pub fn apply_to_file(
    path: &Path,
    request: &MetaRequest,
    overwrite: bool,
) -> Result<String, String> {
    apply_between(path, path, request, overwrite)
}

/// 读取 input, 应用元数据操作, 写入 output (两者相同即就地原子替换)。
///
/// 封面写不进去不该让整次运行失败: 先原样尝试, 只有失败确实和封面有关时才剥掉封面
/// 重试一次, 文本标签照常写入, 并把没做成的那件事作为警告说清楚。
/// `--strict-tags` 关掉这层退路。
pub fn apply_between(
    input: &Path,
    output: &Path,
    request: &MetaRequest,
    overwrite: bool,
) -> Result<String, String> {
    let raw =
        std::fs::read(input).map_err(|error| format!("读取 {} 失败: {error}", input.display()))?;
    let target = TagTarget::classify(&raw);
    if !target.holds_tags() {
        let message = format!(
            "{} 容器没有文本标签/封面写入区, 本次未写入标签",
            target.label()
        );
        if request.strict_tags {
            return Err(format!("{message} (--strict-tags)"));
        }
        if input != output {
            metadata::atomic_write(output, &raw, overwrite)
                .map_err(|error| format!("写入 {} 失败: {error}", output.display()))?;
        }
        return Ok(format!(
            "警告 {message}, 已安全结束; 音频字节保持不变。\n\
             提示 文本标签与封面仅支持 OMA/EA3; ATRAC1 的 AEA 容器设计上没有图片区。\n"
        ));
    }
    let import = match &request.metadata_from {
        Some(path) => Some(load_source(path)?),
        None => None,
    };
    let mut warnings: Vec<String> = Vec::new();
    let cover = match &request.cover {
        Some(path) => match Picture::from_file(path) {
            Ok(picture) => Some(picture),
            Err(error) => {
                let message = format!("封面 {path:?}: {error}");
                if request.strict_tags {
                    return Err(message);
                }
                warnings.push(message);
                None
            }
        },
        None => None,
    };
    let policy = match &import {
        Some((_, report)) => request.policy.resolve(report.kind),
        None => ImportPolicy::Reference,
    };
    let options = ApplyOptions {
        source: import.as_ref().map(|(tag, _)| ImportSource::Mapped(tag)),
        tags: request.tags.clone(),
        cover,
        remove_cover: request.remove_cover,
        clear: request.clear,
        padding: Padding::Native,
        policy,
    };
    let (updated, merge) = match metadata::apply_ops_report(&raw, &options) {
        Ok(applied) => applied,
        Err(error) => {
            if request.strict_tags || !involves_pictures(request, &import) {
                return Err(error);
            }
            let mut stripped = import.as_ref().map(|(tag, _)| tag.clone());
            if let Some(tag) = &mut stripped {
                tag.frames.retain(|frame| frame.id != "APIC");
            }
            let fallback = ApplyOptions {
                source: stripped.as_ref().map(ImportSource::Mapped),
                tags: request.tags.clone(),
                cover: None,
                remove_cover: false,
                clear: request.clear,
                padding: Padding::Native,
                policy,
            };
            let retried = metadata::apply_ops_report(&raw, &fallback)
                .map_err(|retry| format!("{error} (去掉封面之后重试同样失败: {retry})"))?;
            warnings.push(format!("封面操作没有完成 ({error}), 本次只写了文本标签"));
            retried
        }
    };
    metadata::atomic_write(output, &updated, overwrite)
        .map_err(|error| format!("写入 {} 失败: {error}", output.display()))?;
    let mut report = String::new();
    for warning in &warnings {
        report.push_str(&format!("警告 {warning}\n"));
    }
    if let Some((_, source)) = &import {
        report.push_str(&source.render());
    }
    report.push_str(&merge.render());
    report.push_str(&inspect(&updated)?);
    Ok(report)
}

/// 这一次元数据操作是否真的牵涉封面。只有牵涉封面且失败了才允许剥封面重试,
/// 否则原样把错误抛回, 不掩盖真正的问题。
fn involves_pictures(request: &MetaRequest, import: &Option<(Tag, SourceReport)>) -> bool {
    request.cover.is_some()
        || request.remove_cover
        || import
            .as_ref()
            .is_some_and(|(tag, _)| tag.frames.iter().any(|frame| frame.id == "APIC"))
}

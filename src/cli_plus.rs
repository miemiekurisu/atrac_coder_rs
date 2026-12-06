//! ATRAC3plus 码率档位与 OMA 元数据适配器的命令行支撑。
//!
//! 只被 `main.rs` 引用, 与 LP2 / LP4 编码管线完全隔离: 本模块不读取也不修改
//! `lp2.rs` / `lp4.rs` / `wav.rs` / `writer.rs` / `bits.rs` 的任何既有语义。

use std::path::{Path, PathBuf};

use atrac3::metadata::{self, ApplyOptions, Oma, Padding, Picture};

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
#[derive(Default)]
pub struct MetaRequest {
    pub tags: Vec<(String, Option<String>)>,
    pub metadata_from: Option<PathBuf>,
    pub cover: Option<PathBuf>,
    pub remove_cover: bool,
    pub clear: bool,
    pub disabled: bool,
}

impl MetaRequest {
    /// 是否真的需要执行一次元数据写入。
    pub fn pending(&self) -> bool {
        !self.disabled
            && (!self.tags.is_empty()
                || self.metadata_from.is_some()
                || self.cover.is_some()
                || self.remove_cover
                || self.clear)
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

/// 从源文件读取标签字节 (FLAC / OMA / EA3 / 纯 ID3v2.3)。
pub fn load_source(path: &Path) -> Result<Vec<u8>, String> {
    let raw = std::fs::read(path).map_err(|error| format!("读取 {path:?} 失败: {error}"))?;
    metadata::load_source_tag_bytes(&raw).map(|_| raw)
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
pub fn apply_between(
    input: &Path,
    output: &Path,
    request: &MetaRequest,
    overwrite: bool,
) -> Result<String, String> {
    let raw =
        std::fs::read(input).map_err(|error| format!("读取 {} 失败: {error}", input.display()))?;
    let source = match &request.metadata_from {
        Some(path) => Some(load_source(path)?),
        None => None,
    };
    let cover = match &request.cover {
        Some(path) => {
            Some(Picture::from_file(path).map_err(|error| format!("封面 {path:?}: {error}"))?)
        }
        None => None,
    };
    let options = ApplyOptions {
        source: source.as_deref(),
        tags: request.tags.clone(),
        cover,
        remove_cover: request.remove_cover,
        clear: request.clear,
        padding: Padding::Native,
    };
    let updated = metadata::apply_ops(&raw, &options)?;
    metadata::atomic_write(output, &updated, overwrite)
        .map_err(|error| format!("写入 {} 失败: {error}", output.display()))?;
    Ok(inspect(&updated)?)
}

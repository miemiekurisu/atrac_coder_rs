//! OMA `ea3` metadata adapter, ported 1:1 from the reference
//! `atrac_metadata.py` v0.1 shipped alongside each frozen engine snapshot.
//!
//! Scope: plain ea3/ID3v2.3 frames with `flags == 0`, bare unencrypted EA3 v1
//! headers, lossless tag edits, reference-style UTF16BE (`enc=02`) text frames,
//! JPEG/PNG `APIC` pictures and FLAC/Vorbis comment import.  Unknown frames
//! are preserved byte for byte.  Error strings are reproduced verbatim so the
//! Rust behaviour can be diffed against the reference golden case container.
//!
//! The reference only ever saw three source containers, so everything that
//! maps *between* containers lives in [`crate::tag_source`] plus the additive
//! [`ImportPolicy`]/[`MergeReport`] layer below.  With the default
//! [`ImportPolicy::Reference`] every byte of the reference path is unchanged;
//! [`ImportPolicy::Lenient`] applies the family rule (any `T???`/`W???`/`APIC`
//! frame is carried verbatim) and reports instead of silently dropping.

use crate::sha256::Sha256;
use std::fs;
use std::io::Write;
use std::path::Path;

/// Every reference failure surface is a `ValueError` string.
pub type MetaResult<T> = Result<T, String>;

/// Largest tag size expressible as a 4-byte syncsafe integer.
pub const MAX_TAG: i64 = 0x0fff_ffff;

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
const PNG_IEND: [u8; 8] = [b'I', b'E', b'N', b'D', 0xae, b'B', b'`', 0x82];
const JPEG_SOI: [u8; 3] = [0xff, 0xd8, 0xff];
const EA3_MAGIC: [u8; 3] = *b"ea3";
const ID3_MAGIC: [u8; 3] = *b"ID3";

/// Accepted ATRAC3plus frame sizes, in bytes, as enumerated by the reference.
pub const PLUS_FRAME_BYTES: [usize; 10] = [192, 280, 376, 560, 744, 936, 1120, 1488, 1864, 2048];

/// Key aliases understood by `Tag.set_text`, in reference declaration order.
pub const TEXT_FIELDS: &[(&str, &str)] = &[
    ("title", "TIT2"),
    ("artist", "TPE1"),
    ("album", "TALB"),
    ("albumartist", "TPE2"),
    ("album_artist", "TPE2"),
    ("track", "TRCK"),
    ("tracknumber", "TRCK"),
    ("disc", "TPOS"),
    ("discnumber", "TPOS"),
    ("date", "TYER"),
    ("year", "TYER"),
    ("genre", "TCON"),
    ("composer", "TCOM"),
    ("lyricist", "TEXT"),
    ("copyright", "TCOP"),
    ("publisher", "TPUB"),
    ("isrc", "TSRC"),
    ("subtitle", "TIT3"),
    ("grouping", "TIT1"),
    ("bpm", "TBPM"),
    ("comment", "COMM"),
    ("lyrics", "USLT"),
];

fn text_field(key: &str) -> Option<&'static str> {
    let k = key.to_lowercase();
    TEXT_FIELDS
        .iter()
        .find(|(name, _)| *name == k.as_str())
        .map(|(_, id)| *id)
}

fn resolve_field_id(key: &str) -> String {
    match text_field(key) {
        Some(id) => id.to_string(),
        None => key.to_uppercase(),
    }
}

fn is_text_field_value(id: &str) -> bool {
    TEXT_FIELDS.iter().any(|(_, value)| *value == id)
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finish_hex()
}

pub(crate) fn slice_at(bytes: &[u8], start: usize, len: usize) -> &[u8] {
    let begin = start.min(bytes.len());
    let end = begin.saturating_add(len).min(bytes.len());
    &bytes[begin..end]
}

pub(crate) fn be_u24(bytes: &[u8]) -> usize {
    ((bytes[0] as usize) << 16) | ((bytes[1] as usize) << 8) | bytes[2] as usize
}

fn partition_byte(bytes: &[u8], needle: u8) -> (Vec<u8>, bool, Vec<u8>) {
    match bytes.iter().position(|byte| *byte == needle) {
        Some(at) => (bytes[..at].to_vec(), true, bytes[at + 1..].to_vec()),
        None => (bytes.to_vec(), false, Vec::new()),
    }
}
/// Encode a tag length as the 4-byte ID3 syncsafe integer.
pub fn sync_encode(value: i64) -> MetaResult<[u8; 4]> {
    if value < 0 || value > MAX_TAG {
        return Err("tag exceeds syncsafe length".to_string());
    }
    Ok([
        ((value >> 21) & 127) as u8,
        ((value >> 14) & 127) as u8,
        ((value >> 7) & 127) as u8,
        (value & 127) as u8,
    ])
}

/// Decode a 4-byte ID3 syncsafe integer.
pub fn sync_decode(bytes: &[u8]) -> MetaResult<usize> {
    if bytes.len() != 4 || bytes.iter().any(|byte| byte & 128 != 0) {
        return Err("invalid syncsafe size".to_string());
    }
    Ok(((bytes[0] as usize) << 21)
        | ((bytes[1] as usize) << 14)
        | ((bytes[2] as usize) << 7)
        | bytes[3] as usize)
}

pub(crate) fn latin1_decode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| *byte as char).collect()
}

fn latin1_encode(text: &str) -> Option<Vec<u8>> {
    text.chars()
        .map(|ch| u8::try_from(ch as u32).ok())
        .collect()
}

pub(crate) fn utf16be_encode(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

fn units_to_string(units: &[u16]) -> MetaResult<String> {
    String::from_utf16(units).map_err(|_| "illegal UTF-16 surrogate".to_string())
}

fn utf16_decode(bytes: &[u8], little: bool) -> MetaResult<String> {
    if bytes.len() % 2 != 0 {
        return Err("truncated data".to_string());
    }
    let mut units = Vec::with_capacity(bytes.len() / 2);
    let mut at = 0usize;
    while at + 2 <= bytes.len() {
        let pair = [bytes[at], bytes[at + 1]];
        units.push(if little {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        });
        at += 2;
    }
    units_to_string(&units)
}

fn ascii_decode(bytes: &[u8]) -> MetaResult<String> {
    if bytes.iter().any(|byte| *byte & 0x80 != 0) {
        return Err("'ascii' codec can't decode byte".to_string());
    }
    Ok(bytes.iter().map(|byte| *byte as char).collect())
}

/// Decode one ID3 text payload.  `enc` 3 is accepted for inspection only.
pub fn decode_text(enc: u8, bytes: &[u8]) -> MetaResult<String> {
    match enc {
        0 => Ok(latin1_decode(bytes)),
        1 => {
            if bytes.is_empty() {
                return Ok(String::new());
            }
            let bom = slice_at(bytes, 0, 2);
            if bom != [0xffu8, 0xfe] && bom != [0xfe, 0xff] {
                return Err("UTF16 BOM required".to_string());
            }
            if bom == [0xffu8, 0xfe] {
                utf16_decode(slice_at(bytes, 2, bytes.len()), true)
            } else {
                utf16_decode(slice_at(bytes, 2, bytes.len()), false)
            }
        }
        2 => utf16_decode(bytes, false),
        3 => std::str::from_utf8(bytes)
            .map(|text| text.to_string())
            .map_err(|_| "invalid UTF-8".to_string()),
        _ => Err("unknown text encoding".to_string()),
    }
}

/// Split `enc`-encoded `bytes` on the first NUL terminator.
pub fn split_encoded(enc: u8, bytes: &[u8]) -> MetaResult<(Vec<u8>, Vec<u8>)> {
    let step = if enc == 1 || enc == 2 { 2usize } else { 1usize };
    let term = vec![0u8; step];
    let mut at = 0usize;
    while at + step <= bytes.len() {
        if bytes[at..at + step] == term[..] {
            return Ok((bytes[..at].to_vec(), bytes[at + step..].to_vec()));
        }
        at += step;
    }
    Err("missing encoded terminator".to_string())
}
pub(crate) fn is_frame_id(id: &str) -> bool {
    id.len() == 4
        && id
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

/// One ID3v2.3 frame: ASCII id, raw payload and the two raw flag bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub id: String,
    pub data: Vec<u8>,
    pub flags: [u8; 2],
}

impl Frame {
    /// Build an unflagged frame, applying the reference validations.
    pub fn new(id: &str, data: Vec<u8>) -> MetaResult<Frame> {
        Frame::with_flags(id, data, [0, 0])
    }

    /// Build a frame with explicit flag bytes (used when parsing).
    pub fn with_flags(id: &str, data: Vec<u8>, flags: [u8; 2]) -> MetaResult<Frame> {
        if !is_frame_id(id) {
            return Err("bad frame ID/flags".to_string());
        }
        if data.is_empty() {
            return Err("empty frame data".to_string());
        }
        Ok(Frame {
            id: id.to_string(),
            data,
            flags,
        })
    }

    /// `id + BE u32 size + flags + data`.
    pub fn serialize(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(10 + self.data.len());
        out.extend_from_slice(self.id.as_bytes());
        out.extend_from_slice(&(self.data.len() as u32).to_be_bytes());
        out.extend_from_slice(&self.flags);
        out.extend_from_slice(&self.data);
        out
    }

    /// Decode the textual value of a text-like frame.
    pub fn text(&self) -> MetaResult<String> {
        if self.flags[1] != 0 || self.id == "APIC" {
            return Err("unsupported encoded frame".to_string());
        }
        let (enc, body) = if self.id == "COMM" || self.id == "USLT" {
            (self.data[0], slice_at(&self.data, 4, self.data.len()))
        } else if self.id == "TXXX" {
            (self.data[0], slice_at(&self.data, 1, self.data.len()))
        } else {
            if !self.id.starts_with('T') {
                return Err("not text frame".to_string());
            }
            (self.data[0], slice_at(&self.data, 1, self.data.len()))
        };
        let value = if self.id == "TXXX" || self.id == "COMM" || self.id == "USLT" {
            let (_, rest) = split_encoded(enc, body)?;
            decode_text(enc, &rest)?
        } else {
            decode_text(enc, body)?
        };
        Ok(value.trim_end_matches('\0').to_string())
    }
}

/// Validate an embedded image the way the reference does: full JPEG or PNG.
pub fn check_picture(mime: &str, bytes: &[u8]) -> MetaResult<()> {
    let jpeg =
        mime == "image/jpeg" && bytes.starts_with(&JPEG_SOI) && bytes.ends_with(&[0xff, 0xd9]);
    if jpeg {
        return Ok(());
    }
    let png =
        mime == "image/png" && bytes.starts_with(&PNG_SIGNATURE) && bytes.ends_with(&PNG_IEND);
    if png {
        return Ok(());
    }
    Err("expected complete JPEG or PNG image (signature/end marker check)".to_string())
}

/// An `APIC` picture with decoded description.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub mime: String,
    pub kind: i64,
    pub description: String,
    pub data: Vec<u8>,
}

impl Picture {
    /// Serialise into an `APIC` frame, preferring latin-1 for the description.
    pub fn to_frame(&self) -> MetaResult<Frame> {
        check_picture(&self.mime, &self.data)?;
        if self.kind < 0 || self.kind > 20 || self.description.contains('\0') {
            return Err("invalid picture type/description".to_string());
        }
        let (desc, enc, term): (Vec<u8>, u8, &[u8]) = match latin1_encode(&self.description) {
            Some(raw) => (raw, 0, b"\0"),
            None => (utf16be_encode(&self.description), 2, b"\0\0"),
        };
        let mut data = Vec::with_capacity(3 + self.mime.len() + desc.len() + self.data.len());
        data.push(enc);
        data.extend_from_slice(self.mime.as_bytes());
        data.push(0);
        data.push(self.kind as u8);
        data.extend_from_slice(&desc);
        data.extend_from_slice(term);
        data.extend_from_slice(&self.data);
        Frame::new("APIC", data)
    }

    /// Parse an `APIC` frame back into a picture.
    pub fn from_frame(frame: &Frame) -> MetaResult<Picture> {
        if frame.id != "APIC" || frame.flags[1] != 0 {
            return Err("not plain APIC".to_string());
        }
        let enc = frame.data[0];
        let (mime, sep, rest) = partition_byte(slice_at(&frame.data, 1, frame.data.len()), 0);
        if !sep || rest.is_empty() {
            return Err("malformed APIC".to_string());
        }
        let (desc, image) = split_encoded(enc, slice_at(&rest, 1, rest.len()))?;
        Ok(Picture {
            mime: ascii_decode(&mime)?,
            kind: rest[0] as i64,
            description: decode_text(enc, &desc)?,
            data: image,
        })
    }

    /// Build a picture from raw image bytes, sniffing JPEG/PNG like the reference.
    pub fn from_bytes(data: Vec<u8>, kind: i64, description: &str) -> MetaResult<Picture> {
        let mime = if data.starts_with(&JPEG_SOI) {
            "image/jpeg"
        } else if data.starts_with(&PNG_SIGNATURE) {
            "image/png"
        } else {
            ""
        };
        check_picture(mime, &data)?;
        Ok(Picture {
            mime: mime.to_string(),
            kind,
            description: description.to_string(),
            data,
        })
    }

    /// Reference `Picture.from_file` (default `kind = 3`, empty description).
    pub fn from_file(path: &Path) -> MetaResult<Picture> {
        let data = fs::read(path).map_err(|err| err.to_string())?;
        Picture::from_bytes(data, 3, "")
    }
}

/// Build a reference-style text frame; writes are always `enc=02` UTF16BE.
pub fn text_frame(id: &str, value: &str) -> MetaResult<Frame> {
    if value.contains('\0') {
        return Err("text must be a NUL-free string".to_string());
    }
    let mut data = vec![0x02u8];
    if id == "COMM" || id == "USLT" {
        data.extend_from_slice(b"eng\0\0");
    } else if !id.starts_with('T') || id == "TXXX" {
        return Err("use a standard text frame ID".to_string());
    }
    data.extend_from_slice(&utf16be_encode(value));
    Frame::new(id, data)
}
/// Trailing padding policy for `Tag::serialize`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Padding {
    /// Observed native layout: 3072-byte minimum, 1024-byte alignment.
    #[default]
    Native,
    /// Emit exactly the frames and nothing else.
    None,
}

/// Decoded summary of one picture frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PictureInfo {
    pub mime: String,
    pub kind: i64,
    pub description: String,
    pub len: usize,
    pub sha256: String,
}

/// A frame the adapter cannot interpret (or could not decode).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpaqueFrame {
    pub id: String,
    pub len: usize,
    pub flags: String,
    pub unparsed: bool,
}

/// Decoded view of a tag; `text` keeps first-appearance frame order.
#[derive(Clone, Debug, Default)]
pub struct TagInfo {
    pub text: Vec<(String, Vec<String>)>,
    pub pictures: Vec<PictureInfo>,
    pub opaque: Vec<OpaqueFrame>,
}

impl TagInfo {
    fn ensure_text(&mut self, id: &str) {
        if !self.text.iter().any(|(key, _)| key == id) {
            self.text.push((id.to_string(), Vec::new()));
        }
    }

    fn append_text(&mut self, id: &str, value: String) {
        match self.text.iter_mut().find(|(key, _)| key == id) {
            Some((_, values)) => values.push(value),
            None => self.text.push((id.to_string(), vec![value])),
        }
    }

    fn push_opaque(&mut self, frame: &Frame, unparsed: bool) {
        self.opaque.push(OpaqueFrame {
            id: frame.id.clone(),
            len: frame.data.len(),
            flags: hex_lower(&frame.flags),
            unparsed,
        });
    }
}

/// A tag block plus the untouched bytes it was parsed from.
#[derive(Clone, Debug)]
pub struct Tag {
    pub frames: Vec<Frame>,
    pub magic: Vec<u8>,
    pub original: Option<Vec<u8>>,
    pub original_frames: Vec<Frame>,
}

impl Default for Tag {
    fn default() -> Tag {
        Tag::new()
    }
}

impl Tag {
    /// An empty tag ready to be filled, defaulting to the `ea3` prefix.
    pub fn new() -> Tag {
        Tag {
            frames: Vec::new(),
            magic: EA3_MAGIC.to_vec(),
            original: None,
            original_frames: Vec::new(),
        }
    }

    /// Set or delete a text field by friendly key or raw frame id.
    pub fn set_text(&mut self, key: &str, value: Option<&str>) -> MetaResult<()> {
        let fid = resolve_field_id(key);
        let replacement = match value {
            Some(text) => Some(text_frame(&fid, text)?),
            None => None,
        };
        self.replace(&fid, replacement)
    }

    /// Replace every frame with `fid`, refusing flagged frames.
    pub fn replace(&mut self, fid: &str, new: Option<Frame>) -> MetaResult<()> {
        let indices: Vec<usize> = self
            .frames
            .iter()
            .enumerate()
            .filter(|(_, frame)| frame.id == fid)
            .map(|(index, _)| index)
            .collect();
        if indices
            .iter()
            .any(|index| self.frames[*index].flags != [0, 0])
        {
            return Err(format!("refusing edit of flagged frame {fid}"));
        }
        let position = indices.first().copied().unwrap_or(self.frames.len());
        self.frames.retain(|frame| frame.id != fid);
        if let Some(frame) = new {
            let at = position.min(self.frames.len());
            self.frames.insert(at, frame);
        }
        Ok(())
    }

    /// Decode every `APIC` frame.
    pub fn pictures(&self) -> MetaResult<Vec<Picture>> {
        let mut out = Vec::new();
        for frame in &self.frames {
            if frame.id == "APIC" {
                out.push(Picture::from_frame(frame)?);
            }
        }
        Ok(out)
    }

    /// Replace the first picture of the same kind, else append.
    pub fn set_picture(&mut self, picture: &Picture) -> MetaResult<()> {
        let new = picture.to_frame()?;
        let mut keep: Vec<Frame> = Vec::with_capacity(self.frames.len());
        let mut added = false;
        for frame in self.frames.clone() {
            if frame.id == "APIC" {
                let existing = Picture::from_frame(&frame)?;
                if existing.kind == picture.kind {
                    if frame.flags != [0, 0] {
                        return Err("refusing edit of flagged APIC".to_string());
                    }
                    if !added {
                        keep.push(new.clone());
                        added = true;
                    }
                    continue;
                }
            }
            keep.push(frame);
        }
        if !added {
            keep.push(new);
        }
        self.frames = keep;
        Ok(())
    }

    /// Drop every (or every matching-kind) `APIC` frame.
    pub fn remove_pictures(&mut self, kind: Option<i64>) -> MetaResult<()> {
        let mut keep: Vec<Frame> = Vec::with_capacity(self.frames.len());
        for frame in self.frames.clone() {
            let mut hit = false;
            if frame.id == "APIC" {
                hit = match kind {
                    None => true,
                    Some(want) => Picture::from_frame(&frame)?.kind == want,
                };
            }
            if hit {
                if frame.flags != [0, 0] {
                    return Err("refusing deletion of flagged APIC".to_string());
                }
            } else {
                keep.push(frame);
            }
        }
        self.frames = keep;
        Ok(())
    }
    /// Serialise the tag block; an untouched parsed tag is returned verbatim.
    pub fn serialize(&self, padding: Padding) -> MetaResult<Vec<u8>> {
        self.serialize_with_magic(padding, &EA3_MAGIC)
    }

    /// Serialise with an explicit 3-byte block prefix.
    ///
    /// The prefix belongs to the *destination container*: a `.oma` always
    /// carries `ea3`, while a WAV `id3 ` chunk requires `ID3`.  `serialize`
    /// keeps requesting `ea3` so reference output stays byte-identical.
    pub fn serialize_with_magic(&self, padding: Padding, magic: &[u8; 3]) -> MetaResult<Vec<u8>> {
        if let Some(original) = &self.original {
            if self.frames == self.original_frames {
                return Ok(original.clone());
            }
        }
        if magic != &EA3_MAGIC && magic != &ID3_MAGIC {
            return Err("标签块前缀只能是 ea3 或 ID3".to_string());
        }
        if self.frames.is_empty() {
            return Ok(Vec::new());
        }
        let mut body: Vec<u8> = Vec::new();
        for frame in &self.frames {
            body.extend_from_slice(&frame.serialize());
        }
        let total = match padding {
            Padding::Native => {
                let aligned = ((body.len() + 10 + 1023) / 1024) * 1024;
                aligned.max(3072)
            }
            Padding::None => body.len() + 10,
        };
        let size = sync_encode(total as i64 - 10)?;
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(magic);
        out.extend_from_slice(&[0x03, 0x00, 0x00]);
        out.extend_from_slice(&size);
        out.extend_from_slice(&body);
        out.resize(total, 0);
        Ok(out)
    }

    /// Decode every frame into a human-inspectable summary.
    pub fn info(&self) -> TagInfo {
        let mut info = TagInfo::default();
        for frame in &self.frames {
            if frame.id == "APIC" {
                match Picture::from_frame(frame) {
                    Ok(picture) => info.pictures.push(PictureInfo {
                        mime: picture.mime,
                        kind: picture.kind,
                        description: picture.description,
                        len: picture.data.len(),
                        sha256: sha256_hex(&picture.data),
                    }),
                    Err(_) => info.push_opaque(frame, true),
                }
                continue;
            }
            if frame.id.starts_with('T') || frame.id == "COMM" || frame.id == "USLT" {
                let value = frame.text();
                info.ensure_text(&frame.id);
                match value {
                    Ok(value) => info.append_text(&frame.id, value),
                    Err(_) => info.push_opaque(frame, true),
                }
                continue;
            }
            info.push_opaque(frame, false);
        }
        info
    }
}

/// Parse a leading `ea3`/`ID3` v2.3 tag; returns it and the audio offset.
pub fn parse_prefix(raw: &[u8]) -> MetaResult<(Tag, usize)> {
    let head = slice_at(raw, 0, 3);
    if head != EA3_MAGIC && head != ID3_MAGIC {
        return Ok((Tag::new(), 0));
    }
    if raw.len() < 10 || slice_at(raw, 3, 3) != [0x03, 0x00, 0x00] {
        return Err(
            "only unflagged ea3/ID3 v2.3 supported; no unsynchronisation, extended header or v2.4"
                .to_string(),
        );
    }
    let end = 10 + sync_decode(slice_at(raw, 6, 4))?;
    if end > raw.len() {
        return Err("truncated tag".to_string());
    }
    let mut pos = 10usize;
    let mut frames: Vec<Frame> = Vec::new();
    while pos < end {
        if raw[pos] == 0 {
            if raw[pos..end].iter().any(|byte| *byte != 0) {
                return Err("nonzero data in padding".to_string());
            }
            break;
        }
        if pos + 10 > end || !is_frame_id(&latin1_decode(slice_at(raw, pos, 4))) {
            return Err("invalid frame header".to_string());
        }
        let size =
            u32::from_be_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]]) as usize;
        let stop = pos + 10 + size;
        if size == 0 || stop > end {
            return Err("bad frame size".to_string());
        }
        frames.push(Frame::with_flags(
            &latin1_decode(slice_at(raw, pos, 4)),
            raw[pos + 10..stop].to_vec(),
            [raw[pos + 8], raw[pos + 9]],
        )?);
        pos = stop;
    }
    let tag = Tag {
        original: Some(raw[..end].to_vec()),
        magic: raw[..3].to_vec(),
        original_frames: frames.clone(),
        frames,
    };
    Ok((tag, end))
}

/// Codec/summary view of a parsed OMA file.
#[derive(Clone, Debug)]
pub struct OmaInfo {
    pub codec: String,
    pub frame_bytes: usize,
    pub frames: usize,
    pub ea3_offset: usize,
    pub audio_sha256: String,
    pub payload_sha256: String,
    pub tag: TagInfo,
}

/// Tag block plus the byte-exact EA3 header and compressed payload.
#[derive(Clone, Debug)]
pub struct Oma {
    pub tag: Tag,
    pub audio: Vec<u8>,
    pub codec: String,
    pub frame_bytes: usize,
}

impl Oma {
    /// Parse tag + EA3 header, recognising LP2, LP4 and ATRAC3plus profiles.
    pub fn parse(raw: &[u8]) -> MetaResult<Oma> {
        let (tag, offset) = parse_prefix(raw)?;
        let audio = &raw[offset.min(raw.len())..];
        if audio.len() < 96 || &audio[..8] != b"EA3\x01\x00\x60\xff\xff" {
            return Err("expected unencrypted 96-byte EA3 v1 header".to_string());
        }
        let par = &audio[32..36];
        let (codec, frame_bytes);
        if par == [0x00u8, 0x00, 0x20, 0x30].as_slice() {
            codec = "ATRAC3 LP2";
            frame_bytes = 384;
        } else if par == [0x00u8, 0x02, 0x20, 0x18].as_slice() {
            codec = "ATRAC3 LP4";
            frame_bytes = 192;
        } else if par[0] == 1 {
            let profile = u32::from_be_bytes([0, par[1], par[2], par[3]]) as usize;
            frame_bytes = ((profile & 1023) + 1) * 8;
            if profile >> 10 != 10 || !PLUS_FRAME_BYTES.contains(&frame_bytes) {
                return Err("unsupported ATRAC3plus profile".to_string());
            }
            codec = "ATRAC3plus";
        } else {
            return Err(format!("unsupported codec profile: {}", hex_lower(par)));
        }
        if (audio.len() - 96) % frame_bytes != 0 {
            return Err("incomplete compressed frame".to_string());
        }
        Ok(Oma {
            tag,
            audio: audio.to_vec(),
            codec: codec.to_string(),
            frame_bytes,
        })
    }

    /// Number of complete compressed frames in the payload.
    pub fn frames(&self) -> usize {
        (self.audio.len() - 96) / self.frame_bytes
    }

    /// Tag block followed by the untouched EA3 header and payload.
    pub fn serialize(&self, padding: Padding) -> MetaResult<Vec<u8>> {
        Ok([self.tag.serialize(padding)?.as_slice(), &self.audio].concat())
    }

    /// Combined container and tag summary.
    pub fn info(&self) -> OmaInfo {
        let payload = slice_at(&self.audio, 96, self.audio.len()).to_vec();
        OmaInfo {
            codec: self.codec.clone(),
            frame_bytes: self.frame_bytes,
            frames: self.frames(),
            ea3_offset: self.tag.original.as_ref().map_or(0, |raw| raw.len()),
            audio_sha256: sha256_hex(&self.audio),
            payload_sha256: sha256_hex(&payload),
            tag: self.tag.info(),
        }
    }
}
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn le_u32(&mut self) -> MetaResult<u64> {
        if self.bytes.len() - self.pos < 4 {
            return Err("truncated Vorbis comment".to_string());
        }
        let value = u32::from_le_bytes([
            self.bytes[self.pos],
            self.bytes[self.pos + 1],
            self.bytes[self.pos + 2],
            self.bytes[self.pos + 3],
        ]) as u64;
        self.pos += 4;
        Ok(value)
    }

    fn take(&mut self, len: u64) -> MetaResult<&'a [u8]> {
        if ((self.bytes.len() - self.pos) as u64) < len {
            return Err("truncated Vorbis comment string".to_string());
        }
        let out = &self.bytes[self.pos..self.pos + len as usize];
        self.pos += len as usize;
        Ok(out)
    }
}

struct PicCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PicCursor<'a> {
    fn number(&mut self) -> MetaResult<usize> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated FLAC picture".to_string());
        }
        let value = u32::from_be_bytes([
            self.bytes[self.pos],
            self.bytes[self.pos + 1],
            self.bytes[self.pos + 2],
            self.bytes[self.pos + 3],
        ]) as usize;
        self.pos += 4;
        Ok(value)
    }

    fn blob(&mut self, len: usize) -> MetaResult<Vec<u8>> {
        if self.pos + len > self.bytes.len() {
            return Err("truncated FLAC picture data".to_string());
        }
        let value = self.bytes[self.pos..self.pos + len].to_vec();
        self.pos += len;
        Ok(value)
    }
}

/// Parse one FLAC `PICTURE` metadata block body.
pub fn flac_picture(bytes: &[u8]) -> MetaResult<Picture> {
    let mut cur = PicCursor { bytes, pos: 0 };
    let kind = cur.number()?;
    let mime_len = cur.number()?;
    let mime = ascii_decode(&cur.blob(mime_len)?)?;
    let desc_len = cur.number()?;
    let description = std::str::from_utf8(&cur.blob(desc_len)?)
        .map(|text| text.to_string())
        .map_err(|_| "invalid UTF-8".to_string())?;
    for _ in 0..4 {
        cur.number()?;
    }
    let image_len = cur.number()?;
    let image = cur.blob(image_len)?;
    if cur.pos != bytes.len() {
        return Err("unexpected picture trailing data".to_string());
    }
    Ok(Picture {
        mime,
        kind: kind as i64,
        description,
        data: image,
    })
}

fn push_comment(map: &mut Vec<(String, Vec<String>)>, key: String, value: String) {
    match map.iter_mut().find(|(name, _)| *name == key) {
        Some((_, values)) => values.push(value),
        None => map.push((key, vec![value])),
    }
}

fn first_comment(map: &[(String, Vec<String>)], key: &str) -> Option<String> {
    map.iter()
        .find(|(name, _)| name == key)
        .and_then(|(_, values)| values.first())
        .cloned()
}

/// Import tags from FLAC / OMA-EA3 / plain ID3v2.3 bytes.
pub fn load_source_tag_bytes(raw: &[u8]) -> MetaResult<Tag> {
    let magic = slice_at(raw, 0, 4);
    if magic == b"fLaC" {
        let mut tag = Tag::new();
        let mut comments: Vec<(String, Vec<String>)> = Vec::new();
        let mut pictures: Vec<Picture> = Vec::new();
        let mut done = false;
        let mut off = 4usize;
        while !done {
            if raw.len() - off < 4 {
                return Err("truncated FLAC metadata".to_string());
            }
            let header = [raw[off], raw[off + 1], raw[off + 2], raw[off + 3]];
            off += 4;
            done = header[0] & 128 != 0;
            let kind = header[0] & 127;
            let len = be_u24(&header[1..]);
            if raw.len() - off < len {
                return Err("truncated FLAC block".to_string());
            }
            let body = &raw[off..off + len];
            off += len;
            if kind == 4 {
                let mut cur = Cursor {
                    bytes: body,
                    pos: 0,
                };
                let vendor_len = cur.le_u32()?;
                cur.take(vendor_len)?;
                let count = cur.le_u32()?;
                if count > ((body.len() - cur.pos) / 4) as u64 {
                    return Err("invalid comment count".to_string());
                }
                for _ in 0..count {
                    let entry_len = cur.le_u32()?;
                    let entry = std::str::from_utf8(cur.take(entry_len)?)
                        .map(|text| text.to_string())
                        .map_err(|_| "invalid UTF-8".to_string())?;
                    if let Some((key, value)) = entry.split_once('=') {
                        push_comment(&mut comments, key.to_lowercase(), value.to_string());
                    }
                }
            } else if kind == 6 {
                pictures.push(flac_picture(body)?);
            }
        }
        for (key, values) in comments.clone() {
            let mapped = TEXT_FIELDS
                .iter()
                .find(|(name, _)| *name == key.as_str())
                .map(|(_, id)| *id);
            match mapped {
                Some(fid) => {
                    let mut value = values.join(" / ");
                    if key == "tracknumber" || key == "discnumber" {
                        let (primary, alternate) = if key == "tracknumber" {
                            ("tracktotal", "totaltracks")
                        } else {
                            ("disctotal", "totaldiscs")
                        };
                        if let Some(total) = first_comment(&comments, primary)
                            .or_else(|| first_comment(&comments, alternate))
                        {
                            if !value.contains('/') {
                                value.push('/');
                                value.push_str(&total);
                            }
                        }
                    }
                    tag.set_text(fid, Some(&value))?;
                }
                None if key != "tracktotal"
                    && key != "disctotal"
                    && key != "totaltracks"
                    && key != "totaldiscs" =>
                {
                    let mut data = vec![0x02u8];
                    data.extend_from_slice(&utf16be_encode(&key));
                    data.extend_from_slice(b"\0\0");
                    data.extend_from_slice(&utf16be_encode(&values.join(" / ")));
                    tag.frames.push(Frame::new("TXXX", data)?);
                }
                None => {}
            }
        }
        for picture in &pictures {
            tag.frames.push(picture.to_frame()?);
        }
        return Ok(tag);
    }
    let head = slice_at(raw, 0, 3);
    if head == ID3_MAGIC || head == EA3_MAGIC {
        let prefix = slice_at(raw, 0, 10).to_vec();
        let size = sync_decode(slice_at(&prefix, 6, 4))?;
        let rest = slice_at(raw, prefix.len(), size).to_vec();
        let combined = [prefix.as_slice(), rest.as_slice()].concat();
        let (parsed, _) = parse_prefix(&combined)?;
        let mut fresh = Tag::new();
        fresh.frames = parsed.frames;
        return Ok(fresh);
    }
    if head == *b"EA3" {
        return Ok(Tag::new());
    }
    Err("source tags supported for FLAC, OMA/EA3 and plain ID3v2.3 only".to_string())
}

/// Reference `load_source_tag` for a file on disk.
pub fn load_source_tag(path: &Path) -> MetaResult<Tag> {
    let raw = fs::read(path).map_err(|err| err.to_string())?;
    load_source_tag_bytes(&raw)
}

/// One complete metadata operation set, mirroring reference `apply_metadata`.
#[derive(Clone, Debug, Default)]
pub struct ApplyOptions<'a> {
    /// Source container to import tags from (`--metadata-from`).
    pub source: Option<ImportSource<'a>>,
    /// Text fields to set, or delete when the value is `None`.
    pub tags: Vec<(String, Option<String>)>,
    /// Cover picture to install (`--cover`).
    pub cover: Option<Picture>,
    /// Drop every plain `APIC` frame (`--remove-cover`).
    pub remove_cover: bool,
    /// Start from an empty tag (`--clear-metadata`).
    pub clear: bool,
    /// Trailing padding policy.
    pub padding: Padding,
    /// How to treat frames the reference mapping table does not know.
    pub policy: ImportPolicy,
}

/// How a source frame outside the reference mapping table is treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ImportPolicy {
    /// `atrac_metadata.py` behaviour: import mapped fields only and drop the
    /// rest in silence.  The golden byte-for-byte replay relies on it, so it
    /// stays the default.
    #[default]
    Reference,
    /// LAME/rune consensus behaviour: admit whole frame *families*
    /// (`T???`, `W???`, `APIC`) verbatim and put everything that is still not
    /// imported into the [`MergeReport`] instead of swallowing it.
    Lenient,
}

/// Where `--metadata-from` gets its frames.
#[derive(Clone, Copy, Debug)]
pub enum ImportSource<'a> {
    /// Reference semantics: raw FLAC / OMA-EA3 / plain ID3v2.3 bytes, parsed
    /// by [`load_source_tag_bytes`] with the frozen error strings.
    ReferenceBytes(&'a [u8]),
    /// Output of [`crate::tag_source`], which already discovered the tag
    /// inside its real container and mapped it onto ID3v2.3 frames.
    Mapped(&'a Tag),
}

/// What an import actually did, so that no source field vanishes silently.
#[derive(Clone, Debug, Default)]
pub struct MergeReport {
    /// Frames copied into the destination tag, in import order.
    pub adopted: Vec<String>,
    /// Frame id (or source key) and the reason it did not make it.
    pub skipped: Vec<(String, String)>,
    /// Free-form remarks worth showing next to the tag summary.
    pub notes: Vec<String>,
}

impl MergeReport {
    fn adopt(&mut self, id: &str) {
        self.adopted.push(id.to_string());
    }

    fn skip(&mut self, id: &str, reason: impl Into<String>) {
        self.skipped.push((id.to_string(), reason.into()));
    }

    fn note(&mut self, text: impl Into<String>) {
        self.notes.push(text.into());
    }

    /// Nothing to report.
    pub fn is_empty(&self) -> bool {
        self.adopted.is_empty() && self.skipped.is_empty() && self.notes.is_empty()
    }

    /// Human-readable block appended to the CLI metadata summary.
    pub fn render(&self) -> String {
        let mut out = String::new();
        if !self.adopted.is_empty() {
            out.push_str(&format!("--- 导入帧 ---\n{}\n", self.adopted.join(" ")));
        }
        for (id, reason) in &self.skipped {
            out.push_str(&format!("跳过 {id}: {reason}\n"));
        }
        for note in &self.notes {
            out.push_str(&format!("提示 {note}\n"));
        }
        out
    }
}

fn unique_frame_ids(frames: &[Frame]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for frame in frames {
        if !ids.iter().any(|id| *id == frame.id) {
            ids.push(frame.id.clone());
        }
    }
    ids
}

/// LAME's family rule: any text (`T???`) or URL (`W???`) frame has a known
/// shape, so it round-trips without being in a field table.  `APIC`/`TXXX`
/// are handled by their own branches.
fn admits_frame_family(id: &str) -> bool {
    id.starts_with('T') || id.starts_with('W')
}

/// Apply metadata operations to an OMA container, bit-exact with the reference.
pub fn apply_ops(raw: &[u8], opts: &ApplyOptions) -> MetaResult<Vec<u8>> {
    apply_ops_report(raw, opts).map(|(bytes, _)| bytes)
}

/// [`apply_ops`] plus a [`MergeReport`] describing every source frame that was
/// adopted or left behind.
pub fn apply_ops_report(raw: &[u8], opts: &ApplyOptions) -> MetaResult<(Vec<u8>, MergeReport)> {
    let mut oma = Oma::parse(raw)?;
    let mut report = MergeReport::default();
    if opts.clear {
        oma.tag = Tag::new();
    }
    if let Some(source) = opts.source {
        let incoming = match source {
            ImportSource::ReferenceBytes(bytes) => load_source_tag_bytes(bytes)?,
            ImportSource::Mapped(tag) => (*tag).clone(),
        };
        if incoming.magic != EA3_MAGIC {
            report.note(format!(
                "源标签前缀 {} 改写为 .oma 容器要求的 ea3",
                latin1_decode(&incoming.magic)
            ));
        }
        // Merge standard fields and APICs, keeping destination private frames.
        for fid in unique_frame_ids(&incoming.frames) {
            if fid == "APIC" {
                for frame in &incoming.frames {
                    if frame.id == fid {
                        match Picture::from_frame(frame) {
                            Ok(picture) => {
                                oma.tag.set_picture(&picture)?;
                                report.adopt("APIC");
                            }
                            Err(error) if opts.policy == ImportPolicy::Lenient => {
                                report.skip(&fid, error);
                            }
                            Err(error) => return Err(error),
                        }
                    }
                }
            } else if is_text_field_value(&fid) {
                let values: Vec<Frame> = incoming
                    .frames
                    .iter()
                    .filter(|frame| frame.id == fid)
                    .cloned()
                    .collect();
                if values.iter().any(|frame| frame.flags != [0, 0]) {
                    if opts.policy == ImportPolicy::Reference {
                        return Err("flagged source frame".to_string());
                    }
                    report.skip(&fid, "带标志位的帧不透传");
                    continue;
                }
                let mut iter = values.into_iter();
                let first = match iter.next() {
                    Some(frame) => frame,
                    None => {
                        if opts.policy == ImportPolicy::Reference {
                            return Err("flagged source frame".to_string());
                        }
                        continue;
                    }
                };
                oma.tag.replace(&fid, Some(first))?;
                oma.tag.frames.extend(iter);
                report.adopt(&fid);
            } else if fid == "TXXX" {
                for frame in &incoming.frames {
                    if frame.id == fid && frame.flags[1] == 0 {
                        oma.tag.frames.push(frame.clone());
                        report.adopt("TXXX");
                    }
                }
            } else if opts.policy == ImportPolicy::Lenient && admits_frame_family(&fid) {
                for frame in &incoming.frames {
                    if frame.id != fid {
                        continue;
                    }
                    if frame.flags == [0, 0] {
                        oma.tag.frames.push(frame.clone());
                        report.adopt(&fid);
                    } else {
                        report.skip(&fid, "带标志位的帧不透传");
                    }
                }
            } else if opts.policy == ImportPolicy::Lenient {
                report.skip(&fid, "不属于文本/URL/封面族, 目标容器不承载");
            } else {
                report.skip(&fid, "参考映射表之外 (--tag-policy lenient 可原样保留)");
            }
        }
    }
    for (key, value) in &opts.tags {
        oma.tag.set_text(key, value.as_deref())?;
    }
    if opts.remove_cover {
        oma.tag.remove_pictures(None)?;
    }
    if let Some(cover) = &opts.cover {
        oma.tag.set_picture(cover)?;
    }
    let out = oma.serialize(opts.padding)?;
    if Oma::parse(&out)?.audio != oma.audio {
        return Err("audio payload changed".to_string());
    }
    Ok((out, report))
}

/// Reference `atomic_write`: never truncate an existing destination.
pub fn atomic_write(path: &Path, data: &[u8], overwrite: bool) -> std::io::Result<()> {
    let parent = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)?;
    if path.exists() && !overwrite {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            path.display().to_string(),
        ));
    }
    let stem = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "output".to_string());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let temp = parent.join(format!("{stem}.tmp.{}{stamp}", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(data)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        if overwrite {
            fs::rename(&temp, path)?;
        } else {
            // Atomic create without replacing a concurrently created destination.
            fs::hard_link(&temp, path)?;
            let _ = fs::remove_file(&temp);
        }
        Ok(())
    })();
    let _ = fs::remove_file(&temp);
    result
}

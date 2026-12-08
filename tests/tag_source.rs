//! Container discovery and field mapping for `--metadata-from` / `--keep-tags`.
//!
//! The reference importer only ever saw FLAC, OMA/EA3 and a bare ID3v2.3 blob,
//! so it rejects RIFF/WAVE outright.  These tests pin the added discovery layer:
//! where tags are allowed to live inside a WAV, how ID3v2.2/2.3/2.4 and
//! `LIST/INFO` are normalised onto ID3v2.3 frames, and that nothing a source
//! file carries disappears without being named in the report.

use std::io::Write;
use std::path::PathBuf;

use atrac3::decode;
use atrac3::lp2;
use atrac3::metadata::{
    self, ApplyOptions, ImportPolicy, ImportSource, Oma, Padding, Picture, Tag,
};
use atrac3::tag_source::{self, SourceKind};
use atrac3::wav::WavReader;

const BLOCKS: usize = 8;
const SAMPLES: usize = BLOCKS * 1024;

/// Smallest image that satisfies `metadata::check_picture`.
const TINY_JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];

// ---------------------------------------------------------------- WAV builders

fn riff_header(declared_len: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&declared_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out
}

fn fmt_chunk() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&44100u32.to_le_bytes());
    out.extend_from_slice(&176400u32.to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out
}

/// One RIFF chunk, with the mandatory pad byte after an odd-sized body.
fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(id);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    if body.len() % 2 == 1 {
        out.push(0);
    }
    out
}

/// Assemble a WAV whose chunk table is `pre` + `data` + `post`.
///
/// `declared` overrides the top-level RIFF length; the real user file that
/// motivated this work carries a length field that stops short of its tags.
fn wave(pre: &[Vec<u8>], post: &[Vec<u8>], pcm: &[u8], declared: Option<u32>) -> Vec<u8> {
    let mut body = Vec::new();
    for part in pre {
        body.extend_from_slice(part);
    }
    body.extend_from_slice(b"data");
    body.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    body.extend_from_slice(pcm);
    for part in post {
        body.extend_from_slice(part);
    }
    let mut out = riff_header(declared.unwrap_or((body.len() + 4) as u32));
    out.extend_from_slice(&fmt_chunk());
    out.extend_from_slice(&body);
    out
}

fn quiet_pcm() -> Vec<u8> {
    let mut out = Vec::with_capacity(SAMPLES * 4);
    let mut seed: u64 = 9781;
    for _ in 0..SAMPLES {
        for _ in 0..2 {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345) & 0x7FFF_FFFF;
            out.extend_from_slice(&((seed >> 12) as i16 % 512).to_le_bytes());
        }
    }
    out
}

// ------------------------------------------------------------- ID3 v2 builders

fn utf16be(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

fn syncsafe(value: usize) -> [u8; 4] {
    [
        ((value >> 21) & 0x7F) as u8,
        ((value >> 14) & 0x7F) as u8,
        ((value >> 7) & 0x7F) as u8,
        (value & 0x7F) as u8,
    ]
}

/// ID3 unsynchronisation: pad `FF 00` and `FF E0..FF` with one zero byte.
fn unsynchronise(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for (index, byte) in bytes.iter().enumerate() {
        out.push(*byte);
        if *byte == 0xFF
            && bytes
                .get(index + 1)
                .is_some_and(|next| *next == 0 || *next >= 0xE0)
        {
            out.push(0);
        }
    }
    out
}

/// ID3v2.3/2.4 frame: 4-byte id, 4-byte size, 2 flag bytes.
fn frame(id: &str, body: &[u8], flags: [u8; 2]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(id.as_bytes());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&flags);
    out.extend_from_slice(body);
    out
}

fn text_body(value: &str) -> Vec<u8> {
    let mut out = vec![0x02u8];
    out.extend_from_slice(&utf16be(value));
    out
}

/// ID3v2.2 only defines Latin-1 and UTF-16-with-BOM, so the v2.2 fixtures use
/// the byte encoding.
fn latin1_body(value: &str) -> Vec<u8> {
    let mut out = vec![0x00u8];
    out.extend_from_slice(value.as_bytes());
    out
}

fn txxx_body(description: &str, value: &str) -> Vec<u8> {
    let mut out = vec![0x02u8];
    out.extend_from_slice(&utf16be(description));
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&utf16be(value));
    out
}

/// A whole ID3v2.3 tag block, optionally with the global unsynchronisation flag.
fn id3v23(frames: &[Vec<u8>]) -> Vec<u8> {
    let mut body = Vec::new();
    for part in frames {
        body.extend_from_slice(part);
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"ID3");
    out.push(3);
    out.push(0);
    out.push(0);
    out.extend_from_slice(&syncsafe(body.len()));
    out.extend_from_slice(&body);
    out
}

fn apic_body(mime: &str, picture: &[u8]) -> Vec<u8> {
    let mut out = vec![0x02u8];
    out.extend_from_slice(mime.as_bytes());
    out.push(0);
    out.push(3);
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(picture);
    out
}

// ------------------------------------------------------------ LIST/INFO chunk

/// A `LIST`/`INFO` chunk; values are raw bytes because RIFF INFO is 8-bit.
fn info_list(fields: &[(&str, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"INFO");
    for (key, value) in fields {
        let mut payload = value.to_vec();
        payload.push(0);
        body.extend_from_slice(&chunk(
            key.as_bytes().try_into().expect("4cc key"),
            &payload,
        ));
    }
    chunk(b"LIST", &body)
}

// ------------------------------------------------------------------- harness

struct TempFiles {
    paths: Vec<PathBuf>,
}

impl Drop for TempFiles {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn temp_path(tag: &str, ext: &str) -> PathBuf {
    let stamp = std::process::id();
    let counter = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("atrac3_tags_{tag}_{stamp}_{counter}.{ext}"))
}

static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn write_temp(tag: &str, ext: &str, bytes: &[u8]) -> (PathBuf, TempFiles) {
    let path = temp_path(tag, ext);
    let mut file = std::fs::File::create(&path).expect("cannot create temporary file");
    file.write_all(bytes).expect("cannot write temporary file");
    file.flush().expect("cannot flush temporary file");
    (path.clone(), TempFiles { paths: vec![path] })
}

fn text_of(tag: &Tag, id: &str) -> Option<String> {
    tag.frames
        .iter()
        .find(|frame| frame.id == id)
        .map(|frame| frame.text().expect("decodable text frame"))
}

fn frame_ids(tag: &Tag) -> Vec<String> {
    tag.frames.iter().map(|frame| frame.id.clone()).collect()
}

fn ids_joined(tag: &Tag) -> String {
    frame_ids(tag).join(" ")
}

/// Every value carried by the frames sharing one ID, in file order.
fn texts_of(tag: &Tag, id: &str) -> Vec<String> {
    tag.frames
        .iter()
        .filter(|frame| frame.id == id)
        .map(|frame| frame.text().expect("decodable text frame"))
        .collect()
}

// ---------------------------------------------------------------------- tests

#[test]
fn list_info_fields_map_onto_standard_frames() {
    let raw = wave(
        &[info_list(&[
            ("INAM", b"Hard to Forget"),
            ("IART", b"E-Maple"),
            ("IPRD", b"Live Room"),
            ("IGNR", b"Live"),
            ("ITRK", b"3"),
            ("IENG", b"someone"),
            ("IXYZ", b"unknown key"),
            ("IXXX", b""),
            // Latin-1 per the RIFF INFO spec: one byte, one character.
            ("ISFT", &[0x43, 0x61, 0x66, 0xE9]),
        ])],
        &[],
        &quiet_pcm(),
        None,
    );
    let (tag, report) = tag_source::load_bytes(&raw).expect("INFO source loads");

    assert_eq!(report.kind, Some(SourceKind::Riff));
    assert_eq!(report.containers, vec!["LIST/INFO".to_string()]);
    assert_eq!(text_of(&tag, "TIT2").as_deref(), Some("Hard to Forget"));
    assert_eq!(text_of(&tag, "TPE1").as_deref(), Some("E-Maple"));
    assert_eq!(text_of(&tag, "TALB").as_deref(), Some("Live Room"));
    assert_eq!(text_of(&tag, "TCON").as_deref(), Some("Live"));
    assert_eq!(text_of(&tag, "TRCK").as_deref(), Some("3"));
    assert_eq!(text_of(&tag, "TXXX").as_deref(), Some("someone"));
    assert!(report
        .mapped
        .contains(&"IENG -> TXXX:encoded_by".to_string()));
    assert!(report.mapped.contains(&"ISFT -> TXXX:software".to_string()));
    assert!(tag
        .frames
        .iter()
        .any(|frame| { frame.id == "TXXX" && frame.text().unwrap_or_default().contains("Café") }));

    // A key with no standard frame must degrade to TXXX, never vanish.
    assert!(report.mapped.contains(&"IXYZ -> TXXX:ixyz".to_string()));
    assert_eq!(text_of(&tag, "TXXX").as_deref(), Some("someone"));
    // Only the empty field is dropped, and it is named in the report.
    assert_eq!(
        report.skipped,
        vec![("IXXX".to_string(), "空字段".to_string())]
    );
}

#[test]
fn info_text_prefers_utf8_and_keeps_the_latin1_fallback() {
    // 写标签的程序普遍把 UTF-8 直接塞进 LIST/INFO,
    // 单字节读法会把它们读成乱码。
    let title = "周華健";
    // 单个 0xE9 不是合法 UTF-8, 仍然按规范里的单字节读。
    let latin1 = [0x43u8, 0x61, 0x66, 0xE9];
    let raw = wave(
        &[info_list(&[("INAM", title.as_bytes()), ("ICMT", &latin1)])],
        &[],
        &quiet_pcm(),
        None,
    );
    let (tag, report) = tag_source::load_bytes(&raw).expect("mixed encoding INFO loads");

    assert_eq!(text_of(&tag, "TIT2").as_deref(), Some(title));
    assert!(report.mapped.contains(&"INAM -> TIT2".to_string()));
    assert_eq!(text_of(&tag, "COMM").as_deref(), Some("Café"));
}

#[test]
fn id3_chunk_after_data_is_discovered() {
    let id3 = id3v23(&[
        frame("TIT2", &text_body("Late Title"), [0, 0]),
        frame("APIC", &apic_body("image/jpeg", TINY_JPEG), [0, 0]),
    ]);
    let raw = wave(&[], &[chunk(b"id3 ", &id3)], &quiet_pcm(), None);
    let (tag, report) = tag_source::load_bytes(&raw).expect("tags after data are found");

    assert_eq!(report.containers, vec!["id3  (ID3v2.3.0)".to_string()]);
    assert_eq!(text_of(&tag, "TIT2").as_deref(), Some("Late Title"));
    assert_eq!(
        frame_ids(&tag),
        vec!["TIT2".to_string(), "APIC".to_string()]
    );
    let pictures = tag.pictures().expect("pictures parse");
    assert_eq!(pictures.len(), 1);
    assert_eq!(pictures[0].data, TINY_JPEG);
    assert_eq!(pictures[0].mime, "image/jpeg");
}

#[test]
fn id3v24_syncsafe_sizes_and_extended_header_are_parsed() {
    let mut grouped = vec![0x7Fu8];
    grouped.extend_from_slice(&text_body("Artist"));
    let frames = vec![
        frame("TIT2", &text_body("v24"), [0, 0]),
        frame("TPE1", &grouped, [0, 0x40]), // grouping identity
    ];
    let mut body = Vec::new();
    for part in &frames {
        body.extend_from_slice(part);
    }
    // Extended header that counts itself, syncsafe, as ID3v2.4 requires.
    let ext = syncsafe(6);
    let mut tag_block = Vec::new();
    tag_block.extend_from_slice(b"ID3");
    tag_block.push(4);
    tag_block.push(0);
    tag_block.push(0x40);
    let total = 6 + body.len();
    tag_block.extend_from_slice(&syncsafe(total));
    tag_block.extend_from_slice(&ext);
    tag_block.extend_from_slice(&[0, 0]);
    tag_block.extend_from_slice(&body);

    let raw = wave(&[chunk(b"id3 ", &tag_block)], &[], &quiet_pcm(), None);
    let (tag, report) = tag_source::load_bytes(&raw).expect("v2.4 parses");

    assert_eq!(report.containers, vec!["id3  (ID3v2.4.0)".to_string()]);
    assert_eq!(text_of(&tag, "TIT2").as_deref(), Some("v24"));
    assert_eq!(text_of(&tag, "TPE1").as_deref(), Some("Artist"));
    // Grouping identity bytes have no meaning in the flag-less target container.
    assert!(tag.frames.iter().all(|frame| frame.flags == [0, 0]));
    assert!(report.notes.iter().any(|note| note.contains("分组标识")));
}

#[test]
fn id3v24_dli_and_frame_unsync_are_normalised() {
    let mut dli_body = syncsafe(text_body("With DLI").len()).to_vec();
    dli_body.extend_from_slice(&text_body("With DLI"));
    let mut unsynced_body = text_body("\u{00ff}");
    // What an ID3v2.4 writer produces for a frame containing `FF 00`.
    unsynced_body.insert(3, 0x00);
    let body = [
        frame("TIT2", &text_body("Plain"), [0, 0]),
        frame("TPE1", &dli_body, [0, 0x01]), // data length indicator
        frame("TPE2", &unsynced_body, [0, 0x02]), // frame unsynchronisation
        frame("TPE3", &text_body("Compressed"), [0, 0x08]),
        frame("TPE4", &text_body("Encrypted"), [0, 0x04]),
    ]
    .concat();
    let mut block = Vec::new();
    block.extend_from_slice(b"ID3");
    block.push(4);
    block.push(0);
    block.push(0);
    block.extend_from_slice(&syncsafe(body.len()));
    block.extend_from_slice(&body);

    let raw = wave(&[chunk(b"id3 ", &block)], &[], &quiet_pcm(), None);
    let (tag, report) = tag_source::load_bytes(&raw).expect("v2.4 flags parse");

    assert_eq!(text_of(&tag, "TIT2").as_deref(), Some("Plain"));
    assert_eq!(text_of(&tag, "TPE1").as_deref(), Some("With DLI"));
    assert_eq!(text_of(&tag, "TPE2").as_deref(), Some("\u{00ff}"));
    assert_eq!(
        report.skipped,
        vec![
            (
                "TPE3".to_string(),
                "帧带压缩/加密标志, 无法还原".to_string()
            ),
            (
                "TPE4".to_string(),
                "帧带压缩/加密标志, 无法还原".to_string()
            ),
        ]
    );
    assert!(report.notes.iter().any(|note| note.contains("DLI")));
    assert!(report
        .notes
        .iter()
        .any(|note| note.contains("帧级 unsynchronisation")));
}

#[test]
fn id3v24_header_unsync_is_restored_frame_by_frame() {
    let original = vec![0xFFu8, 0x00, 0xFF, 0x01];
    let encoded = unsynchronise(&original);
    assert_eq!(encoded, vec![0xFF, 0x00, 0x00, 0xFF, 0x01]);

    // 第二个帧跟在变长帧后面: 整块还原会让它错位, 逐帧还原不会。
    let mut body = frame("PRIV", &encoded, [0, 0x02]);
    body.extend_from_slice(&frame("TIT2", &text_body("Second Frame"), [0, 0]));
    let mut block = Vec::new();
    block.extend_from_slice(b"ID3");
    block.push(4);
    block.push(0);
    block.push(0x80);
    block.extend_from_slice(&syncsafe(body.len()));
    block.extend_from_slice(&body);

    let raw = wave(&[chunk(b"id3 ", &block)], &[], &quiet_pcm(), None);
    let (tag, report) = tag_source::load_bytes(&raw).expect("v2.4 header unsync parses");

    let found = tag
        .frames
        .iter()
        .find(|frame| frame.id == "PRIV")
        .expect("PRIV survives");
    assert_eq!(found.data, original);
    assert_eq!(text_of(&tag, "TIT2").as_deref(), Some("Second Frame"));
    assert!(report.notes.iter().any(|note| note.contains("ID3v2.4")));
    assert!(report
        .notes
        .iter()
        .any(|note| note.contains("帧级 unsynchronisation")));
    assert!(!report
        .notes
        .iter()
        .any(|note| note.contains("整块 unsynchronisation")));
}

#[test]
fn id3v23_grouping_identity_byte_is_stripped() {
    let mut grouped = vec![0x7Fu8];
    grouped.extend_from_slice(&text_body("Grouped"));
    let block = id3v23(&[
        frame("TIT2", &text_body("Plain"), [0, 0]),
        frame("TPE1", &grouped, [0, 0x20]),
    ]);
    let raw = wave(&[chunk(b"id3 ", &block)], &[], &quiet_pcm(), None);
    let (tag, report) = tag_source::load_bytes(&raw).expect("v2.3 grouping parses");

    assert_eq!(text_of(&tag, "TPE1").as_deref(), Some("Grouped"));
    assert!(report.notes.iter().any(|note| note.contains("分组标识")));
}

#[test]
fn id3v22_compressed_tag_is_refused_instead_of_parsed_as_frames() {
    let mut block = Vec::new();
    block.extend_from_slice(b"ID3");
    block.push(2);
    block.push(0);
    block.push(0x40);
    block.extend_from_slice(&syncsafe(4));
    block.extend_from_slice(&[0x78, 0x9C, 0x03, 0x00]);

    let raw = wave(&[chunk(b"id3 ", &block)], &[], &quiet_pcm(), None);
    let (tag, report) = tag_source::load_bytes(&raw).expect("compressed v2.2 degrades");
    assert!(tag.frames.is_empty());
    assert!(report
        .skipped
        .iter()
        .any(|(id, reason)| id == "id3" && reason.contains("压缩")));
}

#[test]
fn id3v22_three_char_frames_expand() {
    let mut body = Vec::new();
    // TT2: 3-char id + 24-bit size, no flag bytes.
    let title = latin1_body("Old Title");
    body.extend_from_slice(b"TT2");
    body.extend_from_slice(&[0, (title.len() >> 8) as u8, (title.len() & 0xFF) as u8]);
    body.extend_from_slice(&title);
    // PIC: three-char image format and a one-byte Latin-1 description
    // terminator, neither of which exists in a v2.3 APIC frame.
    let mut pic = vec![0x00u8];
    pic.extend_from_slice(b"jpg");
    pic.push(3);
    pic.push(0);
    pic.extend_from_slice(TINY_JPEG);
    body.extend_from_slice(b"PIC");
    body.extend_from_slice(&[0, (pic.len() >> 8) as u8, (pic.len() & 0xFF) as u8]);
    body.extend_from_slice(&pic);
    // COM: no short-description field in v2.2.
    let mut com = vec![0x00u8, b'e', b'n', b'g'];
    com.extend_from_slice(b"note");
    body.extend_from_slice(b"COM");
    body.extend_from_slice(&[0, (com.len() >> 8) as u8, (com.len() & 0xFF) as u8]);
    body.extend_from_slice(&com);
    // UNKNOWN has no v2.3 counterpart and must be reported, not guessed.
    body.extend_from_slice(b"XYZ");
    body.extend_from_slice(&[0, 0, 2]);
    body.extend_from_slice(b"hi");

    let mut block = Vec::new();
    block.extend_from_slice(b"ID3");
    block.push(2);
    block.push(0);
    block.push(0);
    block.extend_from_slice(&syncsafe(body.len()));
    block.extend_from_slice(&body);

    let raw = wave(&[chunk(b"id3 ", &block)], &[], &quiet_pcm(), None);
    let (tag, report) = tag_source::load_bytes(&raw).expect("v2.2 parses");

    assert_eq!(report.containers, vec!["id3  (ID3v2.2.0)".to_string()]);
    assert_eq!(text_of(&tag, "TIT2").as_deref(), Some("Old Title"));
    assert_eq!(text_of(&tag, "COMM").as_deref(), Some("note"));
    assert_eq!(ids_joined(&tag), "TIT2 APIC COMM");
    let pictures = tag.pictures().expect("PIC became a valid APIC");
    assert_eq!(pictures[0].mime, "image/jpeg");
    assert_eq!(pictures[0].data, TINY_JPEG);
    assert_eq!(
        report.skipped.first().map(|pair| pair.0.as_str()),
        Some("XYZ")
    );
}

#[test]
fn embedded_id3_wins_over_list_info() {
    let id3 = id3v23(&[frame("TIT2", &text_body("From ID3"), [0, 0])]);
    let raw = wave(
        &[info_list(&[("INAM", b"From INFO"), ("IART", b"Only Here")])],
        &[chunk(b"id3 ", &id3)],
        &quiet_pcm(),
        None,
    );
    let (tag, report) = tag_source::load_bytes(&raw).expect("both containers load");

    assert_eq!(text_of(&tag, "TIT2").as_deref(), Some("From ID3"));
    // The INFO-only field still survives; only the colliding one loses.
    assert_eq!(text_of(&tag, "TPE1").as_deref(), Some("Only Here"));
    assert!(report
        .skipped
        .iter()
        .any(|(key, reason)| key == "INAM" && reason.contains("id3")));
}

#[test]
fn corrupt_top_level_length_and_odd_chunks_still_walk() {
    // Reproduces the real-world shape: a truncated RIFF length field, an
    // odd-sized tag chunk, and the real tag sitting past `data`.
    let id3 = id3v23(&[frame("TALB", &text_body("Album"), [0, 0])]);
    let post = vec![chunk(b"fact", b"12345"), chunk(b"id3 ", &id3)];
    let raw = wave(&[], &post, &quiet_pcm(), Some(36));

    let (tag, report) = tag_source::load_bytes(&raw).expect("corrupt length still walks");
    // The odd-sized `fact` chunk must not desynchronise the walk.
    assert!(report
        .containers
        .iter()
        .any(|name| name.starts_with("id3 ")));
    assert_eq!(text_of(&tag, "TALB").as_deref(), Some("Album"));
    // The bogus RIFF length is ignored in favour of the real file length, so
    // nothing is actually truncated and no warning is due.
    assert!(report
        .notes
        .iter()
        .all(|note| !note.contains("声明长度越过文件末尾")));
}

#[test]
fn a_lying_inner_chunk_stops_the_walk_and_says_so() {
    let id3 = id3v23(&[frame("TALB", &text_body("Before"), [0, 0])]);
    let mut liar = Vec::new();
    liar.extend_from_slice(b"junk");
    liar.extend_from_slice(&0x7fff_ffffu32.to_le_bytes());
    liar.extend_from_slice(b"tail");
    let raw = wave(&[chunk(b"id3 ", &id3), liar], &[], &quiet_pcm(), None);
    let (tag, report) = tag_source::load_bytes(&raw).expect("tags before the liar load");

    assert_eq!(text_of(&tag, "TALB").as_deref(), Some("Before"));
    assert!(report
        .notes
        .iter()
        .any(|note| note.contains("声明长度越过文件末尾")));
}

#[test]
fn wav_without_tags_reports_and_probes_empty() {
    let raw = wave(&[], &[], &quiet_pcm(), None);
    let error = tag_source::load_bytes(&raw).expect_err("tagless WAV has nothing to import");
    assert!(error.contains("id3"), "error names the blocks: {error}");

    let (path, _guard) = write_temp("tagless", "wav", &raw);
    assert!(tag_source::probe(&path).expect("probe succeeds").is_empty());
    assert!(tag_source::load_file(&path).is_err());
}

#[test]
fn reference_containers_keep_their_frozen_behaviour() {
    // A bare ID3v2.3 blob still goes through the reference importer, with the
    // original error string intact for anything it does not recognise.
    let id3 = id3v23(&[frame("TIT2", &text_body("Bare"), [0, 0])]);
    let (tag, report) = tag_source::load_bytes(&id3).expect("bare id3 loads");
    assert_eq!(report.kind, Some(SourceKind::Id3));
    assert_eq!(text_of(&tag, "TIT2").as_deref(), Some("Bare"));

    let error = metadata::load_source_tag_bytes(b"OggSsomething").unwrap_err();
    assert_eq!(
        error,
        "source tags supported for FLAC, OMA/EA3 and plain ID3v2.3 only"
    );
}

#[test]
fn global_unsynch_is_reversed_and_compression_is_refused() {
    let mut body = Vec::new();
    body.extend_from_slice(&frame("TIT2", &text_body("Unsync Title"), [0, 0]));
    // JPEG markers are full of 0xFF, so they exercise the real transformation.
    body.extend_from_slice(&frame("APIC", &apic_body("image/jpeg", TINY_JPEG), [0, 0]));
    body.extend_from_slice(&frame("TPE1", &text_body("Compressed"), [0, 0x80]));
    let mut encoded = Vec::new();
    let mut index = 0usize;
    while index < body.len() {
        encoded.push(body[index]);
        if body[index] == 0xFF && body.get(index + 1).is_some_and(|next| *next != 0) {
            encoded.push(0);
        }
        index += 1;
    }
    assert!(
        encoded.len() > body.len(),
        "the writer must actually have inserted pad bytes"
    );
    let mut block = Vec::new();
    block.extend_from_slice(b"ID3");
    block.push(3);
    block.push(0);
    block.push(0x80);
    block.extend_from_slice(&syncsafe(encoded.len()));
    block.extend_from_slice(&encoded);

    let raw = wave(&[chunk(b"id3 ", &block)], &[], &quiet_pcm(), None);
    let (tag, report) = tag_source::load_bytes(&raw).expect("unsync tag loads");

    assert!(report
        .notes
        .iter()
        .any(|note| note.contains("unsynchronisation")));
    assert_eq!(text_of(&tag, "TIT2").as_deref(), Some("Unsync Title"));
    let pictures = tag.pictures().expect("unsynchronised picture restores");
    assert_eq!(pictures[0].data, TINY_JPEG);
    assert_eq!(
        report.skipped,
        vec![(
            "TPE1".to_string(),
            "帧带压缩/加密标志, 无法还原".to_string()
        )]
    );
}

#[test]
fn id3v23_encryption_is_refused() {
    let block = id3v23(&[frame("TIT2", &text_body("Secret"), [0, 0x40])]);
    let raw = wave(&[chunk(b"id3 ", &block)], &[], &quiet_pcm(), None);
    let (tag, report) = tag_source::load_bytes(&raw).expect("v2.3 encryption is reported");

    assert!(text_of(&tag, "TIT2").is_none());
    assert_eq!(
        report.skipped,
        vec![(
            "TIT2".to_string(),
            "帧带压缩/加密标志, 无法还原".to_string()
        )]
    );
}

#[test]
fn encode_then_mapped_import_survives_the_container() {
    let pcm = quiet_pcm();
    let (wav, _guard) = write_temp("e2e", "wav", &wave(&[], &[], &pcm, None));
    let oma = temp_path("e2e", "oma");
    let mut total = 0usize;
    lp2::encode_wav(&wav, &oma, Some(BLOCKS), &mut total, &mut |_, _, _| {}).expect("encode");
    let raw = std::fs::read(&oma).expect("read oma");
    assert_eq!(&raw[..4], b"EA3\x01");

    let id3 = id3v23(&[
        frame("TIT2", &text_body("Kept"), [0, 0]),
        frame("TXXX", &txxx_body("software", "atrac3"), [0, 0]),
        frame("APIC", &apic_body("image/jpeg", TINY_JPEG), [0, 0]),
    ]);
    let source_wav = wave(&[], &[chunk(b"id3 ", &id3)], &pcm, None);
    let (source, report) = tag_source::load_bytes(&source_wav).expect("source loads");
    let options = ApplyOptions {
        source: Some(ImportSource::Mapped(&source)),
        policy: ImportPolicy::Lenient,
        padding: Padding::None,
        ..Default::default()
    };
    let (bytes, merge) = metadata::apply_ops_report(&raw, &options).expect("import applies");
    assert!(
        merge.skipped.is_empty(),
        "nothing should be skipped: {merge:?}"
    );
    assert_eq!(merge.adopted, report.carried);

    let written = Oma::parse(&bytes).expect("output parses");
    assert_eq!(text_of(&written.tag, "TIT2").as_deref(), Some("Kept"));
    assert_eq!(text_of(&written.tag, "TXXX").as_deref(), Some("atrac3"));
    assert_eq!(written.tag.pictures().expect("picture").len(), 1);
    // Net MD tooling needs the `ea3` tag prefix in front of the EA3 header, and
    // the compressed payload must not have moved.
    assert_eq!(&bytes[..3], b"ea3");
    assert_eq!(written.audio, Oma::parse(&raw).expect("source oma").audio);

    let _ = std::fs::remove_file(&oma);
}

// --------------------------------------------------- description-keyed frames

#[test]
fn description_keyed_frames_coexist() {
    // `IENG`, `ISFT` and `IKEY` all normalise onto `TXXX`, which is keyed by its
    // description rather than its ID.  Deduplicating on the ID alone — the first
    // cut of this layer — made them evict one another, silently losing whatever
    // LAME and rune would both have kept.
    let raw = wave(
        &[info_list(&[
            ("IENG", b"encoder"),
            ("ISFT", b"software"),
            ("IKEY", b"a,b,c"),
            ("ICMT", b"first comment"),
        ])],
        &[chunk(
            b"id3 ",
            &id3v23(&[frame("TXXX", &txxx_body("isrc", "CN-A01"), [0, 0])]),
        )],
        &quiet_pcm(),
        None,
    );
    let (tag, report) = tag_source::load_bytes(&raw).expect("mixed source loads");

    assert!(
        report.skipped.is_empty(),
        "nothing may be dropped: {report:?}"
    );
    assert_eq!(ids_joined(&tag), "TXXX TXXX TXXX TXXX COMM");
    assert_eq!(
        texts_of(&tag, "TXXX"),
        vec![
            "CN-A01".to_string(),
            "encoder".to_string(),
            "software".to_string(),
            "a,b,c".to_string()
        ]
    );
    assert_eq!(text_of(&tag, "COMM").as_deref(), Some("first comment"));

    // A real collision — same ID *and* same description — is still resolved in
    // favour of the embedded block, and the loser is named in the report.
    let clashing = wave(
        &[info_list(&[("IENG", b"dup")])],
        &[chunk(
            b"id3 ",
            &id3v23(&[frame("TXXX", &txxx_body("encoded_by", "winner"), [0, 0])]),
        )],
        &quiet_pcm(),
        None,
    );
    let (tag, report) = tag_source::load_bytes(&clashing).expect("clash resolves");

    assert_eq!(
        report.skipped,
        vec![("IENG".to_string(), "TXXX 已由 `id3` 块提供".to_string())]
    );
    assert_eq!(texts_of(&tag, "TXXX"), vec!["winner".to_string()]);
}

#[test]
fn decoded_wav_header_with_tags_is_readable_by_a_strict_parser() {
    let pcm = quiet_pcm();
    let (wav, _guard) = write_temp("dechdr", "wav", &wave(&[], &[], &pcm, None));
    let oma = temp_path("dechdr", "oma");
    let mut total = 0usize;
    lp2::encode_wav(&wav, &oma, Some(BLOCKS), &mut total, &mut |_, _, _| {}).expect("encode");
    let bare = std::fs::read(&oma).expect("read oma");
    let _ = std::fs::remove_file(&oma);
    // A freshly encoded OMA carries no tag; stamp one so there is something to
    // put back into the WAV.
    let source_wav = wave(
        &[],
        &[chunk(
            b"id3 ",
            &id3v23(&[
                frame("TIT2", &text_body("Decoded"), [0, 0]),
                frame("APIC", &apic_body("image/jpeg", TINY_JPEG), [0, 0]),
            ]),
        )],
        &pcm,
        None,
    );
    let (source, _) = tag_source::load_bytes(&source_wav).expect("source loads");
    let options = ApplyOptions {
        source: Some(ImportSource::Mapped(&source)),
        policy: ImportPolicy::Lenient,
        padding: Padding::None,
        ..Default::default()
    };
    let (raw, _) = metadata::apply_ops_report(&bare, &options).expect("stamp tags");

    let request = decode::Request {
        keep_tags: true,
        ..Default::default()
    };
    let plan = decode::plan(&raw, &request).expect("plan");
    let plain = decode::wav_header(plan.pcm_bytes(), plan.channels)
        .expect("the test payload fits a RIFF header");
    assert_eq!(
        plain.len(),
        44,
        "default header is the untouched 44-byte one"
    );
    assert_eq!(&plain[36..40], b"data");

    let (header, note) = decode::wav_header_with_tags(&raw, &plan).expect("the tagged header fits");
    assert!(note.is_none(), "no note expected: {note:?}");
    assert!(header.len() > 44);
    assert_eq!(&header[0..4], b"RIFF");
    assert_eq!(&header[36..40], b"id3 ");

    let mut out = header.clone();
    out.extend_from_slice(&vec![0u8; plan.pcm_bytes()]);
    let (path, _guard) = write_temp("dechdr2", "wav", &out);
    let reader = WavReader::open(&path).expect("strict reader locates data");
    assert_eq!(reader.info().channels, usize::from(plan.channels));
    assert_eq!(
        reader.info().samples_per_channel() * usize::from(plan.channels) * 2,
        plan.pcm_bytes()
    );
    let (tag, _) = tag_source::load_file(&path).expect("tags survive the header rewrite");
    assert_eq!(ids_joined(&tag), "TIT2 APIC");
    assert_eq!(text_of(&tag, "TIT2").as_deref(), Some("Decoded"));
    assert_eq!(tag.pictures().expect("picture")[0].data, TINY_JPEG);
}

#[test]
fn oversized_tagged_wav_header_fails_before_writing() {
    // 4_294_963_200 = 1_048_575 * 4096: the plain header still fits, but this
    // leaves fewer than 4_059 bytes under the u32 RIFF limit - less than a
    // 5 kB tag.  The public API must refuse instead of emitting a wrapped size.
    let raw = wave(
        &[chunk(
            b"id3 ",
            &id3v23(&[frame("TIT2", &text_body(&"x".repeat(5000)), [0, 0])]),
        )],
        &[],
        &quiet_pcm(),
        None,
    );
    let plan = decode::Plan {
        codec: decode::Codec::Lp2,
        container: decode::Container::Riff,
        frame_bytes: 384,
        frames: 1_048_576,
        channels: 2,
        rate_kbps: Some(132),
        sp_tail_zero: false,
        payload_start: 0,
        payload_end: 0,
    };
    assert_eq!(plan.pcm_bytes(), 4_294_963_200);
    assert!(decode::wav_header(plan.pcm_bytes(), plan.channels).is_ok());
    let error = decode::wav_header_with_tags(&raw, &plan).unwrap_err();
    assert!(error.contains("32 位长度上限"), "{error}");
}

// ------------------------------------------------------------ FLAC cover blocks

/// Smallest real GIF.  `metadata::check_picture` rejects it, which is the whole
/// point: foobar hands round-tripped art back as whatever the source carried.
const TINY_GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\xff\xff\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00";

/// One FLAC metadata block: last-flag bit, 24-bit big-endian length, body.
fn flac_block(kind: u8, last: bool, body: &[u8]) -> Vec<u8> {
    let mut out = vec![if last { kind | 128 } else { kind }];
    out.push((body.len() >> 16) as u8);
    out.push((body.len() >> 8) as u8);
    out.push((body.len() & 0xFF) as u8);
    out.extend_from_slice(body);
    out
}

/// A Vorbis comment body: empty vendor string plus `KEY=value` entries.
fn vorbis_comment(fields: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    for (key, value) in fields {
        let entry = format!("{key}={value}");
        out.extend_from_slice(&(entry.len() as u32).to_le_bytes());
        out.extend_from_slice(entry.as_bytes());
    }
    out
}

/// A FLAC `PICTURE` body; every field is 32-bit big-endian.
fn flac_picture_body(mime: &str, picture: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&3u32.to_be_bytes());
    out.extend_from_slice(&(mime.len() as u32).to_be_bytes());
    out.extend_from_slice(mime.as_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    for _ in 0..4 {
        out.extend_from_slice(&0u32.to_be_bytes());
    }
    out.extend_from_slice(&(picture.len() as u32).to_be_bytes());
    out.extend_from_slice(picture);
    out
}

/// A whole FLAC metadata tree; only the final block may carry the last flag.
fn flac_stream(blocks: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut out = b"fLaC".to_vec();
    for (index, (kind, body)) in blocks.iter().enumerate() {
        out.extend_from_slice(&flac_block(*kind, index + 1 == blocks.len(), body));
    }
    out
}

fn one_track_comment() -> Vec<u8> {
    vorbis_comment(&[
        ("TITLE", "Hua Xin"),
        ("ARTIST", "Emil Chau"),
        ("ALBUM", "1987-2002"),
    ])
}

// ------------------------------------------------- unusable cover tolerance

#[test]
fn an_unusable_flac_cover_aborts_the_reference_import() {
    // Pin what the reference importer does, so the tolerance added on top of it
    // is provably an extra layer and not a change of behaviour underneath.
    let raw = flac_stream(&[
        (4, one_track_comment()),
        (6, flac_picture_body("image/gif", TINY_GIF)),
    ]);
    let error = metadata::load_source_tag_bytes(&raw).expect_err("gif cover must abort");
    assert!(!error.is_empty(), "the reference names a reason: {error}");
}

#[test]
fn an_unusable_flac_cover_degrades_to_text_only() {
    let raw = flac_stream(&[
        (4, one_track_comment()),
        (6, flac_picture_body("image/gif", TINY_GIF)),
    ]);
    let (tag, report) = tag_source::load_bytes_tolerant(&raw).expect("text still imports");

    assert_eq!(text_of(&tag, "TIT2").as_deref(), Some("Hua Xin"));
    assert_eq!(text_of(&tag, "TPE1").as_deref(), Some("Emil Chau"));
    assert_eq!(ids_joined(&tag), "TIT2 TPE1 TALB");
    assert_eq!(report.skipped[0].0, "APIC");
    assert!(
        report.notes.iter().any(|note| note.contains("封面未导入")),
        "the drop is explained: {:?}",
        report.notes
    );

    // And what survives actually lands in a real container.
    let pcm = quiet_pcm();
    let (wav, _guard) = write_temp("flactol", "wav", &wave(&[], &[], &pcm, None));
    let oma = temp_path("flactol", "oma");
    let mut total = 0usize;
    lp2::encode_wav(&wav, &oma, Some(BLOCKS), &mut total, &mut |_, _, _| {}).expect("encode");
    let options = ApplyOptions {
        source: Some(ImportSource::Mapped(&tag)),
        policy: ImportPolicy::Lenient,
        padding: Padding::None,
        ..Default::default()
    };
    let (bytes, merge) =
        metadata::apply_ops_report(&std::fs::read(&oma).expect("read oma"), &options)
            .expect("text-only import applies");
    assert!(merge.skipped.is_empty(), "nothing left to skip: {merge:?}");
    let written = Oma::parse(&bytes).expect("output parses");
    assert_eq!(text_of(&written.tag, "TIT2").as_deref(), Some("Hua Xin"));
    assert!(written.tag.pictures().expect("no picture").is_empty());
    let _ = std::fs::remove_file(&oma);
}

#[test]
fn a_usable_flac_cover_survives_the_tolerant_import() {
    let raw = flac_stream(&[
        (4, one_track_comment()),
        (6, flac_picture_body("image/jpeg", TINY_JPEG)),
    ]);
    let strict = tag_source::load_bytes(&raw).expect("valid cover imports");
    let (tag, report) = tag_source::load_bytes_tolerant(&raw).expect("same thing tolerantly");

    assert_eq!(frame_ids(&tag), frame_ids(&strict.0));
    assert!(report.skipped.is_empty(), "{report:?}");
    assert!(report.notes.is_empty(), "{report:?}");
    assert_eq!(tag.pictures().expect("picture")[0].data, TINY_JPEG);
}

#[test]
fn mixed_covers_only_lose_the_unusable_one() {
    let raw = flac_stream(&[
        (4, one_track_comment()),
        (6, flac_picture_body("image/gif", TINY_GIF)),
        (6, flac_picture_body("image/jpeg", TINY_JPEG)),
    ]);
    let (tag, report) =
        tag_source::load_bytes_tolerant(&raw).expect("import tolerates one bad cover");

    let pictures = tag.pictures().expect("one picture kept");
    assert_eq!(
        pictures.len(),
        1,
        "the good cover is not collateral: {report:?}"
    );
    assert_eq!(pictures[0].mime, "image/jpeg");
    assert_eq!(text_of(&tag, "TALB").as_deref(), Some("1987-2002"));
    assert_eq!(report.skipped[0].0, "APIC");
}

#[test]
fn dropping_a_picture_restores_the_last_block_flag() {
    let raw = flac_stream(&[
        (4, one_track_comment()),
        (6, flac_picture_body("image/gif", TINY_GIF)),
    ]);
    let leaner = tag_source::flac_without_unusable_pictures(&raw).expect("picture is dropped");

    let mut kinds = Vec::new();
    let mut flags = Vec::new();
    let mut off = 4usize;
    while off + 4 <= leaner.len() {
        let header = [
            leaner[off],
            leaner[off + 1],
            leaner[off + 2],
            leaner[off + 3],
        ];
        kinds.push(header[0] & 127);
        flags.push(header[0] & 128 != 0);
        let size = u32::from_be_bytes([0, header[1], header[2], header[3]]) as usize;
        off += 4 + size;
        if *flags.last().expect("flag pushed") {
            break;
        }
    }
    assert_eq!(kinds, vec![4], "only the comment block is left");
    assert_eq!(
        flags,
        vec![true],
        "the surviving tail block closes the stream"
    );
    assert_eq!(
        off,
        leaner.len(),
        "and the walk ends exactly at the last byte"
    );

    // Nothing to do for a foreign container or an already-valid stream.
    assert!(tag_source::flac_without_unusable_pictures(b"RIFF\x10\x00\x00\x00WAVEfmt ").is_none());
    let all_valid = flac_stream(&[
        (4, one_track_comment()),
        (6, flac_picture_body("image/jpeg", TINY_JPEG)),
    ]);
    assert!(tag_source::flac_without_unusable_pictures(&all_valid).is_none());
}

#[test]
fn an_unsupported_riff_apic_is_skipped_not_fatal() {
    // A WAV is allowed to carry any image format in `id3 `, so the strict import
    // keeps the frame and the target container is the one that refuses it.
    let raw = wave(
        &[],
        &[chunk(
            b"id3 ",
            &id3v23(&[
                frame("TIT2", &text_body("Fancy"), [0, 0]),
                frame("APIC", &apic_body("image/gif", TINY_GIF), [0, 0]),
            ]),
        )],
        &quiet_pcm(),
        None,
    );
    let (strict, _) = tag_source::load_bytes(&raw).expect("strict keeps the frame");
    assert_eq!(ids_joined(&strict), "TIT2 APIC");

    let (tag, report) =
        tag_source::load_bytes_tolerant(&raw).expect("tolerant drops only the cover");
    assert_eq!(ids_joined(&tag), "TIT2");
    assert_eq!(report.skipped[0].0, "APIC");
    assert!(
        report.notes.iter().any(|note| note.contains("已跳过")),
        "the drop is explained: {:?}",
        report.notes
    );

    let pcm = quiet_pcm();
    let (wav, _guard) = write_temp("riffart", "wav", &wave(&[], &[], &pcm, None));
    let oma = temp_path("riffart", "oma");
    let mut total = 0usize;
    lp2::encode_wav(&wav, &oma, Some(BLOCKS), &mut total, &mut |_, _, _| {}).expect("encode");
    let options = ApplyOptions {
        source: Some(ImportSource::Mapped(&tag)),
        policy: ImportPolicy::Lenient,
        padding: Padding::None,
        ..Default::default()
    };
    let (bytes, _) = metadata::apply_ops_report(&std::fs::read(&oma).expect("read oma"), &options)
        .expect("applies");
    assert_eq!(
        Oma::parse(&bytes)
            .expect("parses")
            .tag
            .pictures()
            .expect("none")
            .len(),
        0
    );
    let _ = std::fs::remove_file(&oma);
}

#[test]
fn the_container_itself_refuses_a_non_jpeg_cover() {
    // The reason none of the above is a workaround: the EA3 writer has its own
    // opinion, and that opinion is what the tolerance layer defers to.
    let mut tag = Tag::new();
    assert!(tag
        .set_picture(&Picture {
            mime: "image/gif".to_string(),
            kind: 3,
            description: String::new(),
            data: TINY_GIF.to_vec(),
        })
        .is_err());
}

#[test]
fn the_cli_reports_a_bad_cover_as_a_warning() {
    let exe = env!("CARGO_BIN_EXE_atrac3");
    let pcm = quiet_pcm();
    let (wav, _guard) = write_temp("clitol", "wav", &wave(&[], &[], &pcm, None));
    let oma = temp_path("clitol", "oma");
    let mut total = 0usize;
    lp2::encode_wav(&wav, &oma, Some(BLOCKS), &mut total, &mut |_, _, _| {}).expect("encode");

    let flac = flac_stream(&[
        (4, one_track_comment()),
        (6, flac_picture_body("image/gif", TINY_GIF)),
    ]);
    let (flac_path, flac_guard) = write_temp("clitol", "flac", &flac);
    let run = std::process::Command::new(exe)
        .arg("--edit")
        .arg(&oma)
        .arg("--metadata-from")
        .arg(&flac_path)
        .output()
        .expect("run the cli");
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    assert!(
        run.status.success(),
        "a bad cover must not fail the run: {stdout}{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(stdout.contains("封面未导入"), "and must say so: {stdout}");
    assert!(stdout.contains("Hua Xin"), "text tags still land: {stdout}");

    let (gif_path, gif_guard) = write_temp("clitol", "gif", TINY_GIF);
    let run = std::process::Command::new(exe)
        .arg("--edit")
        .arg(&oma)
        .arg("--cover")
        .arg(&gif_path)
        .output()
        .expect("run the cli");
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    assert!(
        run.status.success(),
        "--cover with an unreadable image must not fail: {stdout}{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(stdout.contains("警告"), "and must warn: {stdout}");

    let run = std::process::Command::new(exe)
        .arg("--edit")
        .arg(&oma)
        .arg("--cover")
        .arg(&gif_path)
        .arg("--strict-tags")
        .output()
        .expect("run the cli");
    assert!(
        !run.status.success(),
        "--strict-tags keeps the old, loud behaviour"
    );

    let _ = std::fs::remove_file(&oma);
    drop((flac_guard, gif_guard));
}

fn aea_stream() -> Vec<u8> {
    // Only the header shape matters for the metadata layer: 2048-byte AEA
    // header, stereo flag, followed by opaque payload bytes.
    let mut raw = vec![0u8; 2048 + 384 * 4];
    raw[..4].copy_from_slice(&[0x00, 0x08, 0x00, 0x00]);
    raw[264] = 2;
    for (index, byte) in raw[2048..].iter_mut().enumerate() {
        *byte = (index % 251) as u8;
    }
    raw
}

#[test]
fn the_cli_safely_skips_tags_for_containers_without_a_tag_area() {
    let exe = env!("CARGO_BIN_EXE_atrac3");
    let original = aea_stream();
    let (aea, _aea_guard) = write_temp("aeatags", "aea", &original);
    let (gif_path, _gif_guard) = write_temp("aeatags", "gif", TINY_GIF);

    let run = std::process::Command::new(exe)
        .arg("--edit")
        .arg(&aea)
        .arg("--tag")
        .arg("title=Should Not Land")
        .arg("--cover")
        .arg(&gif_path)
        .output()
        .expect("run the cli");
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    assert!(
        run.status.success(),
        "AEA must end safely, not fail: {stdout}{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        stdout.contains("AEA (ATRAC1)"),
        "names the target: {stdout}"
    );
    assert!(
        stdout.contains("安全结束"),
        "says it ended safely: {stdout}"
    );
    assert_eq!(
        std::fs::read(&aea).expect("read back"),
        original,
        "the audio bytes must not change"
    );

    let copy = temp_path("aeatags", "aea");
    let run = std::process::Command::new(exe)
        .arg("--edit")
        .arg(&aea)
        .arg("-o")
        .arg(&copy)
        .arg("--tag")
        .arg("artist=Still Copying")
        .output()
        .expect("run the cli");
    assert!(
        run.status.success(),
        "copying to -o must still succeed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(std::fs::read(&copy).expect("read copy"), original);
    let _ = std::fs::remove_file(&copy);

    let run = std::process::Command::new(exe)
        .arg("--edit")
        .arg(&aea)
        .arg("--tag")
        .arg("title=Strict")
        .arg("--strict-tags")
        .output()
        .expect("run the cli");
    assert!(
        !run.status.success(),
        "--strict-tags is the explicit opt-in to a hard failure"
    );

    let bare = vec![0x5Au8; 4096];
    let (raw_path, _raw_guard) = write_temp("rawtags", "bin", &bare);
    let run = std::process::Command::new(exe)
        .arg("--edit")
        .arg(&raw_path)
        .arg("--tag")
        .arg("title=No Container")
        .output()
        .expect("run the cli");
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    assert!(
        run.status.success(),
        "a bare stream must end safely: {stdout}{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(stdout.contains("裸码流"), "names the target: {stdout}");
    assert_eq!(std::fs::read(&raw_path).expect("read back"), bare);
}

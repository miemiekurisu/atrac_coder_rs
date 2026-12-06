//! Byte-level audit of the generated ATRAC3plus encoder constant layer.
//!
//! `atrac3/src/atrac3plus/encoder/tables.rs` is produced offline by
//! `work/gen_plus_encoder_tables.py`.  The generator records a SHA-256 per
//! reference `.bin` file plus a SHA-256 over a canonical text rendering of every
//! baked table.  These tests recompute both from the Rust literals, so a table
//! that drifted during generation cannot pass.

use atrac3::atrac3plus::encoder::tables as t;
use atrac3::sha256::Sha256;

fn sha_bytes(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finish_hex()
}

fn digest(lines: &[String]) -> String {
    let mut text = lines.join("\n");
    text.push('\n');
    sha_bytes(text.as_bytes())
}

/// `canon_ints`: `"<tag> <count> <v0> <v1> ..."`.
fn ci<T: Into<i64> + Copy>(tag: &str, vs: &[T]) -> String {
    let joined: Vec<String> = vs.iter().map(|v| (*v).into().to_string()).collect();
    format!("{tag} {} {}", vs.len(), joined.join(" "))
}

/// `canon_floats`: floats are pinned through their exact f64 bit pattern.
fn cf(tag: &str, vs: &[f32]) -> String {
    let joined: Vec<String> = vs
        .iter()
        .map(|v| format!("@{:016x}", f64::from(*v).to_bits()))
        .collect();
    format!("{tag} {} {}", vs.len(), joined.join(" "))
}

/// `canon_rows`: one header line plus one comma separated line per row.
fn cr<T: Into<i64> + Copy>(tag: &str, rows: &[&[T]]) -> Vec<String> {
    let mut out = vec![format!("{tag} rows={}", rows.len())];
    for row in rows {
        let joined: Vec<String> = row.iter().map(|v| (*v).into().to_string()).collect();
        out.push(joined.join(","));
    }
    out
}

#[test]
fn every_baked_byte_blob_matches_its_reference_digest() {
    assert_eq!(t::BLOBS.len(), 46, "encoder-only byte table count");
    let mut total = 0usize;
    for (name, blob, want) in t::BLOBS.iter() {
        let bytes = t::blob(*blob);
        assert_eq!(bytes.len(), blob.len, "blob {name} length");
        assert_eq!(&sha_bytes(bytes), want, "blob {name} sha256");
        total += blob.len;
    }
    assert_eq!(
        total,
        t::RAW_HEX.len() / 2,
        "blob arena covers RAW_HEX exactly"
    );
}

#[test]
fn shared_tables_stay_out_of_the_encoder_layer() {
    // tone_windows.bin belongs to the decoder closure; baking it twice would
    // mean the encoder/decoder table split drifted.
    assert!(t::blob_by_name("tone_windows.bin").is_none());
    assert!(t::blob_by_name("native_vlc_tables.json").is_none());
    assert!(t::blob_by_name("encoder_books.json").is_none());
    assert!(t::blob_by_name("post_constants.bin").is_some());
}

fn table_lines(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    match name {
        "wl_cost" => out.extend(cr(
            "wl_cost",
            &t::WL_COST_TABLES.iter().map(|r| &r[..]).collect::<Vec<_>>(),
        )),
        "sf_mode" => {
            out.push(ci("sf_offsets", &t::SF_MODE_OFFSETS));
            out.push(ci("sf_avg", &t::SF_MODE_AVG));
            out.push(ci("sf_shapes", &t::SF_MODE_SHAPES));
            out.push(ci("sf_groups", &t::SF_MODE_GROUPS));
            let mut rows: Vec<&[u8]> = t::SF_MODE_LENGTHS_LONG.iter().map(|r| &r[..]).collect();
            rows.extend(t::SF_MODE_LENGTHS_SHORT.iter().map(|r| &r[..]));
            out.extend(cr("sf_lengths", &rows));
        }
        "tone_fft" => {
            out.push(ci("tone_fft_swap_a", &t::TONE_FFT_SWAP_A));
            out.push(ci("tone_fft_swap_b", &t::TONE_FFT_SWAP_B));
            out.push(cf("tone_fft_twiddle", &t::TONE_FFT_TWIDDLE));
            out.push(cf("tone_fft_post", &t::TONE_FFT_POST));
            out.push(cf("tone_fft_half", &[t::TONE_FFT_HALF]));
        }
        "post_budget" => {
            out.push(ci("post_group_count", &t::POST_GROUP_COUNT));
            out.push(ci("post_group", &t::POST_GROUP));
            out.push(ci("post_band", &t::POST_BAND));
            out.push(ci("post_offset_lo", &t::POST_OFFSET_LO));
            out.push(ci("post_offset_hi", &t::POST_OFFSET_HI));
            out.push(ci("post_cost", &t::POST_COST));
            out.push(ci("post_sf_start", &t::POST_SF_START));
            out.push(ci("post_sf_band", &t::POST_SF_BAND));
            out.push(ci("post_sf_group", &t::POST_SF_GROUP));
            out.push(cf("post_threshold", &t::POST_THRESHOLD));
            out.push(cf("post_wl_cut", &t::POST_WL_CUT));
            out.push(cf("post_sf_scale", &t::POST_SF_SCALE));
            out.push(cf("post_wl_scale", &t::POST_WL_SCALE));
            out.push(cf("post_noise_levels", &t::POST_NOISE_LEVELS));
            out.push(cf("post_noise_wave", &t::POST_NOISE_WAVE));
            out.push(cf("post_energy_scales", &t::POST_ENERGY_SCALES));
            out.push(cf("post_scale_hi", &[t::POST_SCALE_HI]));
            out.push(cf("post_scale_lo", &[t::POST_SCALE_LO]));
        }
        "encoder_books" => {
            for book in t::encoder_books() {
                let d = book.descriptor;
                let mut head: Vec<i64> = vec![
                    i64::from(d.width),
                    d.lanes as i64,
                    d.group as i64,
                    i64::from(d.shift),
                    i64::from(d.separate_sign),
                    i64::from(d.bits),
                    d.mask,
                ];
                head.push(book.codewords.len() as i64);
                out.push(ci(&format!("book_{:x}", book.addr), &head));
                out.push(ci(&format!("cw_{:x}", book.addr), book.codewords));
            }
        }
        other => panic!("unknown table {other}"),
    }
    out
}

#[test]
fn canonical_spec_digests_match_the_generator() {
    let mut all: Vec<String> = Vec::new();
    for (name, blob, want) in t::BLOBS.iter() {
        all.push(format!("blob {} {} {}", name, blob.len, want));
    }
    for (tag, want) in t::CANON_SHA.iter() {
        if *tag == "total" {
            assert_eq!(&digest(&all), want, "total canonical spec");
            continue;
        }
        let start = all.len();
        all.extend(table_lines(tag));
        assert_eq!(&digest(&all[start..]), want, "table {tag}");
    }
    assert_eq!(all.len(), 199, "canonical line count");
}

#[test]
fn encoder_books_reproduce_the_reference_dictionary() {
    assert_eq!(t::ENCODER_BOOKS.len(), 56, "encoder book count");
    let mut seen = std::collections::HashSet::new();
    let mut words = 0usize;
    for book in t::encoder_books() {
        assert!(seen.insert(book.addr), "duplicate book address");
        assert!(t::encoder_book(book.addr).is_some());
        let d = book.descriptor;
        assert_eq!(d.lanes, 1usize << d.shift, "book {:x}", book.addr);
        assert!(matches!(d.group, 1 | 2 | 4));
        assert!(d.separate_sign == 0 || d.separate_sign == 1);
        assert_eq!(d.mask, (1i64 << d.bits) - 1, "book {:x} mask", book.addr);
        assert!(matches!(book.codewords.len(), 8 | 16 | 64 | 256));
        assert_eq!(book.codewords.len() % (d.lanes * d.group), 0);
        words += book.codewords.len();
    }
    assert_eq!(words, 10176, "total codewords");
    assert!(t::encoder_book(0x2a9c10).is_none(), "unknown address");
    // Reference file insertion order is preserved, and it is not sorted.
    let addrs: Vec<u32> = t::encoder_books().iter().map(|b| b.addr).collect();
    assert_eq!(addrs[0], 0x2a9d60);
    assert_eq!(*addrs.last().unwrap(), 0x2a9ca0);
    assert_ne!(addrs, {
        let mut sorted = addrs.clone();
        sorted.sort_unstable();
        sorted
    });
}

#[test]
fn float_tables_are_exact_float32() {
    // The generator asserts this too; re-checking here guards against a future
    // generator change silently widening a table.
    for value in t::POST_SF_SCALE.iter().chain(t::POST_NOISE_WAVE.iter()) {
        assert_eq!(f32::from_bits(value.to_bits()), *value);
    }
    assert_eq!(t::TONE_FFT_HALF, 0.5f32);
    assert_eq!(t::POST_SCALE_LO, 0.5f32);
    assert_eq!(t::POST_SCALE_HI.to_bits(), 0x3e99999a);
}

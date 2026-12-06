//! Provenance checks for the ATRAC3plus encoder spectral layer constants.
//!
//! tests/plus_dsp_spectral.rs pins what the spectral layer computes.  This file
//! pins where its constants come from.  The port regenerates the derived tables
//! (quant unit widths, the unit offset prefix sum, the scale factor ladder, the
//! superband map and the superband unit limits) with `const fn`, and reads the
//! irreducible scalars out of the baked constant arena in
//! atrac3plus/encoder/tables.rs.  Neither may drift from the bytes the frozen
//! R179 reference ships, and no reference file is opened at run time.
//!
//! Blob layouts the assertions rely on:
//!
//!   SF_GEOMETRY_BIN             32 unit widths as u8, then 33 unit offsets as
//!                               little-endian uint16
//!   SF_SCALE_TABLE_BIN          64 scale magnitudes as little-endian binary32
//!   SF_CONSTANTS_BIN            45 scalars as little-endian binary32
//!   CORRELATION_BAND_TABLE_BIN  33 superband indexes as u8
//!   SEED_WL_CONSTANTS_BIN       33 superband indexes and 17 unit limits as u8,
//!                               then 4 scalars as little-endian binary32
//!   SCORE_CONTROL_CONSTANTS_BIN 17 unit limits as u8, then 2 scalars
//!   SPECTRAL_METRIC_CONSTANTS_BIN 32 unit widths as u8, 33 unit offsets as
//!                               little-endian uint16, then 3 scalars
//!   POST_CONSTANTS_BIN          5 scalars as little-endian binary32

use atrac3::atrac3plus::encoder::dsp::spectral::{metric, post, score, seed_wl, sf};
use atrac3::atrac3plus::encoder::tables;

/// Bytes in one little-endian binary32 slot.
const FLOAT: usize = 4;

/// Bytes of unit width table ahead of the unit offsets in a geometry blob.
const WIDTH_BYTES: usize = sf::UNITS;

/// Byte offset of the superband map inside `seed_wl_constants.bin`.
const BAND_PREFIX: usize = sf::GEOMETRY_ENTRIES;

/// Bytes of packed tables ahead of the seed wordlength scalars.
const SEED_SCALARS: usize = BAND_PREFIX + score::SUPERBANDS;

/// Bytes of packed tables ahead of the metric scalars.
const METRIC_SCALARS: usize = WIDTH_BYTES + sf::GEOMETRY_ENTRIES * 2;

/// Decode one little-endian binary32 slot.
fn f32_at(bytes: &[u8], at: usize) -> f32 {
    let slot = &bytes[at..at + FLOAT];
    f32::from_le_bytes([slot[0], slot[1], slot[2], slot[3]])
}

/// Decode one little-endian uint16 slot.
fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

/// Decode one little-endian uint32 slot.
fn u32_at(bytes: &[u8], at: usize) -> u32 {
    let slot = &bytes[at..at + FLOAT];
    u32::from_le_bytes([slot[0], slot[1], slot[2], slot[3]])
}

/// Assert two binary32 values share one bit pattern, so signed zeros and the
/// NaN payloads the reference carries compare exactly.
fn assert_bits(got: f32, want: f32) {
    assert_eq!(got.to_bits(), want.to_bits(), "{got} != {want}");
}

#[test]
fn unit_widths_match_the_reference_geometry_tables() {
    let geometry = tables::blob(tables::SF_GEOMETRY_BIN);
    assert_eq!(geometry.len(), 98, "sf_geometry.bin layout");
    let metric = tables::blob(tables::SPECTRAL_METRIC_CONSTANTS_BIN);
    for unit in 0..sf::UNITS {
        let width = sf::unit_width(unit);
        assert_eq!(width, usize::from(geometry[unit]), "unit {unit} width");
        assert_eq!(width, usize::from(metric[unit]), "metric unit {unit} width");
    }
}

#[test]
fn unit_offsets_match_the_reference_geometry_tables() {
    let geometry = tables::blob(tables::SF_GEOMETRY_BIN);
    let metric = tables::blob(tables::SPECTRAL_METRIC_CONSTANTS_BIN);
    for unit in 0..sf::GEOMETRY_ENTRIES {
        let at = WIDTH_BYTES + unit * 2;
        assert_eq!(
            sf::geometry(unit),
            usize::from(u16_at(geometry, at)),
            "unit {unit} offset"
        );
        assert_eq!(
            sf::geometry(unit),
            usize::from(u16_at(metric, at)),
            "metric unit {unit} offset"
        );
    }
    assert_eq!(
        sf::geometry(sf::UNITS),
        sf::ROW_SAMPLES,
        "the row closes the last unit"
    );
}

#[test]
fn scale_ladder_matches_the_reference_scale_table() {
    let blob = tables::blob(tables::SF_SCALE_TABLE_BIN);
    assert_eq!(
        blob.len(),
        sf::SCALE_ENTRIES * FLOAT,
        "sf_scale_table.bin layout"
    );
    for index in 0..sf::SCALE_ENTRIES {
        assert_eq!(
            sf::SCALE_WORDS[index],
            u32_at(blob, index * FLOAT),
            "scale {index} bits"
        );
        assert_bits(sf::scale(index), f32_at(blob, index * FLOAT));
    }
}

#[test]
fn superband_map_matches_both_reference_tables() {
    let correlation = tables::blob(tables::CORRELATION_BAND_TABLE_BIN);
    let seed = tables::blob(tables::SEED_WL_CONSTANTS_BIN);
    assert_eq!(
        correlation.len(),
        sf::GEOMETRY_ENTRIES,
        "correlation_band_table.bin layout"
    );
    for unit in 0..sf::GEOMETRY_ENTRIES {
        assert_eq!(
            seed_wl::BANDS[unit],
            correlation[unit],
            "correlation superband for {unit} units"
        );
        assert_eq!(
            seed_wl::BANDS[unit],
            seed[unit],
            "seed superband for {unit} units"
        );
    }
}

#[test]
fn superband_unit_limits_match_both_reference_tables() {
    let seed = tables::blob(tables::SEED_WL_CONSTANTS_BIN);
    let control = tables::blob(tables::SCORE_CONTROL_CONSTANTS_BIN);
    assert_eq!(
        control.len(),
        score::SUPERBANDS + 2 * FLOAT,
        "score_control_constants.bin layout"
    );
    for band in 0..score::SUPERBANDS {
        let limit = sf::band_limit(band);
        assert_eq!(
            limit,
            seed_wl::BOUND[band],
            "seed unit limit for superband {band}"
        );
        assert_eq!(
            limit,
            score::LIMITS[band],
            "score unit limit for superband {band}"
        );
        assert_eq!(
            limit,
            usize::from(seed[BAND_PREFIX + band]),
            "blob unit limit for superband {band}"
        );
        assert_eq!(
            limit,
            usize::from(control[band]),
            "control unit limit for superband {band}"
        );
    }
    assert_eq!(
        sf::band_limit(0),
        0,
        "the first superband opens at the head"
    );
    assert_eq!(
        sf::band_limit(score::SUPERBANDS - 1),
        sf::UNITS,
        "the last superband opens at the tail"
    );
}

#[test]
fn metric_scalars_sit_where_the_port_reads_them() {
    let blob = tables::blob(tables::SPECTRAL_METRIC_CONSTANTS_BIN);
    assert_eq!(blob.len(), 110, "spectral_metric_constants.bin layout");
    assert_bits(metric::zero(), f32_at(blob, METRIC_SCALARS));
    assert_bits(metric::one(), f32_at(blob, METRIC_SCALARS + FLOAT));
    assert_bits(metric::half(), f32_at(blob, METRIC_SCALARS + 2 * FLOAT));
    assert_eq!(
        METRIC_SCALARS + 3 * FLOAT,
        blob.len(),
        "no unread metric scalar"
    );
}

#[test]
fn score_scalars_sit_where_the_port_reads_them() {
    let blob = tables::blob(tables::SCORE_CONTROL_CONSTANTS_BIN);
    assert_bits(score::four(), f32_at(blob, score::SUPERBANDS));
    assert_bits(score::six(), f32_at(blob, score::SUPERBANDS + FLOAT));
    assert_eq!(
        score::SUPERBANDS + 2 * FLOAT,
        blob.len(),
        "no unread score scalar"
    );
}

#[test]
fn seed_wordlength_scalars_sit_where_the_port_reads_them() {
    let blob = tables::blob(tables::SEED_WL_CONSTANTS_BIN);
    assert_eq!(blob.len(), 66, "seed_wl_constants.bin layout");
    assert_bits(seed_wl::eps(), f32_at(blob, SEED_SCALARS));
    assert_bits(seed_wl::four(), f32_at(blob, SEED_SCALARS + FLOAT));
    assert_bits(seed_wl::eight(), f32_at(blob, SEED_SCALARS + 2 * FLOAT));
    assert_bits(seed_wl::one(), f32_at(blob, SEED_SCALARS + 3 * FLOAT));
    assert_eq!(
        SEED_SCALARS + 4 * FLOAT,
        blob.len(),
        "no unread seed scalar"
    );
}

#[test]
fn swap_scalars_sit_where_the_port_reads_them() {
    let blob = tables::blob(tables::POST_CONSTANTS_BIN);
    assert_eq!(blob.len(), 5 * FLOAT, "post_constants.bin layout");
    assert_bits(post::new_threshold(), f32_at(blob, 0));
    assert_bits(post::old_threshold(), f32_at(blob, FLOAT));
    assert_bits(post::correlation_floor(), f32_at(blob, 2 * FLOAT));
    assert_bits(post::low_scale(), f32_at(blob, 3 * FLOAT));
    assert_bits(post::tonal_scale(), f32_at(blob, 4 * FLOAT));
}

#[test]
fn scale_factor_scalars_sit_where_the_port_reads_them() {
    let blob = tables::blob(tables::SF_CONSTANTS_BIN);
    assert_eq!(blob.len(), 45 * FLOAT, "sf_constants.bin layout");
    assert_bits(sf::scale_numerator(), f32_at(blob, 0));
    assert_bits(sf::peak_factor(), f32_at(blob, 13 * FLOAT));
    assert_bits(sf::clip_low(), f32_at(blob, 43 * FLOAT));
    assert_bits(sf::clip_high(), f32_at(blob, 44 * FLOAT));
}

//! Port of front_seed_r82.py: the PCM to seed boundary of the R179 front end.
//!
//! R82 is R81's spectral report plus the three seed decisions the allocation
//! backend reads: [`score_seed`], [`sharing`] and [`seed_wordlengths`].  Like the
//! reference it is *not* a complete encoder and emits no frame payload.
//!
//! Semantics reproduced verbatim:
//!
//! * `self.sharing_state=self.codec_controls.group_state` (`:14`) is read once at
//!   construction, so a rate whose group control is not 1 or 2 fails inside
//!   [`sharing`] (`native_seed_sharing.py:31`) on the first frame rather than in
//!   `__init__`.
//! * `self.previous_band` (`:14`, `:24`) is *lagged*: `bands` is the value stored
//!   before this frame's assignment, so the first frame is scored against two
//!   rows of zeros.
//! * `self.pqf_history` (`:14`, `:20`) is a two entry FIFO.  `pop(0)` then
//!   `append(o['scores'])` makes `secondary` the score row from two frames ago,
//!   seeded with two `INITIAL` rows.
//! * `bands` has one cell per *scored* band padded out to sixteen
//!   (`:24 (0.,)*(16-len(g['details']))`), so a short correlation row is a short
//!   band row here too; the model keeps a [`Vec`] rather than a fixed array so a
//!   correlation row longer than sixteen stays as long as the reference's.
//! * `v[1][k]` (`:24`) is `Evaluation.sums` slot `k`: `left` for 0 and `right`
//!   for 1, the first two fields of the reference `sums` tuple
//!   (`native_gain_correlation.py:18-23`).
//! * `int(record(a)==record(b))` (`:19`) compares the reference `record`
//!   projection (`native_gain_stereo_post.py:10-11`), i.e. [`record_identity`],
//!   over `zip(*o['gain_records'])`, which stops with the shorter channel row.
//! * `grades=tuple(s16(x[0]) for x in o['gain_headers'])` (`:17`) is the
//!   sixteen-bit grade of each channel header, so [`s16`] wraps it here too.
//! * `struct.unpack('<2048I',struct.pack('<2048f',*row))` (`:22`) reinterprets
//!   the bits rather than converting them, and `pack` counts its arguments: a
//!   row of any other length is a `struct.error`.
//! * `sc['scores']` reaches [`seed_wordlengths`] as binary32 rows.  Every
//!   element `initial_score` produces is wrapped in `f32(...)`
//!   (`native_score.py:15`, `:16`, `:20`, `:22`, `:23`, `:26`, `:29`), so each
//!   score is already exactly a binary32 value and narrowing loses nothing.
//! * The rest of `:23`'s argument list is plain dictionary reads, so the only
//!   fallible one, `stereo_config(self.rate)[0]`, is evaluated in its own
//!   position.
//!
//! Reference:
//! `ATRAC3plus_R179_Metadata_M1/R179_final_audit/candidate/front_seed_r82.py`.

use crate::atrac3plus::encoder::dsp::gain_candidates::Cells;
use crate::atrac3plus::encoder::dsp::gain_correlation::{self, ENERGY_CELLS};
use crate::atrac3plus::encoder::dsp::gain_stereo_post::record_identity;
use crate::atrac3plus::encoder::dsp::spectral::seed_wl::{seed_wordlengths, SeedWordlengths};
use crate::atrac3plus::encoder::dsp::spectral::sf;
use crate::atrac3plus::encoder::error::{key_owned, runtime_owned, EncoderResult};
use crate::atrac3plus::encoder::front_gain::stereo_config;
use crate::atrac3plus::encoder::front_spectral::{FrontSpectralFrame, FrontSpectralR81};
use crate::atrac3plus::encoder::seed::score_seed::{score_seed, ScoreSeed};
use crate::atrac3plus::encoder::seed::sharing::{sharing, Sharing};
use crate::atrac3plus::encoder::writer::bits::s16;

/// Cells `self.previous_band` and `self.pqf_history` rows hold (`:14`).
const BAND_CELLS: usize = ENERGY_CELLS;

/// Words in the reinterpreted spectrum, `struct.pack('<2048f',...)` (`:22`).
const SPECTRUM_WORDS: usize = 2048;

/// Bitrates the reference takes the direct 2 sharing path (`:21`).
const DIRECT_TWO_RATES: [i64; 2] = [320, 352];

/// `o['seed']`: the three seed products plus the band values they used (`:26`).
#[derive(Clone, Debug)]
pub struct Seed {
    /// `score`: the scoring bundle (`:17`).
    pub score: ScoreSeed,
    /// `sharing`: the stereo sharing decision (`:23`).
    pub sharing: Sharing,
    /// `wl`: the seed wordlengths (`:25`).
    pub wordlengths: SeedWordlengths,
    /// `band_values`: the previous frame's band sums (`:24`).
    pub band_values: [Vec<f32>; 2],
}

/// One `FrontSeedR82.process` result: the R81 frame plus `seed`.
#[derive(Clone, Debug)]
pub struct SeedFrame {
    /// Everything `super().process(raw)` reported.
    pub frame: FrontSpectralFrame,
    /// `out['seed']`.
    pub seed: Seed,
}

/// `bands=self.previous_band` then the new rows (`:24`).
///
/// `tuple(v[1][k] for v in g['details'])+(0.,)*(16-len(g['details']))`: slot `k`
/// of each band's folded energy sum, padded up to `BAND_CELLS`.
fn band_row(details: &[gain_correlation::Evaluation], slot: usize) -> Vec<f32> {
    let mut row: Vec<f32> = details
        .iter()
        .map(|entry| match slot {
            1 => entry.sums.right,
            _ => entry.sums.left,
        })
        .collect();
    if row.len() < BAND_CELLS {
        row.resize(BAND_CELLS, 0.0);
    }
    row
}

/// `spec=struct.unpack('<2048I',struct.pack('<2048f',*row))` (`:22`).
fn spectrum_words(row: &[f32]) -> EncoderResult<Vec<u32>> {
    if row.len() != SPECTRUM_WORDS {
        return Err(runtime_owned(format!(
            "pack expected {SPECTRUM_WORDS} items for packing (got {})",
            row.len()
        )));
    }
    Ok(row
        .iter()
        .map(|value| u32::from_le_bytes(value.to_le_bytes()))
        .collect())
}

/// `af` (`:19`): one equality bit per pair of final gain records.
fn analysis_flags(records: &(Vec<Cells>, Vec<Cells>)) -> EncoderResult<Vec<i64>> {
    let mut flags = Vec::with_capacity(records.0.len().min(records.1.len()));
    for (left, right) in records.0.iter().zip(records.1.iter()) {
        let same = record_identity(left)? == record_identity(right)?;
        flags.push(i64::from(same));
    }
    Ok(flags)
}

/// `sc['scores']` as the binary32 rows [`seed_wordlengths`] takes.
///
/// See the module header: the reference builds every score through `f32(...)`, so
/// this cast is exact.
fn score_rows(scores: &[Vec<f64>; 2]) -> [Vec<f32>; 2] {
    [
        scores[0].iter().map(|value| *value as f32).collect(),
        scores[1].iter().map(|value| *value as f32).collect(),
    ]
}

/// `FrontSeedR82`: front_seed_r82.py:12.
#[derive(Clone, Debug)]
pub struct FrontSeedR82 {
    /// `super()`: the R81 spectral front.
    front: FrontSpectralR81,
    /// `self.rate`.
    rate: i64,
    /// `self.sharing_state`: the group control the sharing filter obeys.
    sharing_state: i64,
    /// `self.previous_band`: the lagged band sums.
    previous_band: [Vec<f32>; 2],
    /// `self.pqf_history`: the two most recent score rows, oldest first.
    pqf_history: [[f32; BAND_CELLS]; 2],
}

impl FrontSeedR82 {
    /// `FrontSeedR82.__init__`: front_seed_r82.py:13-14.
    pub fn new(rate: i64) -> EncoderResult<Self> {
        let front = FrontSpectralR81::new(rate)?;
        // self.sharing_state=self.codec_controls.group_state
        let sharing_state = front.codec_controls().group_state;
        Ok(FrontSeedR82 {
            // super().__init__(rate)
            front,
            rate,
            sharing_state,
            // self.previous_band=((0.,)*16,)*2
            previous_band: [vec![0.0; BAND_CELLS], vec![0.0; BAND_CELLS]],
            // self.pqf_history=[(INITIAL,)*16]*2
            pqf_history: [[gain_correlation::initial(); BAND_CELLS]; 2],
        })
    }

    /// The bitrate this stage was built for.
    pub fn rate(&self) -> i64 {
        self.rate
    }

    /// `self.sharing_state`.
    pub fn sharing_state(&self) -> i64 {
        self.sharing_state
    }

    /// `FrontSeedR82.process`: front_seed_r82.py:15-26.
    pub fn process(&mut self, raw: &[u8]) -> EncoderResult<SeedFrame> {
        // o=super().process(raw)
        let frame = self.front.process(raw)?;
        let record = &frame.spectral.record;
        // mode=RATE_CONFIG[self.rate]
        let mode = i64::from(
            gain_correlation::rate_config(self.rate).ok_or_else(|| key_owned(self.rate))?,
        );
        // n=s['units'];nb=o['geometry'].bands
        let units = record.units;
        let bands = frame.mdct.gain.front.geometry.bands;
        // grades=tuple(s16(x[0]) for x in o['gain_headers'])
        let grades: Vec<i64> = frame
            .mdct
            .gain
            .gain_headers
            .iter()
            .map(|header| s16(header.grade))
            .collect();
        // sc=score_seed(s,grades,mode,o['flags'])
        let score = score_seed(
            &frame.spectral,
            &grades,
            mode,
            frame.mdct.gain.front.front.flags != 0,
        )?;
        // af=tuple(int(record(a)==record(b)) for a,b in zip(*o['gain_records']))
        let flags = analysis_flags(&frame.mdct.gain.gain_records)?;
        // secondary=self.pqf_history.pop(0);self.pqf_history.append(o['scores'])
        let secondary = self.pqf_history[0];
        self.pqf_history = [self.pqf_history[1], frame.mdct.gain.front.front.scores];
        // direct=2 if self.rate in (320,352) else 3
        let direct = if DIRECT_TWO_RATES.contains(&self.rate) {
            2
        } else {
            3
        };
        // spec=struct.unpack('<2048I',struct.pack('<2048f',*s['normalized'][1]))
        let spec = spectrum_words(&record.normalized[1])?;
        let correlation = &frame.mdct.gain.front.correlation;
        // sh=sharing(...)
        let sharing = sharing(
            mode,
            units,
            bands,
            direct,
            &[0i64; sf::UNITS],
            &record.diff_peaks,
            &[
                record.scale_factors[0].as_slice(),
                record.scale_factors[1].as_slice(),
            ],
            &[
                frame.spectral.metric_average[0].as_slice(),
                frame.spectral.metric_average[1].as_slice(),
            ],
            &record.diff_sf,
            stereo_config(self.rate)?.0,
            &correlation.correlation,
            &secondary,
            &[
                frame.spectral.metric[0].as_slice(),
                frame.spectral.metric[1].as_slice(),
            ],
            self.sharing_state,
            &spec,
            &flags,
        )?;
        // bands=self.previous_band;self.previous_band=tuple(...)
        let band_values = std::mem::replace(
            &mut self.previous_band,
            [
                band_row(&correlation.details, 0),
                band_row(&correlation.details, 1),
            ],
        );
        let scores = score_rows(&score.scores);
        // wl=seed_wordlengths(mode,n,nb,sc['scores'],s['score_history_sf'],
        //                     sc['limits'],sh[0],bands)
        let wordlengths = seed_wordlengths(
            mode,
            units,
            bands,
            [scores[0].as_slice(), scores[1].as_slice()],
            [
                frame.spectral.score_history_sf[0].as_slice(),
                frame.spectral.score_history_sf[1].as_slice(),
            ],
            &score.limits,
            &sharing.flags,
            [band_values[0].as_slice(), band_values[1].as_slice()],
        )?;
        Ok(SeedFrame {
            frame,
            seed: Seed {
                score,
                sharing,
                wordlengths,
                band_values,
            },
        })
    }
}

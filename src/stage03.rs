//! Online reference stage-03 front end: QMF -> mode pre-encode -> +0x17A70 gain
//! choice -> +0x6760 spectral transform, for one 4096 byte PCM16 frame.
//!
//! This single type serves both profiles.  LP2 (`Profile::Lp2`) reproduces
//! `OnlineGainStage03`; LP4 (`Profile::Lp4`) reproduces `LP4GainStage`, which
//! only swaps the +0x17880 mode-rounding feedback and the ch1 child-mode
//! dispatch, exactly as `lp4/gain_mode_r2.py` does.

use crate::dsp::{qmf_1024, transform_native_working_state};
use crate::gain::{choose_gain_from_work, lp4_choose_gain_from_work, GainChoiceResult};
use crate::mode::{advance_mode_and_preencode, initialize_full_mode_work, Profile, Stage04Setup};

pub type Result<T> = std::result::Result<T, String>;

pub const PCM_FRAME_BYTES: usize = 4096;
pub const ROOT_BYTES: usize = 0x20000;
pub const CHANNEL_BASE: usize = 0xC80;
pub const CHANNEL_STRIDE: usize = 0x2D70;
pub const QMF_HISTORY_WORDS: usize = 138;
pub const MODE_ORDER: [usize; 4] = [3, 2, 1, 0];

/// Per-channel stage-03 output for one PCM frame.
#[derive(Clone, Debug)]
pub struct ChannelGainDecisions {
    pub channel: usize,
    /// Original descending mode order 3, 2, 1, 0.
    pub controls: Vec<GainChoiceResult>,
    /// +0x676C output: 1024 float32 words.
    pub qmf_output: Vec<u8>,
    /// 1024 float32 words in original reference lane order, not final ATRAC bits.
    pub spectrum: Vec<u8>,
}

pub struct OnlineGainStage03 {
    pub root: Vec<u8>,
    pub mode_init: Stage04Setup,
    pub qmf_history: [[f32; QMF_HISTORY_WORDS]; 2],
    pub frame: u64,
    pub mode_stage_calls: u64,
    pub profile: Profile,
}

fn f32_bytes(values: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * 4);
    for value in values {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

fn write_f32_slice(root: &mut [u8], offset: usize, values: &[f32]) {
    for (i, value) in values.iter().enumerate() {
        root[offset + i * 4..offset + i * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
}

#[allow(clippy::too_many_arguments)]
fn constructor(
    profile: Profile,
    sample_rate: i64,
    cutoff_hz: &[i64],
    stereo_mode: i64,
    payload_bytes: &[u32],
) -> Result<OnlineGainStage03> {
    if sample_rate != 44100 || cutoff_hz != [16500, 16500] {
        return Err(String::from(
            "only observed reference LP2 44.1kHz/16500Hz profile validated",
        ));
    }
    if payload_bytes.len() != 2 {
        return Err(String::from("stereo only"));
    }
    // Manual mode flags would violate the reference constructor provenance.
    let mut root = vec![0u8; ROOT_BYTES];
    let mode_init = initialize_full_mode_work(
        2,
        stereo_mode,
        sample_rate,
        payload_bytes,
        cutoff_hz,
        &mut root,
        false,
    )?;
    Ok(OnlineGainStage03 {
        root,
        mode_init,
        qmf_history: [[0.0f32; QMF_HISTORY_WORDS]; 2],
        frame: 0,
        mode_stage_calls: 0,
        profile,
    })
}

impl OnlineGainStage03 {
    /// Frozen LP2 profile: stereo_mode 0, 192+192 payload bytes.
    pub fn new_lp2() -> Result<OnlineGainStage03> {
        constructor(Profile::Lp2, 44100, &[16500, 16500], 0, &[192, 192])
    }

    /// Frozen LP4 profile: stereo_mode 1, 144+48 payload bytes.
    ///
    /// `new_lp4_stage_r2()` first builds the stage with the default cutoff and
    /// then re-runs the constructor with the LP4 12400/2700 Hz cutoffs; both
    /// passes are reproduced because the second one only re-initializes the
    /// first 0x6780 bytes of the root workspace.
    pub fn new_lp4() -> Result<OnlineGainStage03> {
        let mut stage = constructor(Profile::Lp4, 44100, &[16500, 16500], 1, &[144, 48])?;
        stage.mode_init = initialize_full_mode_work(
            2,
            1,
            44100,
            &[144, 48],
            &[12400, 2700],
            &mut stage.root,
            false,
        )?;
        Ok(stage)
    }

    /// Replay one 1024 sample stereo PCM16 frame through the native front end.
    pub fn process_frame(&mut self, pcm: &[u8]) -> Result<Vec<ChannelGainDecisions>> {
        if pcm.len() != PCM_FRAME_BYTES {
            return Err(match self.profile {
                Profile::Lp2 => String::from("expected exactly 1024 stereo PCM16 samples"),
                Profile::Lp4 => String::from("1024 stereo PCM16 samples required"),
            });
        }
        // +0x150F0 runs +0x676C for every channel first, then the conditional
        // +0x17880 / +0x153A0 mode path, and only then the per-channel gain.
        let mut qmf_results = [[0.0f32; 1024]; 2];
        for channel in 0..2usize {
            let mut samples = [0.0f32; 1024];
            for (i, sample) in samples.iter_mut().enumerate() {
                let raw = pcm[(i * 2 + channel) * 2..(i * 2 + channel) * 2 + 2]
                    .try_into()
                    .expect("fixed size pcm16 word");
                *sample = i16::from_le_bytes(raw) as f32;
            }
            let (qmf, history) = qmf_1024(&samples, &self.qmf_history[channel]);
            self.qmf_history[channel] = history;
            qmf_results[channel] = qmf;
            let unit = CHANNEL_BASE + channel * CHANNEL_STRIDE;
            write_f32_slice(&mut self.root, unit, &qmf);
            // Native keeps its persistent 138-word QMF history at unit+0x2800.
            write_f32_slice(&mut self.root, unit + 0x2800, &history);
        }
        if self.mode_init.root_b64 >= 0 {
            advance_mode_and_preencode(&mut self.root, self.profile)?;
            self.mode_stage_calls += 1;
        }
        let mut out = Vec::with_capacity(2);
        for channel in 0..2usize {
            let unit = CHANNEL_BASE + channel * CHANNEL_STRIDE;
            let mut controls = Vec::with_capacity(4);
            for &mode in MODE_ORDER.iter() {
                let decision = if self.profile == Profile::Lp4 && channel == 1 {
                    lp4_choose_gain_from_work(&self.root, unit, mode)?
                } else {
                    choose_gain_from_work(&self.root, unit, mode)?
                };
                self.root = decision.caller_exit_root.clone();
                controls.push(decision);
            }
            let native_unit =
                transform_native_working_state(&self.root[unit..unit + CHANNEL_STRIDE]);
            self.root[unit..unit + CHANNEL_STRIDE].copy_from_slice(&native_unit);
            out.push(ChannelGainDecisions {
                channel,
                controls,
                qmf_output: f32_bytes(&qmf_results[channel]),
                spectrum: native_unit[..4096].to_vec(),
            });
        }
        self.frame += 1;
        Ok(out)
    }
}

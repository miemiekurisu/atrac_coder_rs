//! Merged verbatim from the frozen reference crate `atrac_decoder` 0.1.1
//! (GPL-3.0-or-later, <https://github.com/miemiekurisu/atracdecoderrt>).
//! Only `crate::` module paths were rewritten to `crate::decoder::`; the
//! numeric code is untouched so it stays auditable against that reference.
//! Per-frame DSP controller: FFT -> post-rotate -> gain -> joint stereo -> QMF.

use crate::decoder::atrac3::fft::first_fft_transform;
use crate::decoder::atrac3::gain::apply_gain_native;
use crate::decoder::atrac3::gain_parser::{active_bands, GainFields};
use crate::decoder::atrac3::joint_stereo::JointStereoState;
use crate::decoder::atrac3::pcm::pcm16_stereo;
use crate::decoder::atrac3::postrotate::{
    clear_unused, interleave_overlap, postrotate, scatter_overlap,
};
use crate::decoder::atrac3::qmf::SynthesisState;
use crate::decoder::atrac3::tables::At3Tables;
use crate::decoder::DecodeError;

/// One channel's parsed inputs for the DSP stage.
pub struct ChannelUnit {
    pub fields: GainFields,
    pub used: usize,
    pub spectrum: Vec<f32>, // 1024
}

pub struct SpectralDecoder {
    lp4: bool,
    overlap: [[f32; 512]; 2],
    previous_bands: [usize; 2],
    previous_meta: [[[u32; 16]; 4]; 2],
    qmf: SynthesisState,
    js: Option<JointStereoState>,
    frame_count: u64,
}

impl SpectralDecoder {
    pub fn new(lp4: bool) -> SpectralDecoder {
        let mut pm = [[[0u32; 16]; 4]; 2];
        for ch in 0..2 {
            for band in 0..4 {
                pm[ch][band][0] = 255;
                pm[ch][band][1] = 4;
            }
        }
        SpectralDecoder {
            lp4,
            overlap: [[0f32; 512]; 2],
            previous_bands: [0, 0],
            previous_meta: pm,
            qmf: SynthesisState::new(),
            js: if lp4 {
                Some(JointStereoState::new())
            } else {
                None
            },
            frame_count: 0,
        }
    }

    pub fn begin_frame(&mut self) {
        self.frame_count = self.frame_count.wrapping_add(1);
    }

    /// Run both channels through the DSP chain and emit PCM (empty on the
    /// first frame, matching the reference's one-frame startup delay).
    pub fn decode_units(
        &mut self,
        units: &[ChannelUnit; 2],
        parser_error: bool,
        t: &At3Tables,
    ) -> Result<Vec<u8>, DecodeError> {
        let mut matrix_error = false;
        for ch in 0..2 {
            let f = &units[ch].fields;
            let (cur, active) = active_bands(units[ch].used, self.previous_bands[ch]);

            let mut g = [1f32; 4];
            for band in 0..active {
                g[band] = t.gain_levels[f.metadata[band][1] as usize];
            }

            let fft = first_fft_transform(&units[ch].spectrum, t.butterfly, &t.fft_coeff);
            let old = interleave_overlap(&self.overlap[ch]);

            let mut stack = [0f32; 1536];
            stack[..512].copy_from_slice(&old);
            stack[512..].copy_from_slice(&fft);
            let (new, lanes) = postrotate(&stack, &g, &t.rot_order, &t.rot_coeff);

            let gain = apply_gain_native(
                &lanes,
                &self.previous_meta[ch],
                &t.gain_levels,
                &t.gain_interp,
            )?;
            let (overlap, cleared) = clear_unused(&scatter_overlap(&new), &gain, active);
            self.overlap[ch] = overlap;
            self.previous_bands[ch] = cur;
            self.qmf.prepare(ch, &cleared);

            if self.lp4 && ch == 1 {
                let left: Vec<f32> = self.qmf.work[0][138..1162].to_vec();
                let right: Vec<f32> = self.qmf.work[1][138..1162].to_vec();
                let (l, r) = self.js.as_ref().unwrap().render(&left, &right, t);
                self.qmf.work[0][138..1162].copy_from_slice(&l);
                self.qmf.work[1][138..1162].copy_from_slice(&r);
                let hdr = f.js_header.expect("LP4 right channel carries a JS header");
                matrix_error = !self
                    .js
                    .as_mut()
                    .unwrap()
                    .advance_native(hdr, f.band_header as usize);
            }

            if !(self.lp4 && ch == 1 && matrix_error) {
                self.previous_meta[ch] = f.metadata;
            }
        }

        self.qmf.finish(&t.qmf_coeff, &t.qmf_shuffle);

        if parser_error || matrix_error {
            return Err(DecodeError::Container(
                "recovered frame; DSP state advanced, no PCM".into(),
            ));
        }

        let pcm = pcm16_stereo(
            &self.qmf.work[0][..1024],
            &self.qmf.work[1][..1024],
            t.pcm_lower,
            t.pcm_upper,
            t.pcm_bias,
        );
        if self.frame_count == 1 {
            Ok(Vec::new())
        } else {
            Ok(pcm)
        }
    }
}

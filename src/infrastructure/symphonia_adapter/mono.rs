//! Downmix decoded planes directly and keep one sinc filter per search window.

use super::{DomainError, TARGET_SAMPLE_RATE};
use rubato::{
    Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType,
    WindowFunction, audioadapter_buffers::direct::InterleavedSlice,
};
use std::ops::Range;
use symphonia::core::{
    audio::{AudioBuffer, AudioBufferRef, Signal},
    conv::IntoSample,
    sample::Sample,
};

const BLOCK: usize = 32_768;

/// For a reduced output/input ratio p/q, every output position lies on a
/// grid of p phases. Any multiple of p lets Rubato select a sinc directly.
fn sinc_phases(input_rate: u32) -> (SincInterpolationType, usize) {
    const DEFAULT_PHASES: usize = 128;
    // Bound table size at the budget already used for 24 and 48 kHz.
    const MAX_PHASES: usize = 147;

    let (mut gcd, mut remainder) = (TARGET_SAMPLE_RATE, input_rate);
    while remainder != 0 {
        (gcd, remainder) = (remainder, gcd % remainder);
    }
    let required = (TARGET_SAMPLE_RATE / gcd) as usize;
    match required {
        // Preserve the original table for integer downsampling, e.g. 44.1 kHz.
        1 => (SincInterpolationType::Nearest, DEFAULT_PHASES),
        2..=MAX_PHASES => {
            let phases = MAX_PHASES / required * required;
            (SincInterpolationType::Nearest, phases)
        }
        _ => (SincInterpolationType::Cubic, DEFAULT_PHASES),
    }
}

fn extraction(error: impl std::fmt::Display) -> DomainError {
    DomainError::ExtractionError(format!("Resampling failed: {error}"))
}

fn filter(rate: u32, size: usize) -> Result<Async<f32>, DomainError> {
    let (interpolation, oversampling_factor) = sinc_phases(rate);
    let params = SincInterpolationParameters {
        sinc_len: 256,
        f_cutoff: 0.95,
        interpolation,
        window: WindowFunction::BlackmanHarris2,
        oversampling_factor,
    };
    Async::new_sinc(
        TARGET_SAMPLE_RATE as f64 / rate as f64,
        1.0,
        &params,
        size,
        1,
        FixedAsync::Input,
    )
    .map_err(extraction)
}

fn quantize(s: &f32) -> i16 {
    (s * i16::MAX as f32).clamp(i16::MIN as f32, i16::MAX as f32) as i16
}

/// Mono PCM for one segment, including any leading gap in the decoded timeline.
pub(super) struct MonoStream {
    rate: u32,
    pending: Vec<f32>,
    resampler: Option<Async<f32>>,
    scratch: Vec<f32>,
    output: Vec<i16>,
    consumed: usize,
}

impl MonoStream {
    pub(super) fn new(rate: u32, gap: usize) -> Result<Self, DomainError> {
        if rate == 0 {
            return Err(extraction("zero sample rate"));
        }
        // Cubic interpolation depends on accumulated fractional positions.
        // Keep its single-pass rounding, while still downmixing per packet.
        let resampler = if rate != TARGET_SAMPLE_RATE
            && matches!(sinc_phases(rate).0, SincInterpolationType::Nearest)
        {
            Some(filter(rate, BLOCK + 1)?)
        } else {
            None
        };
        let mut stream = Self {
            rate,
            pending: Vec::new(),
            resampler,
            scratch: Vec::new(),
            output: Vec::new(),
            consumed: 0,
        };
        let mut remaining = gap;
        while remaining > 0 {
            let n = remaining.min(BLOCK);
            stream.pending.try_reserve(n).map_err(extraction)?;
            stream.pending.resize(stream.pending.len() + n, 0.0);
            stream.flush_blocks()?;
            remaining -= n;
        }
        Ok(stream)
    }

    pub(super) fn push(
        &mut self,
        buf: AudioBufferRef<'_>,
        range: Range<usize>,
    ) -> Result<(), DomainError> {
        if buf.spec().rate != self.rate || buf.spec().channels.is_empty() {
            return Err(extraction("invalid channel count or sample rate change"));
        }
        match buf {
            AudioBufferRef::U8(b) => self.mix(&b, range),
            AudioBufferRef::U16(b) => self.mix(&b, range),
            AudioBufferRef::U24(b) => self.mix(&b, range),
            AudioBufferRef::U32(b) => self.mix(&b, range),
            AudioBufferRef::S8(b) => self.mix(&b, range),
            AudioBufferRef::S16(b) => self.mix(&b, range),
            AudioBufferRef::S24(b) => self.mix(&b, range),
            AudioBufferRef::S32(b) => self.mix(&b, range),
            AudioBufferRef::F32(b) => self.mix(&b, range),
            AudioBufferRef::F64(b) => self.mix(&b, range),
        }
        self.flush_blocks()
    }

    fn mix<T: Sample + IntoSample<f32>>(&mut self, buf: &AudioBuffer<T>, range: Range<usize>) {
        let channels = buf.spec().channels.count();
        let left = &buf.chan(0)[range.clone()];
        match channels {
            1 => self.pending.extend(left.iter().map(|&s| s.into_sample())),
            2 => self.pending.extend(
                left.iter()
                    .zip(&buf.chan(1)[range])
                    .map(|(&l, &r)| (l.into_sample() + r.into_sample()) * 0.5),
            ),
            _ => self.pending.extend(range.map(|i| {
                (0..channels)
                    .map(|ch| buf.chan(ch)[i].into_sample())
                    .sum::<f32>()
                    / channels as f32
            })),
        }
    }

    fn flush_blocks(&mut self) -> Result<(), DomainError> {
        if self.rate == TARGET_SAMPLE_RATE {
            self.output.extend(self.pending.iter().map(quantize));
            self.pending.clear();
        } else if self.resampler.is_some() && self.pending.len() > BLOCK {
            // Leave a nonempty tail for finish(), even at exact block boundaries.
            let n = (self.pending.len() - 1) / BLOCK * BLOCK;
            for start in (0..n).step_by(BLOCK) {
                self.process(start..start + BLOCK)?;
            }
            self.pending.drain(..n);
            self.consumed += n;
        }
        Ok(())
    }

    fn process(&mut self, range: Range<usize>) -> Result<(), DomainError> {
        let block = &self.pending[range];
        let Some(r) = &mut self.resampler else {
            return Err(extraction("missing filter"));
        };
        if r.input_frames_next() != block.len() {
            r.set_chunk_size(block.len()).map_err(extraction)?;
        }
        let frames = r.output_frames_next();
        self.scratch.resize(frames, 0.0);
        let input = InterleavedSlice::new(block, 1, block.len()).map_err(extraction)?;
        let mut output =
            InterleavedSlice::new_mut(&mut self.scratch, 1, frames).map_err(extraction)?;
        let (_, written) = r
            .process_into_buffer(&input, &mut output, None)
            .map_err(extraction)?;
        self.output
            .extend(self.scratch[..written].iter().map(quantize));
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<Vec<i16>, DomainError> {
        if self.pending.is_empty() {
            return Ok(self.output);
        }
        if self.resampler.is_none() {
            self.resampler = Some(filter(self.rate, self.pending.len())?);
        }
        let total = self.consumed + self.pending.len();
        if self.consumed > 0 {
            // At exact phase boundaries, rounding across blocks can leave the
            // last valid output unreported. Give Rubato one frame of lookahead.
            self.pending.push(0.0);
        }
        self.process(0..self.pending.len())?;
        if self.consumed > 0 {
            // Rubato 2 fixed-input sinc starts at 1 - filter_len and reserves
            // filter_len + 1 frames. Match its single-call floor exactly.
            let ratio = TARGET_SAMPLE_RATE as f64 / self.rate as f64;
            self.output.truncate(((total - 2) as f64 * ratio) as usize);
        }
        Ok(self.output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use symphonia::core::audio::{AsAudioBufferRef, Channels, SampleBuffer, SignalSpec};

    #[test]
    fn downmix_matches_interleaved_average_with_trim_and_gap() -> Result<(), DomainError> {
        let left = Channels::FRONT_LEFT;
        let stereo = left | Channels::FRONT_RIGHT;
        for channels in [left, stereo, stereo | Channels::FRONT_CENTRE] {
            let spec = SignalSpec::new(TARGET_SAMPLE_RATE, channels);
            let mut buf = AudioBuffer::<i16>::new(9, spec);
            buf.render_reserved(None);
            for ch in 0..channels.count() {
                for (i, sample) in buf.chan_mut(ch).iter_mut().enumerate() {
                    *sample = (i as i16 - 4) * 7123 + ch as i16 * 123;
                }
            }
            let mut reference = SampleBuffer::<f32>::new(9, spec);
            reference.copy_interleaved_ref(buf.as_audio_buffer_ref());
            let mut expected = vec![0; 3];
            let n = channels.count();
            expected.extend(
                reference.samples()[2 * n..8 * n]
                    .chunks_exact(n)
                    .map(|frame| quantize(&(frame.iter().sum::<f32>() / n as f32))),
            );
            let mut stream = MonoStream::new(spec.rate, 3)?;
            stream.push(buf.as_audio_buffer_ref(), 2..8)?;
            assert_eq!(stream.finish()?, expected);
        }
        Ok(())
    }

    #[test]
    fn block_output_matches_single_pass_pcm() -> Result<(), DomainError> {
        for (rate, len) in [
            (48_000, BLOCK - 1),
            (24_000, BLOCK),
            (44_100, BLOCK + 1),
            (48_000, 2 * BLOCK),
            (24_000, 120_129),
            (96_000, 192_002),
            (16_000, 160_129),
            (32_000, 160_129),
            (12_347, 123_472),
            (22_050, 220_129),
            (48_000, 96_002),
        ] {
            let mut seed = 1u32;
            let samples: Vec<_> = (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    seed as i32 as f32 / 2147483648.0
                })
                .collect();
            let input = InterleavedSlice::new(&samples, 1, len).map_err(extraction)?;
            let expected = filter(rate, len)?
                .process(&input, 0, None)
                .map_err(extraction)?
                .take_data();
            let mut stream = MonoStream::new(rate, 0)?;
            for packet in samples.chunks(1023) {
                stream.pending.extend_from_slice(packet);
                stream.flush_blocks()?;
                if stream.resampler.is_some() {
                    assert!(stream.pending.len() <= BLOCK);
                }
            }
            let actual = stream.finish()?;
            assert_eq!(actual.len(), expected.len(), "{rate} Hz, {len} frames");
            assert!(
                actual.iter().copied().eq(expected.iter().map(quantize)),
                "{rate} Hz, {len} frames"
            );
        }
        Ok(())
    }

    #[test]
    fn exact_phase_grids_cover_every_output_position() {
        for (rate, expected) in [
            (22_050, 128),
            (44_100, 128),
            (88_200, 128),
            (24_000, 147),
            (48_000, 147),
            (96_000, 147),
            (192_000, 147),
            (18_375, 147),
            (17_640, 145),
        ] {
            let (mode, phases) = sinc_phases(rate);
            assert!(matches!(mode, SincInterpolationType::Nearest));
            assert_eq!(phases, expected, "{rate} Hz");
            assert_eq!((rate * phases as u32) % TARGET_SAMPLE_RATE, 0);
        }
    }

    #[test]
    fn large_phase_grids_use_cubic_interpolation() {
        for rate in [8_000, 16_000, 32_000, 47_999] {
            let (mode, phases) = sinc_phases(rate);
            assert!(matches!(mode, SincInterpolationType::Cubic));
            assert_eq!(phases, 128);
        }
    }
}

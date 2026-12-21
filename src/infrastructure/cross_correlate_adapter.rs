//! Infrastructure adapter for high-precision cross-correlation matching.

use crate::domain::DomainError;
use crate::domain::traits::FineMatcher;
use cross_correlate::{Correlate, CrossCorrelate, CrossCorrelationMode};
use std::cell::RefCell;
use std::sync::Arc;

/// Adapter for the `cross_correlate` crate.
///
/// Applies high-pass filtering and z-score normalization before computing
/// cross-correlation, ensuring the peak reflects actual similarity rather
/// than signal energy.
#[derive(Debug, Default)]
pub struct CrossCorrelationAdapter;

impl CrossCorrelationAdapter {
    /// Creates a new CrossCorrelationAdapter.
    pub fn new() -> Self {
        Self
    }
}

// Full correlation uses exactly target.len() + reference.len() - 1 FFT points.
// The usual 10 s sample yields a prime length (330749). Round up to the
// smallest 2^a * 3^b so the FFT can use small radices instead.
fn fft_len(required: usize) -> usize {
    let mut best = required.next_power_of_two();
    let mut factor = 3usize;
    while factor < best {
        let power = required.div_ceil(factor).next_power_of_two();
        best = best.min(factor.saturating_mul(power));
        factor = factor.saturating_mul(3);
    }
    best
}

#[derive(Default)]
struct Workspace {
    reference: Vec<f32>,
    target: Vec<f32>,
    output: Vec<f32>,
    plan: Option<Arc<dyn CrossCorrelate<f32> + Send + Sync>>,
}

thread_local! {
    // Each Rayon worker keeps only its last plan and buffers until the scan pool exits.
    static WORKSPACE: RefCell<Workspace> = RefCell::default();
}

impl Workspace {
    fn preprocess(input: &[i16], data: &mut Vec<f32>) {
        data.clear();
        data.reserve(input.len());
        let mut prev_in = 0.0;
        let mut prev_out = 0.0;
        for &sample in input {
            let value = f32::from(sample);
            let filtered = 0.9 * (prev_out + value - prev_in);
            data.push(filtered);
            prev_in = value;
            prev_out = filtered;
        }

        let len = data.len() as f32;
        let mean = data.iter().sum::<f32>() / len;
        let variance = data.iter().map(|&x| (x - mean).powi(2)).sum::<f32>() / len;
        let std_dev = variance.sqrt().max(1e-6);
        for x in data {
            *x = (*x - mean) / std_dev;
        }
    }

    fn correlate(&mut self, reference: &[i16], target: &[i16]) -> Result<&[f32], DomainError> {
        let full = target.len() + reference.len() - 1;
        let padded = fft_len(full);
        Self::preprocess(reference, &mut self.reference);
        Self::preprocess(target, &mut self.target);
        // Pad only after normalization. Appending zeros to the target keeps
        // the lag origin fixed, and the extra tail is outside the valid search.
        self.target.resize(padded - reference.len() + 1, 0.0);
        let plan = match &self.plan {
            Some(plan) if self.output.len() == padded => plan,
            _ => {
                let plan = Correlate::create_real_f32(
                    self.target.len(),
                    reference.len(),
                    CrossCorrelationMode::Full,
                )
                .map_err(|e| {
                    DomainError::ExtractionError(format!("Correlation creation failed: {e:?}"))
                })?;
                self.output.resize(padded, 0.0);
                self.plan.insert(plan)
            }
        };
        plan.correlate(&mut self.output, &self.target, &self.reference)
            .map_err(|e| DomainError::ExtractionError(format!("Correlation failed: {e:?}")))?;
        Ok(&self.output[..full])
    }
}

impl FineMatcher for CrossCorrelationAdapter {
    fn find_fine_match(
        &self,
        reference: &[i16],
        target: &[i16],
    ) -> Result<Option<isize>, DomainError> {
        if reference.is_empty() || target.is_empty() {
            return Ok(None);
        }

        WORKSPACE.with_borrow_mut(|workspace| {
            let corr = workspace.correlate(reference, target)?;
            let mut max_val = f32::MIN;
            let mut max_idx = 0;
            for (i, &val) in corr.iter().enumerate() {
                if val > max_val {
                    max_val = val;
                    max_idx = i;
                }
            }
            Ok(Some(max_idx as isize - (reference.len() as isize - 1)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pads_the_default_window_and_keeps_smooth_lengths() {
        assert_eq!(fft_len(220_500 + 110_250 - 1), 331_776);
        assert_eq!(fft_len(331_776), 331_776);
        assert_eq!(fft_len(1), 1);
    }

    #[test]
    fn full_correlation_matches_direct_sums_across_window_sizes() -> Result<(), DomainError> {
        let mut workspace = Workspace::default();
        let reference = [13, -2, 9, 5, 7, -7, 11, 1];
        let target = [0, 1, 3, -7, 5, 4, 0, 12, -5, 4, 7, 20, -1, 3, -13];
        for (n, m) in [(8, 15), (8, 14), (7, 15), (8, 4), (3, 9), (8, 15)] {
            let mut src = Vec::new();
            let mut dst = Vec::new();
            Workspace::preprocess(&reference[..n], &mut src);
            Workspace::preprocess(&target[..m], &mut dst);
            let corr = workspace.correlate(&reference[..n], &target[..m])?;
            assert_eq!(corr.len(), n + m - 1);
            for (i, &actual) in corr.iter().enumerate() {
                let lag = i as isize - (n as isize - 1);
                let expected: f32 = src
                    .iter()
                    .enumerate()
                    .filter_map(|(j, s)| dst.get((lag + j as isize) as usize).map(|t| s * t))
                    .sum();
                assert!(
                    (actual - expected).abs() < 1e-4,
                    "{n}x{m}, lag {lag}: {actual} vs {expected}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn peak_lags_keep_their_sign_and_exclude_padding() -> Result<(), DomainError> {
        let matcher = CrossCorrelationAdapter::new();
        let short = [0, 0, 100, -100, 0, 0];
        let long = [0, 0, 0, 0, 0, 100, -100, 0, 0];
        assert_eq!(matcher.find_fine_match(&short, &long)?, Some(3));
        assert_eq!(matcher.find_fine_match(&long, &short)?, Some(-3));
        assert_eq!(matcher.find_fine_match(&short, &short)?, Some(0));
        assert_eq!(matcher.find_fine_match(&[0; 6], &[0; 8])?, Some(-5));
        assert_eq!(matcher.find_fine_match(&short, &[])?, None);
        assert_eq!(matcher.find_fine_match(&[], &long)?, None);
        Ok(())
    }
}

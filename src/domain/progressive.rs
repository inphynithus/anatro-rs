//! Prioritize candidate start times within the configured search bounds.

use super::matcher::SlidingWindowMatcher;
use super::pipeline::{SearchSpace, SegmentedFingerprints};
use anyhow::Result;
use std::borrow::Cow;

/// A categorical model for the third containing the start, conditional on a
/// match. A symmetric Dirichlet prior gives each third one pseudocount.
#[derive(Clone, Copy, Debug)]
pub(super) struct StartModel {
    counts: [usize; 3],
    bounds: [f64; 2],
}

impl StartModel {
    pub(super) fn new(bounds: [f64; 2]) -> Self {
        Self {
            counts: [1; 3],
            bounds,
        }
    }

    pub(super) fn observe(&mut self, position: f64) {
        let [lo, hi] = self.bounds;
        if position >= lo && position <= hi && hi > lo {
            let bin = (3.0 * (position - lo) / (hi - lo)) as usize;
            self.counts[bin.min(2)] += 1;
        }
    }

    fn windows(&self, duration: f64, sample: f64) -> Vec<[f64; 2]> {
        let [lo, hi] = self.bounds;
        let width = (hi - lo) / 3.0;
        // Preserve the fine matcher's context on either side, plus the
        // reference length to cover a start just before a boundary.
        let margin = 5.0 / duration;
        let tail = (sample + 5.0) / duration;
        if width <= margin + tail {
            return vec![self.bounds];
        }
        let mut order = [0, 1, 2];
        // The posterior predictive probabilities share the same denominator.
        order.sort_by_key(|&i| std::cmp::Reverse(self.counts[i]));
        order
            .into_iter()
            .map(|i| {
                let start = lo + width * i as f64;
                [(start - margin).max(lo), (start + width + tail).min(hi)]
            })
            .collect()
    }
}

pub(super) struct Candidate<'a> {
    pub segment: Cow<'a, SegmentedFingerprints>,
    pub index: usize,
    pub confident: bool,
}

/// Try each block once. Weak hits stay eligible but do not stop the search
/// or teach the model. On seek/decode errors retry the original full range.
pub(super) fn locate<'a>(
    space: SearchSpace,
    reference: &[u32],
    model: Option<(StartModel, f64)>,
    sample: f64,
    load: impl Fn(SearchSpace) -> Result<Cow<'a, SegmentedFingerprints>>,
) -> Result<Option<Candidate<'a>>> {
    let threshold = (reference.len() as u32 * 32) / 5;
    let matcher = SlidingWindowMatcher::new();
    let score = |segment: Cow<'a, SegmentedFingerprints>| {
        let (index, error) = matcher.best_match(reference, segment.fingerprint(), threshold)?;
        Some((
            error,
            Candidate {
                segment,
                index,
                confident: error <= threshold / 2,
            },
        ))
    };
    let full = || Ok(score(load(space)?).map(|(_, hit)| hit));
    let Some((model, duration)) = model else {
        return full();
    };
    let windows = model.windows(duration, sample);
    if windows.len() == 1 {
        return full();
    }
    let mut best = None;
    let mut min_error = u32::MAX;
    for bounds in windows {
        let part = match space {
            SearchSpace::Intro(_) => SearchSpace::Intro(bounds),
            SearchSpace::Outro(_) => SearchSpace::Outro(bounds),
        };
        log::debug!("Progressive search {part:?}");
        let segment = match load(part) {
            Ok(segment) => segment,
            Err(e) => {
                log::debug!("Block unavailable ({e}), retrying full range");
                return full();
            }
        };
        if let Some((error, hit)) = score(segment) {
            if hit.confident {
                return Ok(Some(hit));
            }
            if error < min_error {
                min_error = error;
                best = Some(hit);
            }
        }
    }
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::audio::AudioBuffer;
    use std::cell::Cell;

    fn segment(space: SearchSpace, word: u32) -> Cow<'static, SegmentedFingerprints> {
        Cow::Owned(SegmentedFingerprints {
            path: "episode.mkv".into(),
            fingerprint: vec![word],
            space,
            offset_sec: 0.0,
            buffer: AudioBuffer::new(vec![], 11025, 1),
        })
    }

    #[test]
    fn learns_start_distribution_and_covers_boundaries() {
        let mut model = StartModel::new([0.75, 1.0]);
        model.observe(0.99);
        assert_eq!(model.counts, [1, 1, 2]);
        assert_eq!(model.windows(1440.0, 10.0)[0][1], 1.0);
        model.observe(0.79);
        model.observe(0.80);
        let windows = model.windows(1440.0, 10.0);
        assert_eq!(windows[0][0], 0.75);
        for sec in 1080..=1425 {
            assert!(windows.iter().any(|&[lo, hi]| {
                lo * 1440.0 <= sec as f64 && hi * 1440.0 >= (sec + 15) as f64
            }));
        }
        assert_eq!(model.windows(96.0, 10.0), vec![[0.75, 1.0]]);
    }

    #[test]
    fn stops_on_strong_hits_but_compares_weak_ones() -> Result<()> {
        let model = StartModel::new([0.0, 0.25]);
        for (errors, count, expected) in [
            ([1, 0, 0], 1, Some(1)),
            ([5, 2, 0], 2, Some(2)),
            ([12, 10, 1], 3, Some(1)),
            ([5, 4, 6], 3, Some(4)),
            ([12, 10, 8], 3, None),
        ] {
            let calls = Cell::new(0);
            let hit = locate(
                SearchSpace::Intro(model.bounds),
                &[0],
                Some((model, 1440.0)),
                10.0,
                |space| {
                    let error = errors[calls.get()];
                    calls.set(calls.get() + 1);
                    Ok(segment(space, (1 << error) - 1))
                },
            )?;
            assert_eq!(calls.get(), count);
            assert_eq!(
                hit.map(|h| h.segment.fingerprint()[0].count_ones()),
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn failed_seek_retries_original_bounds() -> Result<()> {
        let model = StartModel::new([0.75, 1.0]);
        let full = SearchSpace::Outro(model.bounds);
        let hit = locate(full, &[0], Some((model, 1440.0)), 10.0, |space| {
            anyhow::ensure!(space == full, "failed seek");
            Ok(segment(space, 0))
        })?;
        assert!(hit.is_some());
        Ok(())
    }
}

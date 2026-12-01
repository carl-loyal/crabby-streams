use std::cmp::Reverse;
use std::time::Duration;

use crate::subtitle::{Cue, Script};

const BIN_MICROS: i64 = 10_000;
const RANGE_MICROS: i64 = 10_000_000;
const WINDOW_BINS: usize = 2;
const SEPARATE_BINS: usize = 10;
const MIN_MATCHES: u64 = 20;
const MIN_MATCH_SHARE_DIVISOR: u64 = 10;
const MIN_SIGMAS_SQUARED: u64 = 64;
const MIN_PEAK_RATIO: u64 = 2;
const MIN_SHIFT_MICROS: i64 = 50_000;
const SPEEDS: [(i64, i64); 7] = [
    (1, 1),
    (1001, 1000),
    (1000, 1001),
    (25, 24),
    (24, 25),
    (25_025, 24_000),
    (24_000, 25_025),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alignment {
    pub numerator: i64,
    pub denominator: i64,
    pub offset: i64,
}

impl Alignment {
    pub const fn shift(offset: i64) -> Self {
        Self {
            numerator: 1,
            denominator: 1,
            offset,
        }
    }

    pub const fn changes_speed(&self) -> bool {
        self.numerator != self.denominator
    }

    fn apply(&self, micros: i64) -> i64 {
        let scaled = i128::from(micros) * i128::from(self.numerator) / i128::from(self.denominator);
        i64::try_from(scaled)
            .unwrap_or(i64::MAX)
            .saturating_add(self.offset)
    }
}

fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

fn sorted(times: impl Iterator<Item = Duration>) -> Vec<i64> {
    let mut times: Vec<i64> = times.map(micros).collect();
    times.sort_unstable();
    times.dedup();
    times
}

fn differences(starts: &[i64], reference: &[i64], mut each: impl FnMut(i64)) {
    let mut low = 0;
    for &start in starts {
        while reference
            .get(low)
            .is_some_and(|&time| time < start.saturating_sub(RANGE_MICROS))
        {
            low += 1;
        }
        for &time in reference[low..]
            .iter()
            .take_while(|&&time| time <= start.saturating_add(RANGE_MICROS))
        {
            each(time - start);
        }
    }
}

fn bin(difference: i64) -> usize {
    usize::try_from((difference + RANGE_MICROS + BIN_MICROS / 2) / BIN_MICROS).unwrap_or(0)
}

fn windows(counts: &[u64]) -> Vec<u64> {
    (0..counts.len())
        .map(|center| {
            let low = center.saturating_sub(WINDOW_BINS);
            let high = (center + WINDOW_BINS + 1).min(counts.len());
            counts[low..high].iter().sum()
        })
        .collect()
}

fn median(mut values: Vec<i64>) -> Option<i64> {
    if values.is_empty() {
        return None;
    }
    let middle = values.len() / 2;
    Some(*values.select_nth_unstable(middle).1)
}

fn peak(starts: &[i64], reference: &[i64], events: u64) -> Option<(u64, i64)> {
    let mut counts = vec![0u64; bin(RANGE_MICROS) + 1];
    differences(starts, reference, |difference| {
        counts[bin(difference)] += 1;
    });
    let windows = windows(&counts);
    let (best, &peak) = windows
        .iter()
        .enumerate()
        .max_by_key(|&(index, window)| (window, Reverse(index)))?;
    let bins = u64::try_from(counts.len()).unwrap_or(u64::MAX);
    let width = u64::try_from(2 * WINDOW_BINS + 1).unwrap_or(1);
    let background = counts.iter().sum::<u64>() * width / bins;
    let excess = peak.saturating_sub(background);
    let second = windows
        .iter()
        .enumerate()
        .filter(|(index, _)| index.abs_diff(best) > SEPARATE_BINS)
        .map(|(_, window)| window.saturating_sub(background))
        .max()
        .unwrap_or(0);
    let strong = excess >= MIN_MATCHES
        && excess >= events / MIN_MATCH_SHARE_DIVISOR
        && excess * excess >= MIN_SIGMAS_SQUARED * background.max(1)
        && excess >= MIN_PEAK_RATIO * second;
    if !strong {
        return None;
    }
    let mut near = Vec::new();
    differences(starts, reference, |difference| {
        if bin(difference).abs_diff(best) <= WINDOW_BINS {
            near.push(difference);
        }
    });
    median(near).map(|offset| (excess, offset))
}

pub fn alignment(script: &Script, reference: &[Duration]) -> Option<Alignment> {
    let starts = sorted(script.cues.iter().map(|cue| cue.start));
    let reference = sorted(reference.iter().copied());
    let events = u64::try_from(starts.len()).unwrap_or(u64::MAX);
    if events < MIN_MATCHES || reference.len() < starts.len() / 2 {
        return None;
    }
    let fits: Vec<((u64, Reverse<usize>), Alignment)> = SPEEDS
        .iter()
        .enumerate()
        .filter_map(|(index, &(numerator, denominator))| {
            let speed = Alignment {
                numerator,
                denominator,
                offset: 0,
            };
            let scaled: Vec<i64> = starts.iter().map(|&start| speed.apply(start)).collect();
            let (excess, offset) = peak(&scaled, &reference, events)?;
            Some(((excess, Reverse(index)), Alignment { offset, ..speed }))
        })
        .collect();
    let plain = fits
        .iter()
        .find(|(_, fit)| !fit.changes_speed())
        .map_or(0, |((excess, _), _)| *excess);
    let span = starts
        .last()
        .zip(starts.first())
        .map_or(0, |(last, first)| last - first);
    let (_, best) = fits
        .into_iter()
        .filter(|((excess, _), fit)| {
            !fit.changes_speed()
                || (*excess > MIN_PEAK_RATIO * plain && drift(*fit, span) >= MIN_SHIFT_MICROS)
        })
        .max_by_key(|(rank, _)| *rank)?;
    (best.changes_speed() || best.offset.abs() >= MIN_SHIFT_MICROS).then_some(best)
}

fn drift(fit: Alignment, span: i64) -> i64 {
    (Alignment { offset: 0, ..fit }.apply(span) - span).abs()
}

fn moved(time: Duration, alignment: Alignment) -> Duration {
    Duration::from_micros(u64::try_from(alignment.apply(micros(time))).unwrap_or(0))
}

pub fn shifted(script: &Script, alignment: Alignment) -> Script {
    Script {
        header: script.header.clone(),
        cues: script
            .cues
            .iter()
            .map(|cue| Cue {
                start: moved(cue.start, alignment),
                end: moved(cue.end, alignment),
                event: cue.event.clone(),
            })
            .filter(|cue| cue.end > Duration::ZERO)
            .collect(),
    }
}

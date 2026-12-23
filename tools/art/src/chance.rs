//! Whether two sets of pieces differ by more than chance, asked of many measures at once.
//!
//! Were the two one set, any split of their pieces would be as likely as the one there is. So the
//! pieces are split again and again, and a measure differs if hardly any split has a measure, of all
//! that are asked, as far apart (Westfall and Young's single-step maximum, 1993). It holds for any
//! spread of the numbers and any sizes of the sets, and for measures that go together.

use crate::lineup::Chance;

/// How often two halves of one set may be told apart, over all the measures asked.
pub(crate) const WRONG: f32 = 0.05;

/// How many splits are looked at. Where there are fewer, each is, once.
const SPLITS: u64 = 1000;

/// For each of the numbers `apart` gives of a split, how often a split of the same sizes has any of them
/// as far apart by chance.
///
/// There are `count` pieces, the first `ours` of them one set. `apart` takes the places of the pieces in
/// that set, in order, and gives how far apart the two are in each measure, at least 0. `None` if so few
/// pieces can't tell a difference from chance.
pub(crate) fn odds(
    count: usize,
    ours: usize,
    apart: impl Fn(&[usize]) -> Vec<f32>,
) -> Option<Vec<f32>> {
    let splits = splits(count, ours);
    // A split into halves is as far apart as the same one the other way round.
    let alike = if ours * 2 == count { 2 } else { 1 };
    if ours == 0 || ours == count || (alike as f32) > WRONG * splits as f32 {
        return None;
    }
    let own = apart(&(0..ours).collect::<Vec<_>>());
    let mut far = vec![0u64; own.len()];
    let mut count_in = |split: &[usize]| {
        let most = apart(split).into_iter().fold(0.0, f32::max);
        for (far, own) in far.iter_mut().zip(&own) {
            // One split summed in another order comes out a little off.
            *far += u64::from(most >= own * (1.0 - 1e-5));
        }
    };
    let looked = match splits <= SPLITS {
        true => {
            each_split(count, ours, &mut count_in);
            splits
        }
        false => {
            // The same sets are told the same.
            let mut chance = Chance(count as u64 * 31 + ours as u64);
            let mut places: Vec<usize> = (0..count).collect();
            count_in(&places[..ours]);
            for _ in 1..SPLITS {
                for at in 0..ours {
                    let other = at + chance.below((count - at) as u64) as usize;
                    places.swap(at, other);
                }
                count_in(&places[..ours]);
            }
            SPLITS
        }
    };
    Some(far.iter().map(|&far| far as f32 / looked as f32).collect())
}

/// How many ways there are to take `ours` of `count` pieces, up to a few more than are looked at.
fn splits(count: usize, ours: usize) -> u64 {
    let mut splits = 1u64;
    for at in 0..ours.min(count - ours) as u64 {
        splits = splits * (count as u64 - at) / (at + 1);
        if splits > SPLITS {
            break;
        }
    }
    splits
}

/// Gives `take` every way to take `ours` of `count` places.
fn each_split(count: usize, ours: usize, take: &mut impl FnMut(&[usize])) {
    let mut split: Vec<usize> = (0..ours).collect();
    loop {
        take(&split);
        // The last place that can still move on, those after it right behind.
        let Some(at) = (0..ours).rev().find(|&at| split[at] < count - ours + at) else {
            return;
        };
        split[at] += 1;
        for next in at + 1..ours {
            split[next] = split[next - 1] + 1;
        }
    }
}

/// A measure's numbers for every piece, `None` for one that can't have it.
pub(crate) struct Numbers {
    values: Vec<Option<f32>>,
    count: usize,
    sum: f64,
    squares: f64,
    slack: f64,
}

impl Numbers {
    /// `values` and the spread too small to matter, `slack`, for sets whose pieces are all alike.
    pub(crate) fn new(values: Vec<Option<f32>>, slack: f32) -> Self {
        let held = || values.iter().flatten().map(|&value| f64::from(value));
        Self {
            count: held().count(),
            sum: held().sum(),
            squares: held().map(|value| value * value).sum(),
            slack: slack.into(),
            values,
        }
    }

    /// How far apart the means are of the pieces at `ours` and of the others, over what the spread inside
    /// the two makes of sets of their sizes.
    pub(crate) fn apart(&self, ours: &[usize]) -> f32 {
        let own = ours.iter().filter_map(|&at| self.values[at]);
        let (count, sum) = own.fold((0usize, 0.0), |(count, sum), value| {
            (count + 1, sum + f64::from(value))
        });
        if count == 0 || count == self.count {
            return 0.0;
        }
        let (ours, theirs) = (count as f64, (self.count - count) as f64);
        let rest = self.sum - sum;
        let inside = (self.squares - sum * sum / ours - rest * rest / theirs).max(0.0);
        let spread = (inside + 2.0 * self.slack * self.slack) / (ours + theirs);
        ((sum / ours - rest / theirs).abs() / (spread * (1.0 / ours + 1.0 / theirs)).sqrt()) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many of 14 measures tell `ours` from `theirs`, each piece's numbers made by `piece` from its
    /// set and chance: skewed, whole and mostly 0, as styles' are, and going together.
    fn told(chance: &mut Chance, ours: usize, theirs: usize, shift: f32) -> Option<usize> {
        let mut unit = || chance.below(1 << 24) as f32 / (1 << 24) as f32;
        let pieces: Vec<Vec<f32>> = (0..ours + theirs)
            .map(|at| {
                let shift = if at < ours { shift } else { 0.0 };
                let whole = unit() + unit() + unit();
                let number = |measure: usize| {
                    let own = 0.5 * whole + unit() + unit() + if measure < 4 { shift } else { 0.0 };
                    match measure % 4 {
                        0 => (own * 4.0).round(),
                        1 => libm::expf(own),
                        2 => (own - 2.0).max(0.0),
                        _ => own,
                    }
                };
                (0..14).map(number).collect()
            })
            .collect();
        let numbers: Vec<Numbers> = (0..14)
            .map(|measure| {
                let values = pieces.iter().map(|piece| Some(piece[measure]));
                Numbers::new(values.collect(), 0.05)
            })
            .collect();
        let odds = odds(ours + theirs, ours, |ours| {
            numbers.iter().map(|its| its.apart(ours)).collect()
        });
        Some(odds?.into_iter().filter(|&odds| odds <= WRONG).count())
    }

    /// Of random halves of one set, at most about 1 in 20 is told apart by any measure, whatever their
    /// sizes, and sets that differ are.
    #[test]
    fn one_set_is_hardly_ever_two() {
        const RUNS: usize = 200;
        let mut chance = Chance(7);
        for (ours, theirs) in [(20, 20), (5, 20), (1, 20), (4, 4)] {
            let runs = (0..RUNS).map(|_| told(&mut chance, ours, theirs, 0.0).expect("enough"));
            let wrong = runs.filter(|&told| told > 0).count();
            // 10 of 200 are due, and past 20 is a chance of 1 in 500.
            assert!(wrong <= 20, "{ours} of {theirs}: {wrong} of {RUNS}");
        }
        let runs = (0..40).map(|_| told(&mut chance, 20, 20, 1.2).expect("enough"));
        let right = runs.filter(|&told| (1..=4).contains(&told)).count();
        assert!(right >= 36, "{right} of 40");
        assert_eq!(told(&mut chance, 3, 3, 9.0), None);
        assert_eq!(told(&mut chance, 1, 18, 9.0), None);
        assert!(told(&mut chance, 1, 19, 9.0) > Some(0));
    }

    #[test]
    fn every_split_is_looked_at_once() {
        let mut found = Vec::new();
        each_split(5, 2, &mut |split| found.push(split.to_vec()));
        assert_eq!((found.len() as u64, splits(5, 2)), (10, 10));
        found.sort();
        found.dedup();
        assert_eq!(found.len(), 10);
        assert!(splits(40, 20) > SPLITS);
    }
}

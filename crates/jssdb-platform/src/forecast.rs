//! Forecasts of one series of numbers: the same month a year ago, and three methods that count only
//! if they beat that on months that are known already.
//!
//! Only `+ - * /` and square roots, which every processor rounds alike, so that the same numbers give
//! the same forecast everywhere. Logarithms and powers would differ between systems.
//!
//! Measured with 3,000 monthly series of the M4 competition, a year ahead: with five years of history
//! the mean error is 12 % of the values, and 15 % for the values of last year.

use std::cmp::Ordering;

/// Older values say little about the next year.
const MOST: usize = 120;
/// With fewer compared values a method may win by chance.
const LEAST_TESTED: usize = 6;
/// From how many places in the last year the test looks ahead.
const STARTS: usize = 4;
/// So wide that 80 of 100 values lie within, measured with the series named above.
const WIDTH: f64 = 1.77;
/// How many times the usual deviation makes an outlier. It finds three of four values that were
/// doubled or more than halved in the series named above, and marks at most 7 of 1,000 others.
const OUTLIER: f64 = 4.0;
/// Smaller deviations from what is usual are never outliers.
const LEAST_DEVIATION: f64 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// The value of a year ago.
    LastYear,
    /// The same, moved by half of what has changed since the year before.
    Change,
    /// The present level, by exponential smoothing.
    Level { seasonal: bool },
    /// The same with half of the trend: the Theta method.
    Trend { seasonal: bool },
}

/// How far a method was from known values, beside the values of a year ago at the same places.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Test {
    /// Sums without signs: of the errors, of those of last year, and of the known values.
    pub error: f64,
    pub last_year: f64,
    pub size: f64,
    pub count: usize,
    /// How far ahead the furthest of them was.
    pub ahead: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Forecast {
    pub method: Method,
    /// Missing if the series is too short.
    pub test: Option<Test>,
    pub values: Vec<f64>,
    /// How far above and below 80 of 100 values lie. Only after a test.
    pub spread: Option<Vec<f64>>,
}

/// The next `ahead` values. `cycle` is how many values make a year. `None` with fewer than three, or
/// if there has been nothing but zeros for a year.
pub fn forecast(y: &[f64], cycle: usize, ahead: usize) -> Option<Forecast> {
    let y = &y[y.len().saturating_sub(MOST)..];
    if y.len() < 3 || y.iter().rev().take(cycle).all(|v| *v == 0.0) {
        return None;
    }
    let (mut tests, mut errors) = ([Test::default(); 4], [const { Vec::new() }; 4]);
    for start in 0..STARTS {
        let back = cycle - start * cycle / STARTS;
        let Some(before) = y.len().checked_sub(back).filter(|n| *n >= cycle) else { continue };
        let real = &y[before..];
        let base = last_year(&y[..before], cycle, back);
        for (i, found) in candidates(&y[..before], cycle, back).into_iter().enumerate() {
            let Some((_, values)) = found else { continue };
            for (at, (v, real)) in values.iter().zip(real).enumerate() {
                let t = &mut tests[i];
                t.error += (v - real).abs();
                t.last_year += (base[at] - real).abs();
                t.size += real.abs();
                t.count += 1;
                t.ahead = t.ahead.max(at + 1);
                errors[i].push((v - real) / growth(at));
            }
        }
    }
    // The least error in proportion to that of last year, which the first one is itself.
    let mut best = 0;
    for i in 1..tests.len() {
        let (t, b) = (&tests[i], &tests[best]);
        if t.count >= LEAST_TESTED && t.error < t.last_year && t.error * b.last_year < b.error * t.last_year {
            best = i;
        }
    }
    let mut all = candidates(y, cycle, ahead);
    if y.len() < cycle {
        // Nobody knows its year yet.
        best = 2;
    }
    let (method, mut values) = all[best].take()?;
    if matches!(method, Method::LastYear | Method::Change) {
        // A large order of last year is no reason to expect one again. With the series named above
        // this makes the error a fifth smaller where it matters.
        for o in outliers(y, cycle) {
            let Some(from) = (o.at + cycle).checked_sub(y.len()) else { continue };
            let factor = if y[o.at] == 0.0 { None } else { Some(o.usual / y[o.at]) };
            values.iter_mut().skip(from).step_by(cycle).for_each(|v| *v = factor.map_or(o.usual, |f| *v * f));
        }
    }
    if y.iter().all(|v| *v >= 0.0) {
        values.iter_mut().for_each(|v| *v = v.max(0.0));
    }
    let test = Some(tests[best]).filter(|t| t.count >= LEAST_TESTED);
    let spread = test.map(|t| {
        #[allow(clippy::cast_precision_loss, reason = "there are at most 48")]
        let usual = (errors[best].iter().map(|e| e * e).sum::<f64>() / t.count as f64).sqrt();
        (0..ahead).map(|at| WIDTH * usual * growth(at)).collect()
    });
    Some(Forecast { method, test, values, spread })
}

/// How much less certain a value is, the more others come before it.
#[allow(clippy::cast_precision_loss, reason = "small")]
fn growth(at: usize) -> f64 {
    (at as f64 + 4.0).sqrt()
}

type Found = Option<(Method, Vec<f64>)>;

/// What each method says, with those of last year first.
fn candidates(y: &[f64], cycle: usize, ahead: usize) -> [Found; 4] {
    let has_year = y.len() >= cycle;
    let season = Season::of(y, cycle);
    let seasonal = season.is_some();
    let season = season.unwrap_or(Season { parts: vec![0.0; cycle], ratio: false });
    let plain = season.without(y);
    let (level, share) = level(&plain);
    let (mut flat, mut trend) = (vec![level; ahead], with_trend(&plain, level, share, ahead));
    season.add(y.len(), &mut flat);
    season.add(y.len(), &mut trend);
    [
        has_year.then(|| (Method::LastYear, last_year(y, cycle, ahead))),
        changed(y, cycle, ahead).map(|v| (Method::Change, v)),
        Some((Method::Level { seasonal }, flat)),
        Some((Method::Trend { seasonal }, trend)),
    ]
}

fn last_year(y: &[f64], cycle: usize, ahead: usize) -> Vec<f64> {
    (0..ahead).map(|i| y[y.len() - cycle + i % cycle]).collect()
}

#[allow(clippy::cast_precision_loss, reason = "small")]
fn changed(y: &[f64], cycle: usize, ahead: usize) -> Option<Vec<f64>> {
    let n = y.len();
    let known = n.checked_sub(cycle)?.min(cycle);
    if known < cycle.div_ceil(4) {
        return None;
    }
    let (now, before) = (y[n - known..].iter().sum::<f64>(), y[n - known - cycle..n - cycle].iter().sum::<f64>());
    let mut out = last_year(y, cycle, ahead);
    if now > 0.0 && before > 0.0 {
        let factor = 1.0 + ((now / before).clamp(1.0 / 3.0, 3.0) - 1.0) / 2.0;
        let mut all = factor;
        for (i, v) in out.iter_mut().enumerate() {
            if i > 0 && i % cycle == 0 {
                all *= 1.0 + (factor - 1.0) / 2.0;
            }
            *v *= all;
        }
    } else {
        let step = (now - before) / known as f64 / 2.0;
        out.iter_mut().enumerate().for_each(|(i, v)| *v += step * (1.0 + (i / cycle) as f64 / 2.0));
    }
    Some(out)
}

/// What belongs to the time of the year.
struct Season {
    parts: Vec<f64>,
    /// Whether these are factors. Otherwise they are added.
    ratio: bool,
}

impl Season {
    /// `None` if the values do not follow the year, or if there are less than two.
    #[allow(clippy::cast_precision_loss, reason = "small")]
    fn of(y: &[f64], cycle: usize) -> Option<Season> {
        let (n, half) = (y.len(), cycle / 2);
        if n < 2 * cycle {
            return None;
        }
        let mean = y.iter().sum::<f64>() / n as f64;
        let size: f64 = y.iter().map(|v| (v - mean) * (v - mean)).sum();
        if size == 0.0 {
            return None;
        }
        // How much values are like those some steps before.
        let like = |steps: usize| (steps..n).map(|i| (y[i] - mean) * (y[i - steps] - mean)).sum::<f64>() / size;
        let others: f64 = (1..cycle).map(like).map(|l| l * l).sum();
        if like(cycle) <= 1.645 * ((1.0 + 2.0 * others) / n as f64).sqrt() {
            return None;
        }
        let ratio = y.iter().all(|v| *v > 0.0);
        let mut found = vec![Vec::new(); cycle];
        for i in half..n - half {
            // The mean of a whole year around it, whose two ends are the same month.
            let inner: f64 = y[i + 1 - half..i + half].iter().sum();
            let mean = (inner + (y[i - half] + y[i + half]) / 2.0) / cycle as f64;
            found[i % cycle].push(if ratio { y[i] / mean } else { y[i] - mean });
        }
        let mut parts: Vec<f64> = found.into_iter().map(|mut v| {
            v.sort_by(f64::total_cmp);
            let kept = if v.len() > 4 { &v[1..v.len() - 1] } else { &v[..] };
            kept.iter().sum::<f64>() / kept.len() as f64
        }).collect();
        let mean = parts.iter().sum::<f64>() / cycle as f64;
        parts.iter_mut().for_each(|p| if ratio { *p /= mean } else { *p -= mean });
        Some(Season { parts, ratio })
    }

    fn without(&self, y: &[f64]) -> Vec<f64> {
        let part = |i: usize| self.parts[i % self.parts.len()];
        y.iter().enumerate().map(|(i, v)| if self.ratio { v / part(i).max(0.01) } else { v - part(i) }).collect()
    }

    /// Give it back to values that follow `n` others.
    fn add(&self, n: usize, values: &mut [f64]) {
        for (i, v) in values.iter_mut().enumerate() {
            let part = self.parts[(n + i) % self.parts.len()];
            if self.ratio { *v *= part } else { *v += part }
        }
    }
}

/// The level at the end, and how much each value counts for it, chosen so that each value was
/// foreseen best by those before it.
#[allow(clippy::cast_precision_loss, reason = "small")]
fn level(y: &[f64]) -> (f64, f64) {
    let first = y.len().min(4);
    let first = y[..first].iter().sum::<f64>() / first as f64;
    let mut best = (f64::INFINITY, first, 0.5);
    for step in 1..=19 {
        let share = f64::from(step) * 0.05;
        let (mut level, mut wrong) = (first, 0.0);
        for v in y {
            let miss = v - level;
            wrong += miss * miss;
            level += share * miss;
        }
        if wrong < best.0 {
            best = (wrong, level, share);
        }
    }
    (best.1, best.2)
}

#[allow(clippy::cast_precision_loss, reason = "small")]
fn with_trend(y: &[f64], level: f64, share: f64, ahead: usize) -> Vec<f64> {
    let middle = (y.len() as f64 - 1.0) / 2.0;
    let mean = y.iter().sum::<f64>() / y.len() as f64;
    let (mut with, mut all) = (0.0, 0.0);
    for (i, v) in y.iter().enumerate() {
        let d = i as f64 - middle;
        with += d * (v - mean);
        all += d * d;
    }
    let half = with / all / 2.0;
    // The level lags behind a trend by as much as this.
    let left = y.iter().fold(1.0, |left, _| left * (1.0 - share));
    let lag = (1.0 - left) / share;
    (0..ahead).map(|i| level + half * (i as f64 + lag)).collect()
}

/// A value that is far from what the same month is in other years, compared with the year around each.
/// If there is only one other year, either of the two could be the odd one, so the value must stand
/// out from its surroundings, too.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outlier {
    pub at: usize,
    pub usual: f64,
}

/// None in the first year, in which nobody knows yet what belongs to the time of the year.
pub fn outliers(y: &[f64], cycle: usize) -> Vec<Outlier> {
    let skipped = y.len().saturating_sub(MOST);
    let y = &y[skipped..];
    let n = y.len();
    if n <= cycle {
        return Vec::new();
    }
    // A year around each value, or the first or last one.
    let start = |i: usize| i.saturating_sub(cycle / 2).min(n - cycle - 1);
    let around = |i: usize, from: usize| median((from..=from + cycle).filter(|j| *j != i).map(|j| y[j]).collect());
    let levels: Vec<f64> = (0..n).map(|i| around(i, start(i))).collect();
    let ratio = levels.iter().all(|l| *l > 0.0);
    let compared = |v: f64, level: f64| if ratio { v / level - 1.0 } else { v - level };
    let off: Vec<f64> = y.iter().zip(&levels).map(|(v, l)| compared(*v, *l)).collect();
    let usual = |i: usize| {
        // Most of the last year lies before its end. In a growing series that makes its level too low, and
        // other years are only like it if they are seen in the same way.
        let seen = |j: usize| {
            let from = (j + start(i)).checked_sub(i).filter(|from| from + cycle < n && *from != start(j));
            from.map_or(off[j], |from| compared(y[j], around(j, from)))
        };
        let others: Vec<f64> = (i % cycle..n).step_by(cycle).filter(|j| *j != i).map(seen).collect();
        (!others.is_empty()).then(|| (others.len() > 1, median(others)))
    };
    let usual: Vec<Option<(bool, f64)>> = (0..n).map(usual).collect();
    // In proportion to what is usual, because a high month also varies more.
    let beyond = |(o, u): (&f64, &Option<(bool, f64)>)| {
        let u = u.map_or(0.0, |u| u.1);
        if ratio { (o - u) / (1.0 + u).max(0.1) } else { o - u }
    };
    let beyond: Vec<f64> = off.iter().zip(&usual).map(beyond).collect();
    let limit = |all: &[f64]| {
        let wide = 1.4826 * median(all.iter().map(|v| v.abs()).collect());
        OUTLIER * if ratio { wide.max(LEAST_DEVIATION) } else { wide }
    };
    let (off_limit, beyond_limit) = (limit(&off), limit(&beyond));
    let far = |i: usize| {
        let (sure, usual) = usual[i]?;
        let stands_out = off[i] * beyond[i] > 0.0 && off[i].abs() > off_limit;
        (beyond[i].abs() > beyond_limit && (sure || stands_out))
            .then(|| Outlier { at: skipped + i, usual: if ratio { levels[i] * (1.0 + usual) } else { levels[i] + usual } })
    };
    (0..n).filter_map(far).collect()
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    let n = v.len();
    match n {
        0 => 0.0,
        _ if n % 2 == 1 => v[n / 2],
        _ => f64::midpoint(v[n / 2 - 1], v[n / 2]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const YEAR: [f64; 12] = [80.0, 70.0, 90.0, 100.0, 110.0, 120.0, 100.0, 90.0, 110.0, 120.0, 140.0, 190.0];

    /// Years that follow `YEAR`, each larger by `growth`, with some noise.
    fn years(count: usize, growth: f64) -> Vec<f64> {
        let mut seed = 11u64;
        let mut level = 1.0;
        (0..count * 12).map(|i| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            if i > 0 && i % 12 == 0 {
                level *= growth;
            }
            let noise = f64::from((seed >> 33) as u32 % 100) / 1000.0 - 0.05;
            YEAR[i % 12] * level * (1.0 + noise)
        }).collect()
    }

    #[test]
    fn a_growing_year_is_foreseen_better_than_by_last_year() {
        let all = years(5, 1.1);
        let f = forecast(&all[..48], 12, 12).unwrap();
        assert!(f.method != Method::LastYear, "{f:?}");
        let t = f.test.unwrap();
        assert!(t.error < t.last_year * 0.7, "{t:?}");
        let wrong = |values: &[f64]| values.iter().zip(&all[48..]).map(|(a, b)| (a - b).abs()).sum::<f64>();
        assert!(wrong(&f.values) < wrong(&all[36..48]) * 0.7);
        let inside = f.values.iter().zip(f.spread.as_ref().unwrap()).zip(&all[48..]).filter(|((v, s), real)| (*v - *real).abs() <= **s).count();
        assert!(inside >= 8, "{inside}");
    }

    #[test]
    fn what_repeats_exactly_stays_last_year() {
        let all: Vec<f64> = (0..36).map(|i| YEAR[i % 12] + f64::from(i as u8 % 12 % 5)).collect();
        let f = forecast(&all, 12, 14).unwrap();
        assert_eq!((f.method, &f.values[..12], f.values[12]), (Method::LastYear, &all[24..], all[24]));
        assert_eq!(f.spread.unwrap(), [0.0; 14]);
    }

    #[test]
    fn an_outlier_of_last_year_is_not_repeated() {
        let mut all: Vec<f64> = (0..36).map(|i| YEAR[i % 12] + f64::from(i as u8 % 12 % 5)).collect();
        all[28] *= 5.0;
        let f = forecast(&all, 12, 24).unwrap();
        assert_eq!(f.method, Method::LastYear);
        for at in [4, 16] {
            assert!((f.values[at] - all[4]).abs() < all[4] * 0.1, "{f:?}");
        }
    }

    #[test]
    fn short_and_ended_series() {
        assert_eq!(forecast(&[1.0, 2.0], 12, 3), None);
        let mut ended = years(2, 1.0);
        ended.extend([0.0; 12]);
        assert_eq!(forecast(&ended, 12, 3), None);
        let young = forecast(&[10.0, 12.0, 11.0, 10.0], 12, 2).unwrap();
        assert_eq!((young.method, young.test, young.spread), (Method::Level { seasonal: false }, None, None));
        assert!((10.0..12.0).contains(&young.values[1]));
        // A year and a bit cannot be tested.
        let f = forecast(&years(2, 1.1)[..14], 12, 2).unwrap();
        assert_eq!((f.method, f.test), (Method::LastYear, None));
    }

    #[test]
    fn nothing_falls_below_zero_that_never_was() {
        let down: Vec<f64> = (0..36).map(|i| f64::from(36 - i)).collect();
        assert!(forecast(&down, 12, 36).unwrap().values.iter().all(|v| *v >= 0.0));
        let costs: Vec<f64> = years(4, 1.1).iter().map(|v| -v).collect();
        assert!(forecast(&costs, 12, 12).unwrap().values.iter().all(|v| *v < 0.0));
    }

    #[test]
    fn outliers_are_neither_december_nor_growth() {
        let mut all = years(4, 1.15);
        assert_eq!(outliers(&all, 12), []);
        all[40] *= 2.0;
        all[47] *= 0.3;
        let found = outliers(&all, 12);
        assert_eq!(found.iter().map(|o| o.at).collect::<Vec<_>>(), [40, 47]);
        assert!((found[0].usual - all[40] / 2.0).abs() < all[40] * 0.1, "{found:?}");
        assert_eq!(outliers(&all[..12], 12), []);
        // Longer than what is looked at.
        let mut long = years(12, 1.0);
        long[140] *= 3.0;
        assert_eq!(outliers(&long, 12)[0].at, 140);
    }

    #[test]
    fn quarters_have_years_of_four() {
        let all: Vec<f64> = (0..20).map(|i| [100.0, 120.0, 90.0, 200.0][i % 4] * (1.0 + 0.02 * f64::from(i as u8))).collect();
        let f = forecast(&all, 4, 4).unwrap();
        assert!(f.method != Method::LastYear && f.values[3] > all[19], "{f:?}");
    }
}

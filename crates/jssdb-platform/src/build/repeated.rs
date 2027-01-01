//! Finds deliveries whose rows came before. Whoever exports a list anew each time and adds it up counts
//! everything twice, and no single row looks wrong.

use super::*;

/// A new delivery is compared with so many before it, and with so many rows of each.
const BEFORE: usize = 4;
const SAMPLE: usize = 4096;
/// The rows of a sample come from so many places, because the oldest or newest ones may be missing in the next file.
const PLACES: usize = 8;
/// Fewer equal rows can be chance.
const ENOUGH: usize = 3;

/// Rows of an earlier delivery.
struct Sample {
    number: i64,
    /// Without the columns that say from which delivery they are. Each once.
    rows: Vec<Vec<Value>>,
    /// How many there were to choose from.
    of: usize,
}

fn text(row: &[Value]) -> String {
    format!("{row:?}")
}

fn sample(t: &Stored, rows: &Range<usize>, number: i64, own: usize) -> Result<Sample, String> {
    let places: Vec<Range<usize>> = if rows.len() <= SAMPLE {
        vec![rows.clone()]
    } else {
        let start = |i: usize| rows.start + (rows.len() - SAMPLE / PLACES) / (PLACES - 1) * i;
        (0..PLACES).map(|i| start(i)..start(i) + SAMPLE / PLACES).collect()
    };
    let mut seen = HashSet::new();
    let all = rows_at(t, &places)?.into_iter().map(|mut r| r.split_off(own));
    Ok(Sample { number, rows: all.filter(|r| seen.insert(text(r))).collect(), of: rows.len() })
}

/// The table that adds up what this one gets, if there is one.
pub fn adds_up<'a>(p: &'a Project, name: &str) -> Option<&'a str> {
    let order = p.order().ok()?;
    let adds = |t: &Table, reads: &[String]| match t.kind {
        Kind::Raw => false,
        Kind::Movements => true,
        // With more tables all deliveries are read at once, and a sum in the query contains them all.
        Kind::State => t.fields.iter().any(|f| f.update == Update::Add) || reads.len() > 1 && crate::extend::recipes(&t.sql.1).into_iter().flatten().any(|(_, how)| {
            let how = how.to_uppercase();
            how.contains("SUM") || how.contains("COUNT")
        }),
    };
    order.iter().find(|(n, reads)| reads.iter().any(|r| r == name) && adds(&p.tables[*n], reads)).and_then(|(n, _)| p.tables.get_key_value(*n)).map(|t| t.0.as_str())
}

/// Whether so many of `all` rows are no chance, where each of them occurs `times` in the new delivery.
fn is_again(found: usize, all: usize, times: f64) -> bool {
    if found < ENOUGH || found * 2 < all {
        return false;
    }
    // If rows are equal by chance, then those that occur at all occur more than once, too. This solves
    // rate / (1 - e^-rate) = times for how often each of all possible rows occurs.
    let mut rate: f64 = 0.0;
    for _ in 0..50 {
        rate = times * (1.0 - f64::exp(-rate.max(1e-9)));
    }
    let chance = 1.0 - f64::exp(-rate);
    chance < 0.7 && (found as f64 / all as f64 - chance) / (1.0 - chance) >= 0.5
}

/// What to say about each delivery in `added` that repeats an earlier one, there or in `old`.
pub fn warnings(p: &Project, name: &str, t: &Table, old: Option<&Stored>, added: &Stored, room: Room) -> Result<Vec<String>, String> {
    let Some(target) = adds_up(p, name) else { return Ok(Vec::new()) };
    let own = added.columns().len() - t.fields.len();
    let before = old.map(deliveries).transpose()?.unwrap_or_default();
    let new = deliveries(added)?;
    if before.len() + new.len() < 2 {
        return Ok(Vec::new());
    }
    let mut samples = Vec::new();
    if let Some(old) = old {
        for (rows, number, _) in &before[before.len().saturating_sub(BEFORE)..] {
            samples.push(sample(old, rows, *number, own)?);
        }
    }
    let mut found: Vec<(i64, String)> = Vec::new();
    for (rows, number, _) in &new {
        if let Some(what) = again(added, rows, own, &samples, room)? {
            found.push((*number, what));
        }
        samples.push(sample(added, rows, *number, own)?);
        if samples.len() > BEFORE {
            samples.remove(0);
        }
    }
    let Some((number, what)) = found.last() else { return Ok(Vec::new()) };
    let more = if found.len() > 1 { format!(" Das gilt für {} Lieferungen.", found.len()) } else { String::new() };
    Ok(vec![format!(
        "Lieferung {number} {what}, und '{target}' zählt sie doppelt.{more} Enthält jede Datei wieder alles, dann ergänze tabellen/{name}.yaml um \
         'lieferung: vollstaendig'. Überschneiden sich die Dateien nur, braucht '{target}' 'art: bestand' mit einem 'schluessel', der jede \
         Zeile nennt, und kein 'addieren'")])
}

/// Places to be read at once: many with one row each, or few with many.
fn together(places: impl Iterator<Item = Range<usize>>) -> impl Iterator<Item = Vec<Range<usize>>> {
    let mut places = places.peekable();
    std::iter::from_fn(move || {
        let (mut some, mut rows) = (Vec::new(), 0);
        while let Some(p) = places.next_if(|p| some.is_empty() || some.len() < 1 << 12 && rows + p.len() <= 1 << 16) {
            rows += p.len();
            some.push(p);
        }
        (!some.is_empty()).then_some(some)
    })
}

fn again(t: &Stored, rows: &Range<usize>, own: usize, samples: &[Sample], room: Room) -> Result<Option<String>, String> {
    // Only rows with a known value in the column that says most are looked at as a whole.
    let exact = |c: &usize| !matches!(t.schema().fields[*c].ty, DataType::Float64);
    let values = |c: usize| samples.iter().flat_map(|s| &s.rows).map(|r| part(&r[c - own])).collect::<HashSet<_>>();
    let Some((column, wanted)) = (own..t.columns().len()).filter(exact).map(|c| (c, values(c))).max_by_key(|c| c.1.len()) else { return Ok(None) };
    let mut times: HashMap<String, usize> = samples.iter().flat_map(|s| &s.rows).map(|r| (text(r), 0)).collect();
    let wanted = wanted.into_iter().map(|v| vec![v]).collect();
    let one = only(t, rows.clone(), room).map_err(storage)?;
    let places = follow::rows_with(&one, &[column], &wanted).map_err(storage)?;
    let places = places.into_iter().flat_map(|r| pieces(r.len()).map(move |p| r.start + p.start..r.start + p.end));
    for places in together(places) {
        for row in rows_at(&one, &places)? {
            if let Some(n) = times.get_mut(&text(&row[own..])) {
                *n += 1;
            }
        }
    }
    // The latest one first.
    for s in samples.iter().rev() {
        let counts: Vec<usize> = s.rows.iter().map(|r| times[&text(r)]).filter(|n| *n > 0).collect();
        let mean = counts.iter().sum::<usize>() as f64 / counts.len().max(1) as f64;
        if is_again(counts.len(), s.rows.len(), mean) {
            let share = counts.len() * 100 / s.rows.len();
            return Ok(Some(match s.of <= SAMPLE && s.rows.len() == s.of {
                true => format!("enthält {} der {} Zeilen von Lieferung {} noch einmal", counts.len(), s.of, s.number),
                false => format!("enthält etwa {share} % der Zeilen von Lieferung {} noch einmal", s.number),
            }));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_read_some_at_a_time() {
        const MANY: usize = 1 << 16;
        let sizes = |places: Vec<Range<usize>>| together(places.into_iter()).map(|p| (p.len(), p.iter().map(Range::len).sum())).collect::<Vec<_>>();
        assert_eq!(sizes(pieces(3 * MANY + 5).collect()), [(1, MANY), (1, MANY), (1, MANY), (1, 5)]);
        assert_eq!(sizes((0..5000).map(|r| 2 * r..2 * r + 1).collect()), [(4096, 4096), (904, 904)]);
        assert_eq!(sizes(Vec::new()), []);
    }

    #[test]
    fn chance_is_no_repetition() {
        assert!(is_again(310, 310, 1.0));
        // A window that moves on, and rows that occur in pairs.
        assert!(is_again(60, 90, 1.0));
        assert!(is_again(300, 300, 1.5));
        assert!(!is_again(2, 2, 1.0));
        assert!(!is_again(100, 310, 1.0));
        // 100 draws from 100, 200 and 1000 possible rows.
        for (possible, all) in [(100.0, 63), (200.0, 79), (1000.0, 95)] {
            let rate: f64 = 100.0 / possible;
            let chance = 1.0 - f64::exp(-rate);
            assert!(!is_again((chance * f64::from(all)) as usize, all as usize, rate / chance), "{possible}");
        }
        // All that is possible occurs again and again.
        assert!(!is_again(20, 20, 15.0));
    }
}

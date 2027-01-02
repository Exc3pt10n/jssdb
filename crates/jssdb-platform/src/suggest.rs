//! Proposes a model for a file that nobody has described yet. A proposal is a guess from the
//! values of one file, so what cannot be known from them is asked.

use crate::changes;
use crate::connect::{Described, Texts};
use crate::csv::{self, DateFormat, EITHER, Format, Note, Record, decode, plain_number, records, value};
use crate::database::ident;
use crate::extend;
use crate::meaning::{Fresh, alike, are_values_of, comparable, matches};
use crate::model::{Course, Kind, NOT_KNOWN, Project, Table, Type, Update, is_name};
use crate::relations;
use crate::sap;
use crate::stream::{self, Message};
use crate::sheets;
use crate::source::{Look, Kind as FileKind, Part, SHEET, fits, kind as file_kind};
use crate::untidy::{self, Found as Sum, Odd, Said, Sums, Verdict};
use crate::yaml::quote;
use jssdb_types::{Meaning, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write;

/// Files to add to a project, and what a person should confirm.
#[derive(Clone, Debug, Default)]
pub struct Suggestion {
    /// Path within the project and content.
    pub files: Vec<(String, String)>,
    /// Files of the project that get more lines.
    pub changes: Vec<Addition>,
    pub questions: Vec<String>,
    /// A planning that is possible. Only whoever asks for it gets it.
    pub planning: Option<(String, String)>,
    /// What to propose if the project does not work with the changes.
    pub otherwise: Option<Box<Suggestion>>,
}

/// A file of the project before and after it was extended.
#[derive(Clone, Debug)]
pub struct Addition {
    pub file: String,
    pub old: String,
    pub new: String,
}

pub(crate) struct Column {
    pub(crate) heading: String,
    /// What it is called in reports.
    label: String,
    /// In `Rohdaten`.
    pub(crate) raw: String,
    /// In the table: the same, unless the project uses that name for something else.
    pub(crate) name: String,
    pub(crate) ty: Type,
    /// A month in text such as 02.2027, a date in `Rohdaten` and a number such as 202702 in the table.
    pub(crate) month: bool,
    /// A `Merkmal`, not a `Kennzahl`.
    pub(crate) is_trait: bool,
    pub(crate) nulls: bool,
    distinct: usize,
    /// A number for each row, equal for equal values.
    codes: Vec<u32>,
    /// The day in each row, if it is a date.
    pub(crate) days: Vec<i64>,
    /// How its names become the `Merkmal` called `name`.
    through: Option<Through>,
}

/// A table with `Stammdaten` that knows the key for a name.
#[derive(Clone)]
struct Through {
    table: String,
    of: String,
    text: String,
    /// If keys are numbers, the `Merkmal` that keeps the name itself. All unknown names have the same
    /// number, and without it they would take each other's place in a `Bestand`.
    beside: Option<String>,
}

/// What an unknown name begins with, so that it is never the key of something else.
const UNKNOWN: &str = "unbekannt: ";

impl Through {
    /// The `Merkmal` that this one names.
    fn find(p: &Project, text: &str) -> Option<Through> {
        p.traits.iter().find_map(|(of, t)| {
            let ((table, _), _) = t.master.as_ref().zip(t.text.as_ref().filter(|n| n.0 == text && n.0 != *of))?;
            Some(Through { table: table.clone(), of: of.clone(), text: text.into(), beside: (t.ty != Type::TEXT).then(|| format!("{of}_laut_datei")) })
        })
    }

    /// The key for a name, or something that the rule points at because the `Stammdaten` do not have it.
    fn value(&self, column: &str) -> String {
        let other = if self.beside.is_none() { format!("'{UNKNOWN}' || {}", ident(column)) } else { NOT_KNOWN.to_string() };
        format!("COALESCE({}, {other})", ident(&format!("{}_zum_namen", self.of)))
    }

    /// A rule of the table, so that runs name what they could not translate.
    fn rule(&self) -> String {
        let of = ident(&self.of);
        let known = if self.beside.is_none() { format!("{of} NOT LIKE '{UNKNOWN}%'") } else { format!("{of} <> {NOT_KNOWN}") };
        format!("  {}_bekannt: {{bedingung: {}, bei_verstoss: warnen}}\n", self.of, quote(&known))
    }

    /// Names that several things have lead to none of them, or rows would count more than once.
    fn join(&self, column: &str) -> String {
        let [of, text, table] = [&self.of, &self.text, &self.table].map(|n| ident(n));
        let [found, name, all] = ["zum_namen", "name_dazu", "nach_namen"].map(|n| ident(&format!("{}_{n}", self.of)));
        format!("LEFT JOIN (\n  SELECT {text} AS {name}, MIN({of}) AS {found} FROM {table} GROUP BY {text} HAVING COUNT(DISTINCT {of}) = 1\n) AS {all} ON {name} = {}", ident(column))
    }

    fn unknown(&self) -> String {
        let what = match &self.beside {
            None => format!("bekommen '{}' davor", UNKNOWN.trim()),
            Some(beside) => format!("bekommen '{}' {NOT_KNOWN}, heißen in Berichten 'unbekannt', und '{beside}' behält den Namen", self.of),
        };
        format!("Namen, die dort fehlen oder mehrfach vorkommen, {what}. Ihre Zeilen zählen mit, und ein Lauf warnt vor ihnen. Ändern sich Namen in '{}', ordnet \
                 der nächste Lauf auch alte Zeilen danach zu", self.table)
    }
}

/// A valid name close to any text.
pub fn name_of(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim().chars().flat_map(char::to_lowercase) {
        match c {
            'ä' => out.push_str("ae"),
            'ö' => out.push_str("oe"),
            'ü' => out.push_str("ue"),
            'ß' => out.push_str("ss"),
            'é' | 'è' | 'ê' => out.push('e'),
            '²' => out.push('2'),
            '³' => out.push('3'),
            c if c.is_ascii_alphanumeric() => out.push(c),
            _ if !out.is_empty() && !out.ends_with('_') => out.push('_'),
            _ => {}
        }
    }
    let mut out = out.trim_end_matches('_').to_string();
    if !out.starts_with(|c: char| c.is_ascii_lowercase()) {
        out = format!("spalte_{out}").trim_end_matches('_').into();
    }
    // Room for what is added to it.
    out.truncate(40);
    out
}

/// A heading without its unit, and the unit: `Umsatz (€)`, `Umsatz €` and `Menge [kg]`.
fn labelled(heading: &str) -> (&str, Option<&str>) {
    const UNITS: [&str; 15] = ["€", "eur", "$", "usd", "chf", "%", "kg", "t", "h", "stk", "m²", "m2", "m³", "kwh", "km"];
    let whole = heading.trim();
    let bracket = [('(', ')'), ('[', ']')].iter().find_map(|(a, b)| whole.strip_suffix(*b)?.rsplit_once(*a));
    let word = whole.rsplit_once(' ').filter(|(_, u)| UNITS.contains(&u.to_lowercase().as_str()));
    match bracket.filter(|(_, u)| u.chars().count() <= 8).or(word) {
        Some((label, unit)) if !label.trim().is_empty() && !unit.trim().is_empty() => (label.trim(), Some(unit.trim())),
        _ => (whole, None),
    }
}

/// How a heading is shown. Names of database columns are written in small letters.
fn shown(heading: &str) -> String {
    let text = heading.trim();
    match text.chars().next() {
        Some(c) if is_name(text) => c.to_uppercase().to_string() + &text[1..].replace('_', " "),
        _ => text.into(),
    }
}

/// What a table is called in titles: as somebody has named its file, if the table has its name from there.
fn title(name: &str, stem: &str) -> String {
    let own = name_of(stem);
    let (own, stem) = match series(&own) {
        Some((start, _)) => (start.trim_end_matches('_'), stem.trim_end_matches(|c: char| !c.is_alphabetic())),
        None => (own.as_str(), stem),
    };
    let text = stem.replace(['_', '-'], " ").split_whitespace().collect::<Vec<_>>().join(" ");
    let mut letters = text.chars();
    match letters.next() {
        Some(c) if own == name => c.to_uppercase().to_string() + letters.as_str(),
        _ => shown(name),
    }
}

/// Columns whose product is an amount that the file does not have itself: a quantity and the price of one piece.
fn product<'a>(measures: &[&'a Column]) -> Option<(&'a Column, &'a Column)> {
    let has = |c: &Column, starts: &[&str], ends: &[&str]| c.raw.split('_').any(|p| starts.iter().any(|s| p.starts_with(s)) || ends.iter().any(|e| p.ends_with(e)));
    let only = |mut all: Vec<&'a Column>| all.pop().filter(|_| all.is_empty());
    let (prices, others): (Vec<_>, Vec<_>) = measures.iter().copied().partition(|c| has(c, &[], &["preis", "price"]));
    let (pieces, others): (Vec<_>, Vec<_>) = others.into_iter().partition(|c| has(c, &["stueck", "stk", "anzahl"], &["menge", "anzahl", "stueck", "quantity", "qty"]));
    // The price of all pieces, or an amount that is there already.
    let whole = ["gesamt", "total", "summe", "sum"];
    let amounts = ["betrag", "umsatz", "erloes", "wert", "summe", "gesamt", "total", "amount", "revenue", "sales", "value", "kosten", "cost"];
    if others.iter().any(|c| has(c, &amounts, &amounts)) {
        return None;
    }
    Some((only(pieces)?, only(prices).filter(|c| !has(c, &whole, &whole))?))
}

/// `name`, or with a number behind it if it is taken.
fn free(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let numbered = (2..).map(|i| format!("{name}_{i}"));
    std::iter::once(name.to_string()).chain(numbered).find(|n| !taken(n)).unwrap_or_default()
}

/// Asks about codes that differ only in capitals, such as 85123A and 85123a. Reports show both.
fn spelled_twice(columns: &[Column], records: &[Record]) -> Option<String> {
    let found: Vec<String> = columns.iter().enumerate().filter(|(_, c)| c.is_trait && c.ty == Type::TEXT && c.through.is_none()).filter_map(|(i, c)| {
        let values: BTreeSet<&str> = records[1..].iter().map(|r| r.values.get(i).map_or("", |v| v.trim())).filter(|v| !v.is_empty()).collect();
        // Codes have no spaces. In descriptions, capitals rarely matter.
        if values.iter().filter(|v| v.contains(' ')).count() * 10 > values.len() {
            return None;
        }
        let mut same: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        values.into_iter().for_each(|v| same.entry(v.to_uppercase()).or_default().push(v));
        let twice: Vec<&Vec<&str>> = same.values().filter(|v| v.len() > 1).collect();
        let first = twice.first()?;
        let how = if let [_] = twice[..] { "steht ein Wert".to_string() } else { format!("stehen {} Werte", twice.len()) };
        Some(format!("In '{}' {how} in verschiedener Schreibweise, etwa {}. Berichte zeigen sie getrennt. Meinen sie dasselbe? Dann nimm in der Umrechnung UPPER({}) AS {}",
            c.name, first.join(" und "), ident(&c.raw), ident(&c.name)))
    }).collect();
    (!found.is_empty()).then(|| found.join(". "))
}

/// Whether some part of a name says that a number only names something.
fn names_something(name: &str) -> bool {
    const PARTS: [&str; 16] = [
        "nr", "no", "nummer", "number", "id", "code", "schluessel", "key", "plz", "zip", "halbjahr", "monat", "month", "quartal",
        "quarter", "woche",
    ];
    // Only in the singular: "kunden" and "auftraege" are rather counted.
    const THINGS: [&str; 16] = [
        "konto", "kostenstelle", "kostenart", "auftrag", "beleg", "position", "pos", "filiale", "kunde", "artikel", "lieferant", "rechnung",
        "werk", "account", "order", "customer",
    ];
    // As lists of SAP call them.
    const SAP: [&str; 19] = [
        "bukr", "buchungskreis", "kreditor", "debitor", "sachkonto", "hauptbuchkonto", "vkorg", "verkaufsorganisation", "vtweg", "gsbe", "gsber", "geschaeftsbereich",
        "kokrs", "kostenrechnungskreis", "lort", "lgort", "lagerort", "profitcenter", "prctr",
    ];
    ["jahr", "year"].contains(&name) || THINGS.contains(&name) || SAP.contains(&name) || name.split('_').any(|p| PARTS.contains(&p) || ["nr", "nummer", "schluessel"].iter().any(|e| p.ends_with(e)))
}

/// Whether a name speaks of a year, as `baujahr` does. `umsatz_lfd_jahr` does too, so only the values tell.
pub(crate) fn names_year(name: &str) -> bool {
    name.split('_').any(|p| p == "year" || p.ends_with("jahr") && p != "vorjahr")
}

pub(crate) fn are_years(values: &[&str]) -> bool {
    values.iter().all(|v| v.trim().parse().is_ok_and(|y: i64| (1800..=2200).contains(&y)))
}

/// Whether whole numbers rather name something, as those of materials do: all have the same length,
/// and they are unique in the first column or come again and again.
fn looks_like_numbers_of_things(values: &[&str], distinct: usize, first: bool) -> bool {
    let length = values.first().map_or(0, |v| v.trim().len());
    let alike = values.iter().all(|v| v.trim().len() == length && v.trim().bytes().all(|b| b.is_ascii_digit()));
    // Amounts such as 1000 and 2500 come again too, but they are round.
    let round = values.iter().all(|v| v.trim().ends_with("00"));
    alike && length >= 4 && values.len() >= 3 && (first && distinct == values.len() || !round && distinct > 1 && values.len() >= 5 * distinct)
}

/// Whether a number says how a thing is, such as its size, and not what happened to it.
fn describes(name: &str) -> bool {
    // Not weight, volume and power: those are summed over deliveries too.
    const ENDS: [&str; 15] = [
        "flaeche", "groesse", "zimmer", "raeume", "etage", "stockwerk", "laenge", "breite", "hoehe", "kapazitaet",
        "plaetze", "sitze", "area", "size", "capacity",
    ];
    name.split('_').any(|p| ENDS.iter().any(|e| p.ends_with(e)))
}

/// Whether sums of a `Kennzahl` mean nothing.
fn is_rate(name: &str) -> bool {
    const ENDS: [&str; 13] = [
        "preis", "price", "prozent", "percent", "quote", "rate", "kurs", "rabatt", "durchschnitt", "steuersatz", "zinssatz", "stundensatz",
        "average",
    ];
    // Not every "satz": "umsatz" is what people sum most.
    name.split('_').any(|p| p == "satz" || ENDS.iter().any(|e| p.ends_with(e)))
}

/// How a `Kennzahl` probably becomes one value for several rows, if not by a sum. `over` is the time.
fn total_of(name: &str, over: Option<&str>) -> Option<String> {
    let any = |starts: &[&str], ends: &[&str]| name.split('_').any(|p| starts.iter().any(|s| p.starts_with(s)) || ends.iter().any(|e| p.ends_with(e)));
    if any(&["bestand", "saldo", "stock", "inventory", "balance"], &["bestand", "saldo", "stand"]) {
        return over.map(|o| format!("{{letzter: {o}}}"));
    }
    if any(&["spitze", "peak", "hoechst"], &["spitze"]) || name.split('_').any(|p| p == "max") {
        return Some("maximum".into());
    }
    (is_rate(name) || any(&["temperatur", "feuchte"], &["temperatur", "feuchte", "auslastung"])).then(|| "durchschnitt".into())
}

/// Whether a heading alone does not say what it belongs to. Two tables with it have nothing in common.
fn needs_owner(name: &str) -> bool {
    ["bezeichnung", "name", "text", "beschreibung", "kurztext", "langtext", "kommentar", "bemerkung", "notiz", "description", "comment"].contains(&name)
}

/// Whether a column says in what the numbers beside it are measured.
fn says_unit(name: &str) -> bool {
    name.split('_').any(|p| p.ends_with("einheit") || p.ends_with("waehrung") || ["unit", "uom", "currency"].contains(&p))
}

/// Whether a name says that something begins (or ends) on a day.
fn is_end(name: &str, end: bool) -> bool {
    const BEGIN: [&str; 9] = ["von", "ab", "beginn", "begda", "datab", "start", "begin", "from", "anfang"];
    const END: [&str; 7] = ["bis", "ende", "endda", "datbi", "end", "to", "until"];
    let words: &[&str] = if end { &END } else { &BEGIN };
    name.split('_').any(|p| words.contains(&["datum", "date"].iter().find_map(|d| p.strip_suffix(d)).unwrap_or(p)))
}

/// The columns with the first and the last day on which a row holds, and whether names and values
/// both say so. Else a person should be asked: a project also has a beginning and an end, but does
/// not disappear with it.
fn validity(columns: &[Column]) -> Option<(usize, usize, bool)> {
    let dates: Vec<usize> = (0..columns.len()).filter(|i| columns[*i].ty == Type::DATE && columns[*i].is_trait).collect();
    let named = |end: bool| {
        let mut all = dates.iter().copied().filter(|i| is_end(&columns[*i].raw, end));
        all.next().filter(|_| all.next().is_none())
    };
    // Each row begins, and none ends before that.
    let fits = |from: usize, to: usize| from != to && !columns[from].nulls && columns[from].days.iter().zip(&columns[to].days).all(|(a, b)| a <= b);
    let far = jssdb_types::time::parse_date("2900-01-01")?;
    let has_far = |i: usize| columns[i].days.iter().any(|d| *d > far && *d != i64::MAX);
    // Amounts of a period still count after it.
    let summed = columns.iter().any(|c| !c.is_trait && !is_rate(&c.name));
    if let (Some(from), Some(to)) = (named(false), named(true)) {
        let says = |i: usize| columns[i].raw.split('_').any(|p| ["gueltig", "valid"].contains(&p));
        let sure = has_far(to) || says(from) && says(to) || !summed && follow(columns, from, to).0;
        return fits(from, to).then_some((from, to, sure));
    }
    // Other names. An end in the year 9999 or periods that follow each other without a gap are no chance.
    let mut found = dates.iter().flat_map(|a| dates.iter().map(move |b| (*a, *b)))
        .filter(|(a, b)| fits(*a, *b) && !has_far(*a) && (has_far(*b) || !summed && follow(columns, *a, *b).1));
    found.next().filter(|_| found.next().is_none()).map(|(a, b)| (a, b, true))
}

/// Whether the same things come again after they have ended, and whether mostly without a gap.
fn follow(columns: &[Column], from: usize, to: usize) -> (bool, bool) {
    let about: Vec<&Column> = columns.iter().filter(|c| c.is_trait && !c.nulls && c.distinct > 1 && c.ty != Type::DATE).collect();
    let (from, to) = (&columns[from], &columns[to]);
    let Some(n) = (1..=about.len()).find(|n| unique(&[&about[..*n], &[from][..]].concat())) else { return (false, false) };
    let mut rows: HashMap<Vec<u32>, Vec<(i64, i64)>> = HashMap::new();
    for r in 0..from.codes.len() {
        rows.entry(about[..n].iter().map(|c| c.codes[r]).collect()).or_default().push((from.days[r], to.days[r]));
    }
    let (mut again, mut close) = (0, 0);
    for periods in rows.values_mut() {
        periods.sort_unstable();
        for w in periods.windows(2) {
            if w[1].0 < w[0].1 {
                return (false, false);
            }
            again += 1;
            close += usize::from(w[1].0 - w[0].1 <= 1);
        }
    }
    (again > 0, again > 1 && close * 2 > again)
}

fn all(values: &[&str], ty: Type, format: &Format) -> bool {
    values.iter().all(|v| value(v, ty, format).is_some())
}

/// Whole numbers written like 123 456, 100- or +49170 may be amounts, but also articles, codes and telephones.
fn may_be_codes(values: &[&str], format: &Format) -> bool {
    let odd = |v: &&str| v.trim().starts_with('+') || v.trim().ends_with('-') || v.trim().contains([' ', '\u{a0}', '\u{202f}', '\'', '\u{2019}']);
    values.iter().any(odd) && values.iter().all(|v| plain_number(v.trim(), format.decimal).is_some_and(|n| !n.contains('.')))
}

fn number_type(values: &[&str], format: &Format) -> Option<Type> {
    let leading_zero = |v: &&str| {
        let v = v.trim().trim_start_matches('-');
        v.len() > 1 && v.starts_with('0') && v.as_bytes()[1].is_ascii_digit()
    };
    // Numbers that Excel has shortened are those of articles, not amounts.
    if values.iter().any(leading_zero) || may_be_codes(values, format) || values.iter().any(|v| untidy::is_shortened(v)) {
        return None;
    }
    if all(values, Type::INTEGER, format) {
        return Some(Type::INTEGER);
    }
    let places = |v: &&str| plain_number(v.trim(), format.decimal).map(|n| n.split_once('.').map_or(0, |(_, p)| p.len()));
    if let Some(scale) = values.iter().map(places).collect::<Option<Vec<_>>>().and_then(|p| p.into_iter().max()) {
        let ty = Type::decimal(scale.clamp(2, 9) as u8);
        if scale <= 9 && all(values, ty, format) {
            return Some(ty);
        }
    }
    all(values, Type::FLOAT, format).then_some(Type::FLOAT)
}

pub(crate) fn date_type(values: &[&str], format: &Format) -> Option<Type> {
    let time = Type { ty: Type::INTEGER.ty, meaning: Meaning::Timestamp };
    // No days at all are more likely to be codes.
    [Type::DATE, time].into_iter().find(|t| all(values, *t, format) && values.iter().any(|v| value(v, *t, format) != Some(Value::Null)))
}

const NEEDS_ROWS: &str = "die Datei braucht eine Zeile mit Überschriften und mindestens eine Zeile mit Werten";

fn enough(records: &[Record]) -> Result<(), String> {
    match records.len() {
        0 | 1 => Err(NEEDS_ROWS.into()),
        _ => Ok(()),
    }
}

/// What to say if not all of a file was read.
fn only_some(look: &Look, records: usize) -> Option<String> {
    (!look.is_complete()).then(|| format!(
        "Die Datei hat {} MB. Ich habe nur {} Zeilen angesehen, verteilt über die Datei. Stimmen Typen und Schlüssel auch für alle anderen? \
         Werte, die nicht passen, nennt der erste Lauf", look.megabytes(), records.saturating_sub(1)))
}

/// The records of a file from the headings on.
pub(crate) fn detect(file: &str, sheet: Option<String>, look: &Look, questions: &mut Vec<String>) -> Result<(Format, Part, Vec<Record>), String> {
    let mut part = Part { sheet, ..Part::default() };
    if file_kind(file) == FileKind::Csv {
        let mut done = Err(String::new());
        for bytes in look.texts() {
            let before = questions.len();
            done = detect_csv(bytes, questions);
            if done.is_ok() {
                break;
            }
            // A line break within a value may have been taken for the end of a line.
            questions.truncate(before);
        }
        let (format, header, records) = done?;
        part.header = header;
        return Ok((format, part, records));
    }
    let (mut records, format) = look.lines(file, &part, &Format::default())?;
    enough(&records)?;
    let head = heading(&records, &format);
    if head > 0 {
        if filled_in(&records[head - 1]) > 1 && records[head].values.iter().any(|v| is_value(v, &format)) {
            questions.push(format!("Die Überschriften stehen vielleicht in mehreren Zeilen, denn in Zeile {} stehen schon Werte, und die Zeile darüber hat mehrere Einträge. \
                                    JSSDB braucht genau eine Zeile mit Überschriften, sonst fehlt eine mit Daten. Schreib sie in der Datei in eine Zeile", records[head].line));
        }
        part.header = records[head].line;
        questions.push(format!("Die Überschriften stehen vermutlich in Zeile {}, darüber ein Titel. Stimmt das?", part.header));
        records.drain(..head);
        enough(&records)?;
    }
    settle_cells(&mut records, questions);
    tidy(&mut records, &format, questions);
    // Columns without any content are only formatted.
    keep_columns(&mut records, |records, i| records.iter().any(|r| !r.values[i].trim().is_empty()));
    enough(&records)?;
    Ok((format, part, records))
}

fn filled_in(r: &Record) -> usize {
    r.values.iter().filter(|v| !v.trim().is_empty()).count()
}

fn is_value(v: &str, format: &Format) -> bool {
    let v = v.trim();
    !v.is_empty() && ([',', '.'].iter().any(|d| plain_number(v, *d).is_some()) || date_type(&[v], format).is_some())
}

/// Where the headings are. Titles above a table fill fewer cells than these.
fn heading(records: &[Record], format: &Format) -> usize {
    let some = &records[..records.len().min(20)];
    let most = some.iter().map(filled_in).max().unwrap_or(0);
    // One column may lack its heading.
    let is_head = |i: usize| {
        let (r, next) = (&some[i], some.get(i + 1));
        let n = filled_in(r);
        n == most || n > 1 && n + 1 == most && !r.values.iter().any(|v| is_value(v, format)) && next.is_some_and(|n| filled_in(n) == most && n.values.iter().any(|v| is_value(v, format)))
    };
    (0..some.len()).find(|i| is_head(*i)).unwrap_or(0)
}

fn keep_columns(records: &mut [Record], keep: impl Fn(&[Record], usize) -> bool) {
    let used: Vec<bool> = (0..records[0].values.len()).map(|i| keep(records, i)).collect();
    if used.iter().all(|u| *u) {
        return;
    }
    for r in records {
        let mut used = used.iter();
        r.values.retain(|_| used.next().is_some_and(|u| *u));
    }
}

/// Writes texts such as 1.234 in cells as the numbers that they are, and asks about those that could be two.
fn settle_cells(records: &mut [Record], questions: &mut Vec<String>) {
    let mut asked = HashSet::new();
    let (head, rows) = records.split_at_mut(1);
    // A column with other texts is not made of numbers.
    let is_amount: Vec<bool> = (0..head[0].values.len()).map(|i| rows.iter().all(|r| r.values[i].trim().is_empty() || r.note(i).is_some() || plain_number(r.values[i].trim(), EITHER).is_some())).collect();
    for r in rows {
        for (i, note) in std::mem::take(&mut r.notes) {
            let heading = head[0].values[i].trim();
            match note {
                Note::Uncomputed if asked.insert((i, false)) => questions.push(format!(
                    "In der Spalte \"{heading}\" stehen Formeln, deren Ergebnis nicht in der Datei steht, zuerst in Zeile {}. Der Lauf bricht dort ab. Öffne die Datei in Excel und speichere sie neu", r.line)),
                Note::Unclear if is_amount[i] => {
                    if asked.insert((i, true)) {
                        questions.push(format!("In der Spalte \"{heading}\" stehen Zahlen als Text, zum Beispiel \"{}\" in Zeile {}, und nichts sagt, ob Punkt oder Komma das Dezimalzeichen ist. Deshalb nehme ich die ganze \
                                                Spalte als Text, und im Bericht fehlt sie als Kennzahl. Mach in Excel Zahlen daraus, mit Daten, Text in Spalten, und schlage dann neu vor", r.values[i].trim(), r.line));
                    }
                    // So nobody takes it for the number 1.234 of a cell.
                    r.values[i] = r.values[i].replace('.', ",");
                }
                Note::Decimal(d) if is_amount[i] => {
                    let number = plain_number(r.values[i].trim(), d).unwrap_or_default();
                    if asked.insert((i, true)) {
                        questions.push(format!("In der Spalte \"{heading}\" stehen Zahlen als Text. Andere dort haben ein {} als Dezimalzeichen, {} in Zeile {} ist also {}. Stimmt das?",
                            if d == ',' { "Komma" } else { "Punkt" }, r.values[i].trim(), r.line, number.replace('.', ",")));
                    }
                    r.values[i] = number;
                }
                _ => {}
            }
        }
    }
}

/// Takes out what is no data: lines around a list, headings that come again, and columns without a heading.
fn tidy(records: &mut Vec<Record>, format: &Format, questions: &mut Vec<String>) {
    let head = records[0].clone();
    let before = records.len();
    let mut first = true;
    records.retain(|r| std::mem::take(&mut first) || !untidy::is_rule(r) && !untidy::is_head(r, &head));
    if untidy::is_list(&head, format.separator) {
        records.iter_mut().flat_map(|r| &mut r.values).for_each(|v| *v = v.trim().into());
    } else if records.len() < before && records.len() > 1 {
        questions.push(format!("Zeilen, die nur die Überschriften wiederholen, überspringe ich ({}). Stimmt das?", before - records.len()));
    }
    for (i, _) in head.values.iter().enumerate().filter(|(_, h)| h.trim().is_empty()) {
        if let Some((r, v)) = records.iter().skip(1).find_map(|r| Some((r, r.values.get(i)?)).filter(|(_, v)| !v.trim().is_empty() && Said::of(v).is_none())) {
            questions.push(format!("Spalte {} hat keine Überschrift, aber Werte, zum Beispiel \"{}\" in Zeile {}. Ich lasse sie weg. Wird sie gebraucht, dann gib ihr in der Datei eine Überschrift", i + 1, v.trim(), r.line));
        }
    }
}

/// How the file is written, its records, and what remains unclear.
fn detect_csv(bytes: &[u8], questions: &mut Vec<String>) -> Result<(Format, usize, Vec<Record>), String> {
    let mut format = Format { latin: csv::is_latin(bytes, true), ..Format::default() };
    if bytes.starts_with(b"PK\x03\x04") {
        return Err("die Datei ist keine CSV-Datei, sondern gepackt, vermutlich eine Arbeitsmappe aus Excel. Dann gib ihr die Endung .xlsx".into());
    }
    let text = decode(bytes, format.latin)?;
    if format.latin {
        let example = text.split(|c: char| !c.is_alphanumeric() && c.is_ascii()).find(|w| !w.is_ascii()).unwrap_or("");
        questions.push(format!("Die Datei ist kein UTF-8. Ich nehme windows-1252 an, dann steht dort zum Beispiel \"{example}\". Sind die Umlaute richtig?"));
    }
    let Cut { separator, header, records, misfits } = cut(&text)?;
    let width = records[0].values.len();
    if width == 1 {
        questions.push("Ich finde nur eine Spalte. Ist das richtig, oder trennt ein ungewöhnliches Zeichen die Werte?".into());
    }
    if let Some((line, n)) = misfits.first() {
        let more = if misfits.len() > 1 { format!(" und {} weitere", misfits.len() - 1) } else { String::new() };
        questions.push(format!("Zeile {line}{more} hat andere Spalten als die Überschriften ({n} Werte statt {width}). Der erste Lauf bricht dort ab, damit nichts unbemerkt fehlt. Steht das Trennzeichen in einem Text? Dann gehört \
                                der Text in Anführungszeichen. Sind solche Zeilen keine Daten, etwa ein Vermerk am Ende, dann überspringt sie 'falsche_zeilen: aussortieren'"));
    }
    if header > 0 && !text.trim_start_matches('\u{feff}').starts_with("sep=") {
        questions.push(format!("Die Überschriften stehen vermutlich in Zeile {header}, darüber ein Titel. Stimmt das?"));
    }
    format.separator = separator;
    let mut records = records;
    tidy(&mut records, &format, questions);
    // Those without a heading may still say which lines are sums.
    keep_columns(&mut records, |records, i| records.iter().any(|r| !r.values[i].trim().is_empty()));
    let (width, records) = (records[0].values.len(), records);
    enough(&records)?;
    let columns: Vec<_> = (0..width).map(|i| filled(&records, i)).filter(|c| !c.is_empty()).collect();

    let numbers = |decimal| {
        let f = Format { decimal, ..format };
        columns.iter().filter(|c| number_type(c, &f).is_some()).count()
    };
    let (comma, point) = (numbers(','), numbers('.'));
    format.decimal = if comma > point || comma == point && separator == ';' { ',' } else { '.' };
    // 1.234 is a number either way, but not the same one.
    let unclear = |v: &&str| {
        let read = |d| plain_number(v.trim(), d);
        read(',').is_some() && read('.').is_some() && read(',') != read('.')
    };
    let (sign, other, thousands) = if format.decimal == ',' { ("Komma", '.', "Punkt") } else { ("Punkt", ',', "Komma") };
    let swapped = Format { decimal: other, ..format };
    // Other columns say nothing about one that somebody has written in another way.
    for i in 0..width {
        let (heading, values) = (records[0].values[i].trim(), filled(&records, i));
        if heading.is_empty() {
            continue;
        }
        let (ours, theirs) = (number_type(&values, &format).is_some(), values.iter().all(|v| plain_number(v.trim(), other).is_some()));
        if ours && theirs && let Some(v) = values.iter().find(|v| unclear(v)) {
            questions.push(format!("Zahlen wie {v} in der Spalte \"{heading}\" sind mehrdeutig. Ich nehme ein {sign} als Dezimalzeichen an, {v} ist also {}. Stimmt das?",
                plain_number(v.trim(), format.decimal).unwrap_or_default().replace('.', ",")));
        } else if !ours && !values.is_empty() && number_type(&values, &swapped).is_some() {
            questions.push(format!("In der Spalte \"{heading}\" ist das Dezimalzeichen anscheinend ein {thousands}, in der übrigen Datei ein {sign}. Eine Tabelle kennt nur eines, \
                                    deshalb nehme ich die Spalte als Text, und im Bericht fehlt sie als Kennzahl. Kann die Datei einheitlich geschrieben werden?"));
        }
    }

    let dates = |date| columns.iter().filter(|c| date_type(c, &Format { date, ..format }).is_some()).count();
    // The first one with the most.
    format.date = DateFormat::ALL.into_iter().rev().max_by_key(|d| dates(*d)).unwrap_or(format.date);
    if format.date.is_short() && dates(format.date) > 0 {
        questions.push("Die Jahre der Daten haben zwei Ziffern. Ich lese 00 bis 69 als 2000 bis 2069 und 70 bis 99 als 1970 bis 1999. Stimmt das?".into());
    }
    let other = match format.date {
        DateFormat::DayFirst => Some(DateFormat::MonthFirst),
        DateFormat::DayFirstShort => Some(DateFormat::MonthFirstShort),
        _ => None,
    };
    if dates(format.date) > 0 && other.is_some_and(|o| dates(o) == dates(format.date)) {
        questions.push("Bei den Daten mit / ist unklar, ob zuerst der Tag oder der Monat steht. Ich nehme den Tag an. Stimmt das?".into());
    }
    Ok((format, header, records))
}

/// The lines of a CSV file, cut at the separator that fits best.
struct Cut {
    separator: char,
    /// The number of the line with the headings, or 0 if it is the first one.
    header: usize,
    records: Vec<Record>,
    /// Lines with other columns, and how many.
    misfits: Vec<(usize, usize)>,
}

fn cut(text: &str) -> Result<Cut, String> {
    const DIFFERENT: &str = "die Zeilen haben verschieden viele Werte, egal ob ; , | oder ein Tabulator trennt";
    if text.trim().is_empty() {
        return Err("die Datei ist leer".into());
    }
    let mut failed = None;
    // Excel can write the separator into the first line.
    let named = text.strip_prefix("sep=").and_then(|t| t.chars().next()).filter(|c| c.is_ascii() && !matches!(c, '\r' | '\n' | '"'));
    let candidates: Vec<char> = named.map_or_else(|| vec!['|', '\t', ',', ';'], |n| vec![n]);
    let mut best: Option<((bool, usize), Cut)> = None;
    for separator in candidates {
        let all = match records(text, separator) {
            Ok(r) => r,
            Err(e) => {
                failed.get_or_insert(e);
                continue;
            }
        };
        let data: Vec<&Record> = all.iter().skip(usize::from(named.is_some())).filter(|r| !untidy::is_rule(r)).collect();
        let Some(first) = data.first() else { continue };
        // Most lines have the columns of the table. A title above it has others, or nothing in them.
        let mut widths = HashMap::<usize, usize>::new();
        data.iter().for_each(|r| *widths.entry(r.values.len()).or_default() += 1);
        let usual = widths.iter().max_by_key(|(w, n)| (**n, **w)).map_or(0, |w| *w.0);
        let fits = |head: &Record, r: &Record| untidy::fit(&mut r.clone(), head);
        let plain = |r: &Record| !r.values.iter().any(|v| is_value(v, &Format::default()));
        let is_head = |i: &usize| {
            let (r, next) = (data[*i], data.get(i + 1));
            let n = filled_in(r);
            r.values.len() >= 2 && n >= 2 && n * 2 > r.values.len() && plain(r) && next.is_some_and(|x| fits(r, x))
        };
        let clean = |i: usize| data[i + 1..].iter().all(|r| fits(data[i], r));
        let start = if data.len() > 1 && first.values.len() == usual && filled_in(first) * 2 > usual && clean(0) {
            0
        } else {
            match (0..data.len().min(20)).find(is_head) {
                Some(i) => i,
                None => continue,
            }
        };
        let head = data[start];
        let width = head.values.len();
        // A heading with separators in it means that some line has too many or too few values.
        if width == 1 && head.values[0].contains([';', ',', '\t', '|']) {
            continue;
        }
        // Commas in sentences cut a text into two pieces, too.
        if start > 0 && named.is_none() && separator == ',' && (width < 3 || data.len() - start < 3) {
            continue;
        }
        let is_list = untidy::is_list(head, separator);
        let (mut kept, mut misfits) = (vec![head.clone()], Vec::new());
        for r in &data[start + 1..] {
            let mut r = (*r).clone();
            let n = r.values.len();
            if untidy::fit(&mut r, head) {
                kept.push(r);
            } else if !(is_list && n == 1) {
                misfits.push((r.line, n));
            }
        }
        if misfits.len() > ((data.len() - start) / 10).max(1) || kept.len() < 2 {
            continue;
        }
        // With a line before it that is empty, the number has to be said only if something else stands there.
        let header = if start > 0 || named.is_some() || all[0].line != head.line { head.line } else { 0 };
        let rank = (misfits.is_empty() || width > 1, width);
        if best.as_ref().is_none_or(|b| rank >= b.0) {
            best = Some((rank, Cut { separator, header, records: kept, misfits }));
        }
    }
    best.map(|b| b.1).ok_or_else(|| match (failed, text.lines().filter(|l| !l.trim().is_empty()).count()) {
        (_, 1) => NEEDS_ROWS.into(),
        (Some(e), _) => e,
        _ => DIFFERENT.into(),
    })
}

/// The values of a column that are not empty.
fn filled(records: &[Record], i: usize) -> Vec<&str> {
    records[1..].iter().map(|r| r.values[i].as_str()).filter(|v| !v.trim().is_empty()).collect()
}

/// Whether each value of `a` comes with only one value of `b`.
fn determines(a: &Column, b: &Column) -> bool {
    let mut seen = HashMap::new();
    a.codes.iter().zip(&b.codes).all(|(a, b)| *seen.entry(a).or_insert(b) == b)
}

fn unique(columns: &[&Column]) -> bool {
    let rows = columns.first().map_or(0, |c| c.codes.len());
    let mut seen = HashSet::new();
    (0..rows).all(|r| seen.insert(columns.iter().map(|c| c.codes[r]).collect::<Vec<_>>()))
}

fn list(names: &[&str]) -> String {
    format!("[{}]", names.join(", "))
}

/// A table in a database that a model is proposed for.
pub struct Sample {
    pub source: String,
    pub table: Described,
    pub rows: Vec<Texts>,
    /// Whether these are all rows.
    pub complete: bool,
    /// The name of the table there, if its log says what changes.
    pub log: Option<String>,
}

/// Propose a model for a file that will be at `file` in the project, with tables called after `name`. With `own`
/// somebody has chosen it, because the file shall get a model of its own.
pub fn suggest(p: &Project, name: (&str, bool), file: &str, sheet: Option<String>, look: &Look) -> Result<Suggestion, String> {
    suggest_from(p, name, file, sheet, look, None)
}

/// What is known about a file in the cloud beside its content.
pub struct InCloud<'a> {
    /// The name of the source.
    pub source: &'a str,
    /// What tells the names of the files apart, if the pattern has one `*`.
    pub star: Option<Type>,
    /// Columns that folders like `jahr=2027` stand for: the heading, which `*` it is, its type and the value of this file.
    pub folders: Vec<(String, usize, Type, String)>,
}

/// See `suggest`. In the cloud `file` can be a pattern.
pub fn suggest_from(p: &Project, (name, own): (&str, bool), file: &str, sheet: Option<String>, look: &Look, cloud: Option<InCloud>) -> Result<Suggestion, String> {
    let book = if file_kind(file) == FileKind::Excel { Some(sheets::Group::of(sheet.as_deref(), look)?) } else { None };
    let sheet = book.as_ref().map_or(sheet, |b| b.sheet.clone());
    if let Some(s) = book.as_ref().filter(|_| !own && cloud.is_none()).map(|b| sheets::join(p, file, look, b)).transpose()?.flatten() {
        return Ok(s);
    }
    // The next delivery of a table that is there already needs no model of its own.
    if p.tables.contains_key(name) && cloud.is_none() {
        let (format, _, records) = detect(file, sheet.clone(), look, &mut Vec::new())?;
        if let Some((known, t)) = same_columns(p, &records, &format).filter(|(_, t)| t.file == file || fits(&t.file, file).is_some()) {
            return Err(format!("die Datei ist eine weitere Lieferung der Tabelle '{known}'. Lege sie als {file} ab, falls sie dort noch nicht liegt, \
                                und führe das Projekt aus. Für ein eigenes Modell gib mit --name einen anderen Namen an ({})", t.file));
        }
    }
    if cloud.is_none() && let Some(s) = widen(p, name, file, look)? {
        return Ok(s);
    }
    propose(p, name, &title(name, look.stem()), |questions| {
        let (format, mut part, mut records) = detect(file, sheet, look, questions)?;
        questions.extend(only_some(look, records.len()));
        let (mut only, mut own_field, mut sums) = (None, String::new(), None);
        if let Some(b) = &book {
            b.warn(file, questions);
            if !b.more.is_empty() {
                drop(records);
                let all = b.read(file, look, &mut part)?;
                let of_sap = sap::fields(all.head());
                let raw: Vec<String> = all.head().iter().zip(&of_sap).map(|(h, k)| k.map_or_else(|| name_of(h), |k| k.0.into())).collect();
                if let Some(time) = all.time() {
                    let field = free("blatt", |n| raw.iter().any(|r| r == n));
                    questions.push(format!("Die Blätter {} haben dieselben Spalten und kommen zusammen in eine Tabelle. Stimmt das?", sheets::names(&b.all())));
                    let column = all.head().iter().position(|h| h == all.heading(time)).map_or("", |i| raw[i].as_str());
                    only = all.overlaps(time, (column, &field), questions);
                    own_field = format!("  {field}: {{typ: text, aus_blatt: ja}}\n");
                    records = all.without(only.as_ref());
                } else {
                    questions.push(format!("Die Blätter {} haben dieselben Spalten und kommen zusammen in eine Tabelle. Eine Spalte mit der Zeit haben sie nicht, deshalb sagt das Merkmal \
                                            'blatt', woher eine Zeile ist. Wofür stehen die Blätter, etwa für Jahre, Monate oder Orte? Nenne das Merkmal danach", sheets::names(&b.all())));
                    records = all.0;
                }
            }
        }
        let left_out = look.is_complete() && sum_lines(&mut records, &format, questions);
        if left_out {
        } else if let Some(no_sum) = sum_row(&mut records, &format, questions) {
            sums = Some(no_sum).filter(|s| !s.is_empty());
        }
        keep_columns(&mut records, |records, i| !records[0].values[i].trim().is_empty());
        if cloud.is_none() && let Some((known, t)) = same_columns(p, &records, &format) {
            let then = if fits(&t.file, file).is_some() {
                format!("Dann lösche die neuen Dateien des Modells wieder, aber nicht {file}, und führe das Projekt aus")
            } else if t.file.contains('*') {
                format!("Dann lösche die neuen Dateien wieder, lege sie unter einem Namen ab, der auf {} passt, und führe das Projekt aus", t.file)
            } else {
                format!("Dann lösche die neuen Dateien wieder, lege sie als {} ab und führe das Projekt aus. Oder setze dort bei 'datei' ein * ein, \
                         sodass die Namen beider Dateien passen, und behalte beide", t.file)
            };
            questions.push(format!("Die Datei hat dieselben Spalten wie die Tabelle '{known}'. Ist sie deren nächste Lieferung? {then}. Die alten Zeilen bleiben."));
        }
        let (folder, last) = file.rsplit_once('/').map_or(("", file), |(f, l)| (&file[..f.len() + 1], l));
        let (stem, end) = last.rsplit_once('.').unwrap_or((last, ""));
        let series = series(stem);
        let year = series.map(|(_, s)| &s[..4]);
        let turned = turn(&mut records, &format, year, series.is_some_and(|(_, s)| s.len() == 4), questions);
        // Months that got their year from the name are right for this file only.
        let one_year = turned.as_ref().is_some_and(|t| t.this_year_only);
        let pattern = series.filter(|_| !one_year).map(|(start, _)| format!("{folder}{start}*.{end}"));
        if let Some(pattern) = &pattern {
            questions.push(format!("Alle Dateien, deren Name auf {pattern} passt, gelten als Lieferungen derselben Art, eine nach der anderen in der \
                                    Reihenfolge ihrer Namen. Stimmt das?"));
        }
        let mut raw = format!("datei: {}\n", quote(pattern.as_deref().unwrap_or(file)));
        let (mut types, mut folders, mut turned) = (Vec::new(), Vec::new(), turned);
        if let Some(c) = &cloud {
            raw.insert_str(0, &format!("quelle: {}\n", c.source));
            types.resize(records[0].values.len(), None);
            let has = |records: &[Record], heading: &str| records[0].values.iter().any(|h| h.trim().eq_ignore_ascii_case(heading));
            // Some programs write the value into the file as well.
            let mut more: Vec<_> = c.folders.iter().filter(|f| !has(&records, &f.0)).cloned().collect();
            let place = |names: [&str; 2]| more.iter().position(|f| f.2 == Type::INTEGER && names.iter().any(|n| f.0.eq_ignore_ascii_case(n)));
            let one_month = |y: usize, m: usize| Some(more[y].3.parse::<u32>().ok()? * 100 + more[m].3.parse::<u32>().ok().filter(|m| (1..=12).contains(m))?);
            if let (None, Some(y), Some(m)) = (&turned, place(["jahr", "year"]), place(["monat", "month"])) && !has(&records, MONTH) && let Some(month) = one_month(y, m) {
                let field = |name: &str, i: usize| format!("  {name}: {{typ: ganzzahl, aus_dateiname: {}}}\n", more[i].1);
                // As if the months had stood side by side, since nothing else makes one of two fields.
                let fields = field("jahr", y) + &field("monat_nr", m);
                turned = Some(Turned { raw: String::new(), fields, sql: "\"jahr\" * 100 + \"monat_nr\"".into(), this_year_only: false, dated: true });
                more.remove(y.max(m));
                more.remove(y.min(m));
                more.push((MONTH.into(), 0, Type::INTEGER, month.to_string()));
            }
            for (heading, number, ty, value) in more {
                records.iter_mut().enumerate().for_each(|(i, r)| r.values.push(if i == 0 { heading.clone() } else { value.clone() }));
                types.push(Some(ty));
                folders.push((heading, number));
            }
            if !folders.is_empty() {
                questions.push("Was in den Namen der Ordner steht, gehört mit zum Schlüssel, damit gleiche Nummern aus verschiedenen Ordnern nebeneinander stehen. Nur wenn spätere Dateien \
                                Zeilen aus anderen Ordnern berichtigen, muss es aus dem 'schluessel' heraus. Stimmt das?".into());
            }
        }
        let encoding = if format.latin { "windows-1252" } else { "utf-8" };
        if file_kind(file) == FileKind::Csv {
            let _ = write!(
                raw,
                "trennzeichen: {}\ndezimalzeichen: \"{}\"\ndatumsformat: {}\nzeichensatz: {encoding}\n",
                quote(&format.separator.to_string()), format.decimal, format.date.name()
            );
        }
        if let Some(sheet) = &part.sheet {
            let _ = writeln!(raw, "blatt: {}", sheets::written(sheet, &part.more));
        }
        if part.header > 0 {
            let _ = writeln!(raw, "kopfzeile: {}", part.header);
        }
        if left_out {
            raw.push_str("summenzeilen: weglassen\n");
        }
        if let Some((heading, v)) = spaced(&records, &format) {
            raw.push_str("leerzeichen: weglassen\n");
            questions.push(format!("In \"{}\" haben Werte Leerzeichen am Rand, zum Beispiel \"{v}\". Ich lasse sie überall weg, sonst wären es andere Werte als ohne. Stimmt das?", heading.trim()));
            records[1..].iter_mut().flat_map(|r| &mut r.values).filter(|v| v.trim().len() < v.len()).for_each(|v| *v = v.trim().into());
        }
        let star = pattern.as_ref().and(series).map(|(_, s)| if s.len() == 4 { Type::INTEGER } else { Type::TEXT });
        let star = star.or(cloud.and_then(|c| c.star));
        Ok(Found { raw, format, records, folders, types, key: Vec::new(), complete: look.is_complete(), query: None, turned, stream: None, star, own_field, only: [only.map(|o| o.sql), sums].into_iter().flatten().reduce(|a, b| format!("({a}) AND ({b})")), since: None, log: None })
    })
}

/// If the file is one that the project reads already, but with more columns: the table and what
/// comes from it get these, too.
fn widen(p: &Project, name: &str, file: &str, look: &Look) -> Result<Option<Suggestion>, String> {
    let same_file = |raw: &str, t: &Table| t.file == file || fits(&t.file, file).is_some() || raw == format!("{name}_roh");
    let mut found = None;
    for (raw, t) in p.tables.iter().filter(|(n, t)| t.kind == Kind::Raw && t.origin.is_none() && t.turn.is_none() && same_file(n, t)) {
        let Ok((records, format)) = look.lines(file, &t.part, &t.format) else { continue };
        if records.len() < 2 || !records.iter().all(|r| r.values.len() == records[0].values.len()) {
            continue;
        }
        let there = |h: &str| records[0].values.iter().any(|v| v.trim() == h.trim());
        let wanted: Vec<_> = t.fields.iter().filter(|f| !f.from_name).collect();
        if wanted.len() >= 2 && wanted.iter().all(|f| there(&f.heading)) {
            let fresh = |h: &String| !h.trim().is_empty() && !crate::need::reads(t, h);
            let new: Vec<usize> = (0..records[0].values.len()).filter(|i| fresh(&records[0].values[*i])).collect();
            found = Some((raw, t, records, format, new));
            break;
        }
    }
    let Some((raw, t, records, format, new)) = found.filter(|f| !f.4.is_empty()) else { return Ok(None) };
    let only = records.iter().map(|r| Record::new(r.line, new.iter().map(|i| r.values[*i].clone()).collect())).collect();
    let found = Found { raw: String::new(), folders: Vec::new(), format, records: only, types: Vec::new(), key: Vec::new(), complete: look.is_complete(), query: None, stream: None, turned: None, star: None, own_field: String::new(), only: None, since: None, log: None };
    let mut s = Suggestion::default();
    s.questions.extend(only_some(look, found.records.len()));
    let filled = extend::filled_by(p, raw);
    let behind = filled.first().map_or(name, |(n, _)| n.as_str());
    let mut columns = profile(p, behind, &found, &mut s.questions);
    // The query that is there would need another table.
    share(p, behind, &found, &mut columns, &mut s.questions, false);
    for i in 0..columns.len() {
        let taken = |n: &str| t.fields.iter().any(|f| f.name == n) || columns.iter().enumerate().any(|(j, c)| j != i && c.raw == n);
        let raw = free(&columns[i].raw, taken);
        columns[i].raw = raw;
    }
    let read = |file: &str| std::fs::read_to_string(p.root.join(file)).map_err(|e| format!("{file}: {e}"));
    let stored = |c: &Column| if c.month { Type::DATE } else { c.ty };
    let headings = columns.iter().map(|c| format!("\"{}\"", c.heading.trim())).collect::<Vec<_>>().join(", ");
    let fields: Vec<String> = columns.iter().map(|c| format!("{}: {{typ: {}, spalte: {}}}", c.raw, quote(&stored(c).name()), quote(c.heading.trim()))).collect();
    let raw_file = format!("tabellen/{raw}.yaml");
    let old = read(&raw_file)?;
    let Some(text) = extend::add(&old, "felder", &fields, true) else {
        return Err(format!("die Datei hat mehr Spalten als die Tabelle '{raw}', die es schon gibt. Ergänze sie in {raw_file} unter 'felder': {}. Was danach zu tun ist, \
                            zeigt: jssdb app suche PROJEKT SPALTE. Für ein eigenes Modell gib mit --name einen anderen Namen an", fields.join(", ")));
    };
    s.changes.push(Addition { file: raw_file, old, new: text });
    let mut also = String::new();
    if let Some((behind, d)) = filled.first() {
        let own = crate::check::columns(d);
        let (taken, columns): (Vec<&Column>, Vec<&Column>) = columns.iter().partition(|c| own.contains(&c.name));
        let selected: Vec<String> = columns.iter().map(|c| format!("{} AS {}", if c.month { month_number(&c.raw) } else { ident(&c.raw) }, ident(&c.name))).collect();
        let (traits, measures): (Vec<&Column>, Vec<&Column>) = columns.iter().partition(|c| c.is_trait);
        let file = format!("tabellen/{behind}.yaml");
        let old = read(&file)?;
        let mut text = Some(old.clone());
        if !traits.is_empty() {
            let names: Vec<String> = traits.iter().map(|c| c.name.clone()).collect();
            text = text.and_then(|t| extend::add(&t, if d.kind == Kind::State { "felder" } else { "merkmale" }, &names, false));
        }
        if !measures.is_empty() {
            let adds = d.kind == Kind::State && !d.fields.is_empty() && d.fields.iter().all(|f| f.update == Update::Add);
            let entry = |m: &&Column| {
                let total = total_of(&m.name, None).map_or(String::new(), |t| format!(", zusammenfassen: {t}"));
                let (label, unit) = labelled(&m.heading);
                let unit = unit.map_or(String::new(), |u| format!(", einheit: {}", quote(u)));
                let update = if adds { ", aktualisieren: addieren" } else { "" };
                format!("{}: {{typ: {}{update}{total}{unit}, bezeichnung: {}}}", m.name, quote(&m.ty.name()), quote(&shown(label)))
            };
            let entries: Vec<String> = measures.iter().map(entry).collect();
            text = text.and_then(|t| extend::add(&t, "kennzahlen", &entries, true));
        }
        match (text, extend::select(&d.sql.1, &selected)) {
            _ if columns.is_empty() => {}
            (Some(text), Some(sql)) => {
                s.changes.push(Addition { file, old, new: text });
                s.changes.push(Addition { file: d.sql.0.clone(), old: read(&d.sql.0)?, new: sql });
                for t in traits.iter().filter(|t| !p.traits.contains_key(&t.name)) {
                    let more = if t.month { "erlaubt: monate\n" } else { "" };
                    s.files.push((format!("merkmale/{}.yaml", t.name), format!("merkmal: {}\ntyp: {}\nbezeichnung: {}\n{more}", t.name, t.ty.name(), quote(&t.label))));
                }
                also = format!(" und in '{behind}'");
            }
            _ => s.questions.push(format!(
                "In die Tabelle '{behind}' kommen die neuen Spalten noch nicht, weil {} Zeilen zusammenfasst oder sich nicht von selbst ergänzen lässt. \
                 Sollen Berichte sie zeigen? Die Schritte nennt: jssdb app suche PROJEKT SPALTE", d.sql.0)),
        }
        if !taken.is_empty() {
            let names: Vec<&str> = taken.iter().map(|c| c.name.as_str()).collect();
            s.questions.push(format!("'{behind}' hat schon Spalten mit dem Namen {}. Kommen sie dort aus etwas anderem?", names.join(", ")));
        }
    }
    let others: Vec<&str> = filled.iter().skip(1).map(|(n, _)| n.as_str()).collect();
    if !others.is_empty() {
        s.questions.push(format!("Aus '{raw}' entstehen auch {}. Brauchen sie die neuen Spalten?", others.join(", ")));
    }
    if t.file != file && fits(&t.file, file).is_none() {
        s.questions.push(format!("Die Tabelle '{raw}' liest {}, nicht {file}. Lege die neue Datei dort ab, bevor du das Projekt ausführst", t.file));
    }
    s.questions.insert(0, format!(
        "Die Datei hat mehr Spalten als die Tabelle '{raw}', die es schon gibt: {headings}. Ich habe sie dort{also} ergänzt, statt ein zweites Modell anzulegen. Werden alle gebraucht? \
         Lieferungen, die nur noch in der Datenbank stehen, haben sie nicht. Für ein eigenes Modell gib mit --name einen anderen Namen an"));
    Ok(Some(s))
}

/// What a file has to do with SAP HR, if it can be read.
pub fn sap_part(file: &str, look: &Look) -> Option<sap::Part> {
    let (_, _, records) = detect(file, None, look, &mut Vec::new()).ok()?;
    sap::part(&records[0].values)
}

/// The `Rohdaten` whose files have just these headings, perhaps besides the sum of the months, which a proposal leaves out.
fn same_columns<'a>(p: &'a Project, records: &[Record], format: &Format) -> Option<(&'a String, &'a Table)> {
    let names = |but: &[usize]| -> HashSet<&str> {
        let all = records[0].values.iter().enumerate().filter(|(i, _)| !but.contains(i));
        all.map(|(_, h)| h.trim()).filter(|h| !h.is_empty() && *h != SHEET).collect()
    };
    let (there, without) = (names(&[]), names(&month_sums(records, format)));
    p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw && t.origin.is_none()).find(|(_, t)| {
        let turned = |name: &str| t.turn.as_ref().is_some_and(|turn| turn.field == name || turn.value == name);
        let fields = t.fields.iter().filter(|f| !f.from_name && f.heading != SHEET && !turned(&f.name)).map(|f| f.heading.trim());
        let wanted: HashSet<&str> = fields.chain(t.turn.iter().flat_map(|turn| turn.columns.iter().map(|c| c.0.trim()))).collect();
        wanted == there || t.turn.is_some() && wanted == without
    })
}

/// Propose a model for a table of a source.
pub fn suggest_table(p: &Project, name: &str, s: Sample) -> Result<Suggestion, String> {
    let file = format!("abfragen/{name}_roh.sql");
    propose(p, name, &shown(name), |questions| {
        if s.rows.is_empty() && s.table.key.is_empty() {
            return Err("die Tabelle ist leer und hat keinen Primärschlüssel, daraus lässt sich nichts ableiten".into());
        }
        let log = s.log.is_some().then(|| {
            let names: Vec<String> = s.table.columns.iter().map(|c| name_of(&c.0)).collect();
            let free = |name: &'static str, other: &'static str| if names.iter().any(|n| n == name) { other } else { name };
            Marks { number: free("nummer", "aenderung_nummer"), gone: free("geloescht", "aenderung_geloescht"), away: free("weg", "aenderung_weg") }
        });
        if s.log.is_some() && s.table.key.is_empty() {
            return Err("die Tabelle hat keinen Primärschlüssel. Ohne ihn lässt sich nicht vorschlagen, welche Zeile eine Änderung ersetzt".into());
        }
        questions.push(match &s.table.since {
            _ if s.log.is_some() => "Der erste Lauf liest die Tabelle ganz, jeder weitere nur, was in ihr neu, geändert oder gelöscht wurde. Wie oft soll das geschehen? Mit 'alle_sekunden' in zeitplan.yaml geht es alle \
             paar Sekunden. Lädt niemand, hebt die Datenbank ihr Log auf, bis dort die Platte voll ist".into(),
            Some((_, late)) => format!("Jeder Lauf lädt nur, was seit dem letzten dazukam, und schaut {late} Minuten zurück. Kommen Werte noch später an, etwa nach einem Ausfall \
                                        der Verbindung? Dann erhöhe 'ueberlappung'. Was die Quelle nach einer Frist löscht, bleibt hier erhalten"),
            None => "Jeder Lauf liest die Tabelle ganz und übernimmt ihren Stand, auch gelöschte Zeilen. Ist sie groß und \
                        hat sie eine Spalte, die nur wächst, etwa eine Nummer oder eine Änderungszeit? Dann lädt 'neu_ab' nur neue Zeilen".into(),
        });
        let head = s.table.columns.iter().map(|c| c.0.clone()).collect();
        let rows = s.rows.into_iter().map(|r| r.into_iter().map(Option::unwrap_or_default).collect());
        let records = std::iter::once(head).chain(rows).enumerate().map(|(i, values)| Record::new(i + 1, values)).collect();
        Ok(Found {
            raw: match &s.log {
                Some(table) => format!("quelle: {}\naenderungen_von: {}\n", s.source, quote(table)),
                None => format!("quelle: {}\nabfrage: {file}\n", s.source),
            },
            format: Format::default(),
            records,
            types: s.table.columns.iter().map(|c| c.1).collect(),
            key: s.table.key,
            complete: s.complete,
            query: s.log.is_none().then_some((file, s.table.sql)),
            turned: None,
            stream: log.as_ref().map(|_| HashMap::new()),
            folders: Vec::new(),
            star: None,
            own_field: log.as_ref().map_or(String::new(), |l| format!("  {}: {{typ: ja_nein, aus_nachricht: geloescht}}\n", l.gone)),
            only: None,
            since: s.table.since,
            log,
        })
    })
}

/// What a source says about its messages.
pub struct Told {
    /// What the model calls a part of the source.
    pub word: &'static str,
    /// The names of the values that tell one thing from another. `None` if the source cannot know them.
    pub key: Option<Vec<String>>,
    /// Further lines for the table.
    pub lines: String,
    pub questions: Vec<String>,
}

/// A model for the messages of a stream, of which some are here.
pub fn suggest_stream(p: &Project, name: &str, (source, topic): (&str, &str), messages: &[Message], told: Told) -> Result<Suggestion, String> {
    propose(p, name, &shown(name), |questions| {
        let mut sample = stream::sample(messages)?;
        if told.word == "abruf" {
            // Services send everything they have, most of it for programs.
            let empty = |v: &str| ["", "[]", "{}"].contains(&v);
            let link = |v: &str| v.starts_with("https://") || v.starts_with("http://");
            let out = |fits: &dyn Fn(&str) -> bool| (0..sample.columns.len()).filter(|i| sample.rows.iter().all(|r| fits(&r[*i]))).collect::<Vec<_>>();
            let (blank, links) = (out(&empty), out(&|v| empty(v) || link(v)));
            if links.len() < sample.columns.len() {
                let names = |of: &[usize]| of.iter().map(|i| sample.columns[*i].0.as_str()).collect::<Vec<_>>().join(", ");
                let links: Vec<_> = links.into_iter().filter(|i| !blank.contains(i)).collect();
                for (of, what) in [(&blank, "Überall leer"), (&links, "Nur Adressen von Seiten")] {
                    if !of.is_empty() {
                        questions.push(format!("{what} und deshalb weggelassen: {}. Wird davon etwas gebraucht?", names(of)));
                    }
                }
                let gone = [blank, links].concat();
                let keep = |i: usize| !gone.contains(&i);
                let mut at = 0..;
                sample.columns.retain(|_| at.next().is_some_and(keep));
                for r in &mut sample.rows {
                    let mut at = 0..;
                    r.retain(|_| at.next().is_some_and(keep));
                }
            }
        }
        if sample.others > 0 {
            questions.push(format!("{} von {} Nachrichten sehen anders aus als die übrigen und würden aussortiert. Gehören sie dazu?", sample.others, messages.len()));
        }
        questions.extend(told.questions);
        let (of, key) = (told.word, told.key.unwrap_or_default());
        if key.is_empty() {
            questions.push("Soll nur der letzte Stand je Schlüssel gelten, etwa je Auftrag oder je Gerät? Dann mach aus den Bewegungen einen Bestand mit \
                        'reihenfolge: nummer' und nimm 'nummer' in die Umrechnung auf".into());
        }
        let list = sample.list.map_or(String::new(), |l| format!("zeilen_aus: {}\n", quote(&l)));
        let (types, heads): (Vec<_>, Vec<_>) = sample.columns.iter().map(|c| (c.1, c.0.clone())).unzip();
        let about = sample.columns.iter().filter_map(|c| Some((c.0.clone(), c.2?))).collect();
        let records = std::iter::once(heads).chain(sample.rows).enumerate().map(|(i, values)| Record::new(i + 1, values)).collect();
        Ok(Found {
            folders: Vec::new(),
            raw: format!("quelle: {source}\n{of}: {}\n{}{list}", quote(topic), told.lines),
            format: Format::default(),
            records,
            types,
            key,
            complete: false,
            query: None,
            turned: None,
            stream: Some(about),
            star: None,
            own_field: String::new(),
            only: None,
            since: None,
            log: None,
        })
    })
}

/// What is known before the columns are looked at.
struct Found {
    /// The lines of the `Rohdaten` that say where they come from.
    raw: String,
    format: Format,
    records: Vec<Record>,
    /// Those that need no guess, by column.
    types: Vec<Option<Type>>,
    /// The headings of the primary key, if there is one.
    key: Vec<String>,
    complete: bool,
    /// File and text.
    query: Option<(String, String)>,
    turned: Option<Turned>,
    /// For a stream the headings that are no part of the messages, but something about them.
    stream: Option<HashMap<String, &'static str>>,
    /// If the table reads several files: the type of what tells their names apart.
    star: Option<Type>,
    /// Headings that are in the names of folders and not in the file, and which `*` stands for them.
    folders: Vec<(String, usize)>,
    /// A line for a field of the `Rohdaten` that nobody needs in the table.
    own_field: String,
    /// Which rows the table gets.
    only: Option<String>,
    /// See [`Described::since`].
    since: Option<(String, u32)>,
    /// For a table that is followed through its log.
    log: Option<Marks>,
}

/// The names of what the platform adds to a table that is followed. None of its columns has them.
struct Marks {
    number: &'static str,
    gone: &'static str,
    away: &'static str,
}

/// Months that stood side by side. The records have them one below the other already.
struct Turned {
    /// The part of the `Rohdaten` that describes them.
    raw: String,
    /// The fields that the month is made of, and how.
    fields: String,
    sql: String,
    this_year_only: bool,
    /// Whether the month is one like 202701, not only a number from 1 to 12.
    dated: bool,
}

/// Headings of the two columns that a table with months side by side gets instead of them.
const MONTH: &str = "Monat";
const VALUE: &str = "Wert";

/// If a name ends in a year, or in something that begins with one, what is before and that end.
pub fn series(stem: &str) -> Option<(&str, &str)> {
    let digit = |c: char| c.is_ascii_digit();
    let at = stem.char_indices().map(|(i, _)| i).find(|i| {
        let end = &stem[*i..];
        (end.starts_with("19") || end.starts_with("20"))
            && !stem[..*i].ends_with(digit)
            && end.len() >= 4
            && end.chars().take(4).all(digit)
            && !end[4..].starts_with(digit)
            && end.chars().all(|c| digit(c) || matches!(c, '_' | '-' | '.'))
    })?;
    (at > 0).then(|| stem.split_at(at))
}

/// Whether values are numbers that begin at 0 or 1, all with the same text before them, as `RE-0001`.
fn running<'a>(values: impl Iterator<Item = &'a str>) -> bool {
    let (mut before, mut first) = (None, i64::MAX);
    for v in values {
        let (text, number) = v.split_at(v.trim_end_matches(|c: char| c.is_ascii_digit()).len());
        let Ok(n) = number.parse::<i64>() else { return false };
        if *before.get_or_insert(text) != text {
            return false;
        }
        first = first.min(n);
    }
    first <= 1
}

/// The month that a heading names, with a year if there is one.
fn month_of(heading: &str) -> Option<(u32, Option<u32>)> {
    const NAMES: [&[&str]; 12] = [
        &["jan", "januar", "january"], &["feb", "februar", "february"], &["mrz", "mär", "maer", "märz", "maerz", "mar", "march"],
        &["apr", "april"], &["mai", "may"], &["jun", "juni", "june"], &["jul", "juli", "july"], &["aug", "august"],
        &["sep", "sept", "september"], &["okt", "oktober", "oct", "october"], &["nov", "november"], &["dez", "dezember", "dec", "december"],
    ];
    let text = heading.trim().to_lowercase();
    let parts: Vec<&str> = text.split([' ', '.', '-', '/', '_']).filter(|p| !p.is_empty()).collect();
    let named = |p: &str| NAMES.iter().position(|n| n.contains(&p)).map(|i| i as u32 + 1);
    let number = |p: &str| p.parse::<u32>().ok().filter(|n| p.len() == 2 && (1..=12).contains(n));
    let year = |p: &str| p.parse::<u32>().ok().filter(|_| p.len() == 4 && (p.starts_with("19") || p.starts_with("20")));
    match parts[..] {
        [m] => named(m).map(|m| (m, None)),
        [a, b] => match (named(a).or(number(a)), year(b), year(a), named(b).or(number(b))) {
            (Some(m), Some(y), ..) | (_, _, Some(y), Some(m)) => Some((m, Some(y))),
            _ => None,
        },
        _ => None,
    }
}

/// The columns with the sum of the months beside them. In rows with one month each it would count as often.
fn month_sums(records: &[Record], format: &Format) -> Vec<usize> {
    let Some((head, rows)) = records.split_first() else { return Vec::new() };
    let months: Vec<usize> = (0..head.values.len()).filter(|i| month_of(&head.values[*i]).is_some()).collect();
    let number = |r: &Record, i: usize| match r.values[i].trim() {
        "" => Some(0.0),
        v => plain_number(v, format.decimal)?.parse::<f64>().ok(),
    };
    let is_sum = |i: &usize| {
        let mut any = false;
        rows.iter().all(|r| {
            let (Some(sum), Some(all)) = (number(r, *i), months.iter().map(|m| number(r, *m)).sum::<Option<f64>>()) else { return false };
            any |= sum != 0.0;
            // Each month may be rounded.
            (sum - all).abs() <= 0.005 * (months.len() + 1) as f64 + sum.abs() * 1e-9
        }) && any
    };
    if months.len() < 3 { Vec::new() } else { (0..head.values.len()).filter(|i| !months.contains(i)).filter(is_sum).collect() }
}

/// Put months that stand side by side one below the other, if there are at least three of them.
fn turn(records: &mut Vec<Record>, format: &Format, year: Option<&str>, only_year: bool, questions: &mut Vec<String>) -> Option<Turned> {
    let head = records.first()?.values.clone();
    let months: Vec<(usize, u32, Option<u32>)> = head.iter().enumerate().filter_map(|(i, h)| month_of(h).map(|(m, y)| (i, m, y))).collect();
    let mut different: Vec<_> = months.iter().map(|m| (m.2, m.1)).collect();
    different.sort_unstable();
    different.dedup();
    let with_year = months.iter().filter(|m| m.2.is_some()).count();
    let taken = head.iter().any(|h| [MONTH, VALUE].contains(&h.trim()) || ["monat", "jahr", "monat_nr", "wert"].contains(&name_of(h).as_str()));
    if months.len() < 3 || different.len() < months.len() || with_year != 0 && with_year != months.len() || taken {
        return None;
    }
    let is_month = |i: usize| months.iter().any(|m| m.0 == i);
    let (sums, others): (Vec<usize>, Vec<usize>) = {
        let sums = month_sums(records, format);
        (0..head.len()).filter(|i| !is_month(*i)).partition(|i| sums.contains(i))
    };
    if others.is_empty() {
        return None;
    }
    for i in sums {
        questions.push(format!("Die Spalte \"{}\" ist die Summe der Monate. Ich lasse sie weg, denn sonst zählte sie in jedem Monat mit, und Berichte rechnen die Summe selbst. \
                                Stimmt das?", head[i].trim()));
    }
    let named_year = year.and_then(|y| y.parse::<u32>().ok());
    // What the file says about each month, and which month it is altogether.
    let from_name = with_year == 0 && only_year;
    let code = |m: u32, y: Option<u32>| y.or(named_year).map_or(m, |y| y * 100 + m);
    let said = |m: u32, y: Option<u32>| if from_name { m } else { code(m, y) };
    let list: Vec<_> = months.iter().map(|(i, m, y)| format!("{}: {}", quote(head[*i].trim()), said(*m, *y))).collect();
    let mut out = vec![Record::new(records[0].line, others.iter().map(|i| head[*i].clone()).chain([MONTH.into(), VALUE.into()]).collect())];
    for r in &records[1..] {
        for (i, m, y) in &months {
            let values = others.iter().map(|i| r.values[*i].clone()).chain([code(*m, *y).to_string(), r.values[*i].clone()]).collect();
            out.push(Record::new(r.line, values));
        }
    }
    *records = out;
    questions.push(match (with_year > 0, named_year) {
        (true, _) => "Die Monate stehen nebeneinander. Beim Laden werden daraus Zeilen, eine je Monat. Stimmt das?".into(),
        (_, Some(y)) => format!("Die Monate stehen nebeneinander. Beim Laden werden daraus Zeilen, eine je Monat. Das Jahr {y} kommt aus dem Namen der Datei. Stimmt das?"),
        _ => "Die Monate stehen nebeneinander. Beim Laden werden daraus Zeilen, eine je Monat. Zu welchem Jahr gehören sie? Ohne Antwort ist \
              'monat' nur eine Zahl von 1 bis 12. Mit dem Jahr im Namen der Datei, etwa kosten_2027.csv, erkenne ich es selbst".into(),
    });
    let field = if from_name { "monat_nr" } else { "monat" };
    Some(Turned {
        raw: format!("spalten_zu_zeilen:\n  feld: {field}\n  wert: wert\n  spalten: {{{}}}\n", list.join(", ")),
        fields: if from_name { "  jahr: {typ: ganzzahl, aus_dateiname: ja}\n  monat_nr: ganzzahl\n".into() } else { "  monat: ganzzahl\n".into() },
        sql: if from_name { "\"jahr\" * 100 + \"monat_nr\"".into() } else { "\"monat\"".into() },
        dated: with_year > 0 || only_year || named_year.is_some(),
        this_year_only: with_year == 0 && !only_year && named_year.is_some(),
    })
}

/// The table with the deliveries of another one.
pub fn raw_table(name: &str) -> String {
    format!("{name}_roh")
}

/// Whether a proposal can have this name.
pub fn check_new(p: &Project, name: &str) -> Result<(), String> {
    if !is_name(name) || name.len() > 40 {
        return Err(format!("'{name}' geht nicht als Name: höchstens 40 Kleinbuchstaben, Ziffern und _, zuerst ein Buchstabe"));
    }
    let taken = |n: &String| p.tables.contains_key(n) || p.views.contains_key(n) || p.reports.contains_key(n);
    if let Some(t) = [name.to_string(), raw_table(name), format!("{name}_sicht")].iter().find(|n| taken(n)) {
        return Err(format!("'{t}' gibt es im Projekt schon. Gib mit --name einen anderen Namen an"));
    }
    Ok(())
}

fn propose(p: &Project, name: &str, title: &str, find: impl FnOnce(&mut Vec<String>) -> Result<Found, String>) -> Result<Suggestion, String> {
    check_new(p, name)?;
    let raw_table = raw_table(name);
    let view = format!("{name}_sicht");
    let mut s = Suggestion::default();
    let mut found = find(&mut s.questions)?;
    let from_database = found.query.is_some();
    let whole_number = |i: usize| match found.types.get(i).copied().flatten() {
        Some(t) => t == Type::INTEGER || matches!(t.meaning, Meaning::Date | Meaning::Timestamp),
        None => guess(&filled(&found.records, i), &found.format) == Type::INTEGER,
    };
    // Changes need a key, or nobody can say what they change.
    let number = found.log.as_ref().map_or("nummer", |l| l.number);
    let away = found.log.as_ref().map_or("weg", |l| l.away);
    let changes = if let Some(l) = &found.log {
        Some(changes::Changes { columns: Vec::new(), gone: format!("\"{}\"", l.gone), only: None, since: None, questions: Vec::new() })
    } else if found.key.is_empty() || found.turned.is_some() { None } else { changes::find(&found.records, whole_number) };
    let mut told = String::new();
    if let Some(c) = &changes {
        for (heading, field, ty) in &c.columns {
            let at = found.records[0].values.iter().position(|h| h.trim() == heading).unwrap_or(0);
            let own = found.types.get(at).copied().flatten().unwrap_or(Type::INTEGER).name();
            let _ = writeln!(told, "  {field}: {{typ: {}, spalte: {}}}", quote(if ty.is_empty() { &own } else { ty }), quote(heading));
            found.records.iter_mut().for_each(|r| _ = r.values.remove(at));
            if at < found.types.len() {
                found.types.remove(at);
            }
            found.key.retain(|k| k.trim() != heading);
        }
        if let Some(since) = c.since {
            found.raw.push_str(&format!("neu_ab: {since}\n"));
        }
        // What is said about copies does not hold for them.
        if found.query.is_some() && c.since.is_some() {
            s.questions.clear();
        }
        s.questions.extend(c.questions.iter().cloned());
    }
    let known = sap::fields(&found.records[0].values);
    found.types.resize(known.len(), None);
    for (ty, known) in found.types.iter_mut().zip(&known) {
        match known {
            // Databases of SAP keep dates as texts.
            Some((_, None)) if *ty == Some(Type::TEXT) => *ty = None,
            Some((_, Some(text))) => *ty = Some(*text),
            _ => {}
        }
    }
    let part = sap::part(&found.records[0].values);
    let mut columns = profile(p, name, &found, &mut s.questions);
    let in_folder = |c: &Column| found.folders.iter().any(|f| f.0 == c.heading);
    columns.iter_mut().filter(|c| in_folder(c)).for_each(|c| c.is_trait = true);
    // Long numbers that all stand in another column too are no amounts.
    for i in 0..columns.len() {
        let values = |i: usize| filled(&found.records, i).into_iter().map(str::trim).collect::<HashSet<_>>();
        let like = |c: &Column| found.turned.is_none() && c.ty == Type::INTEGER && !c.month;
        if like(&columns[i]) && !columns[i].is_trait && columns[i].distinct > 1 && !is_measure(p, &columns[i].name) {
            let own = values(i);
            let known = |j: usize| columns[j].is_trait && like(&columns[j]) && own.is_subset(&values(j));
            columns[i].is_trait = own.iter().all(|v| v.len() >= 4) && (0..columns.len()).any(known);
        }
    }
    // Months side by side are not rows of the file.
    let whole = part.is_none() && found.turned.is_none();
    let lines = || found.records[1..].iter().map(|r| &r.values[..]).collect::<Vec<_>>();
    let typed = whole.then(|| relations::Rows { columns: &columns, rows: lines(), valid: None }.typed()).flatten();
    if let Some(t) = typed.as_ref().filter(|t| !t.sure) {
        s.questions.push(format!("Verbindet jede Zeile ein Ding aus \"{}\" mit einem aus \"{}\", und nennen \"{}\" und \"{}\" deren Typen? Dann lohnt eine Sicht über die ganze Kette",
            columns[t.from.1].heading.trim(), columns[t.to.1].heading.trim(), columns[t.from.0].heading.trim(), columns[t.to.0].heading.trim()));
    }
    let typed = typed.filter(|t| t.sure);
    // Any object can stand there, so the values say nothing.
    if !matches!(part, Some(sap::Part::Objects | sap::Part::Relations)) && typed.is_none() {
        share(p, name, &found, &mut columns, &mut s.questions, found.stream.is_none());
    }
    if let Some(c) = columns.iter().find(|c| columns.iter().filter(|o| o.heading == c.heading).count() > 1) {
        return Err(format!("die Überschrift \"{}\" kommt mehrfach vor oder ist leer", c.heading));
    }
    if !columns.iter().any(|c| c.is_trait) {
        let Some(i) = columns.iter().position(|c| c.ty != Type::FLOAT) else {
            return Err("alle Spalten sind Gleitkommazahlen, daraus lässt sich kein Merkmal ableiten".into());
        };
        // Another table may have an amount of this name.
        if is_measure(p, &columns[i].name) {
            let taken = |n: &str| columns.iter().any(|c| c.name == n) || p.traits.contains_key(n) || is_measure(p, n);
            columns[i].name = free(&format!("{name}_{}", columns[i].name), taken);
        }
        let c = &mut columns[i];
        c.is_trait = true;
        s.questions.push(format!("Keine Spalte sieht nach einem Merkmal aus. Ich nehme '{}'. Stimmt das?", c.name));
    }
    if let Some(q) = spelled_twice(&columns, &found.records) {
        s.questions.push(q);
    }
    let valid = validity(&columns);
    let traits: Vec<&Column> = columns.iter().filter(|c| c.is_trait).collect();
    let measures: Vec<&Column> = columns.iter().filter(|c| !c.is_trait).collect();

    // A trait that another one determines belongs to it: the name of a product to its number.
    let determined = |i: usize| {
        traits.iter().enumerate().any(|(j, a)| {
            // Dates and answers determine others only by chance.
            let can = i != j && !a.nulls && a.ty.meaning == Meaning::Plain && a.ty != Type::BOOL;
            can && determines(a, traits[i]) && (j < i || traits[i].nulls || !determines(traits[i], a))
        })
    };
    let (mut key, mut attributes) = (Vec::new(), Vec::new());
    for (i, t) in traits.iter().enumerate() {
        let belongs = if found.key.is_empty() { t.nulls || determined(i) } else { !found.key.contains(&t.heading) };
        if belongs { attributes.push(*t) } else { key.push(*t) }
    }
    // If the first numbers of a file, such as order and position, are unique, they are the whole
    // key. With the product in it as well, a corrected line would count beside the wrong one.
    if found.key.is_empty() && unique(&key) {
        let numbers = key.iter().take_while(|t| names_something(&t.raw) || names_year(&t.raw)).count();
        if let Some(n) = (1..=numbers.min(key.len())).find(|n| unique(&key[..*n])) {
            attributes.extend(key.drain(n..));
        }
    }
    // One thing can have several relations, even if it has none yet.
    let related: Vec<&str> = match (&typed, part) {
        (Some(t), _) => [t.from.0, t.from.1].iter().chain(&t.kinds).chain([&t.to.0, &t.to.1]).map(|c| columns[*c].raw.as_str()).collect(),
        (_, Some(sap::Part::Relations)) => sap::RELATION.to_vec(),
        _ => Vec::new(),
    };
    if typed.is_some() && found.key.is_empty() {
        let (a, b) = traits.iter().copied().partition(|t: &&Column| related.contains(&t.raw.as_str()));
        (key, attributes) = (a, b);
    }
    // Rows that hold for a time: what they are about, and the first day. The same may come again later.
    let mut gilt = None;
    if let Some((from, to, sure)) = valid {
        let (from, to) = (&columns[from], &columns[to]);
        let (mut about, mut rest): (Vec<&Column>, Vec<&Column>) = (Vec::new(), Vec::new());
        for t in traits.iter().filter(|t| ![&from.name, &to.name].contains(&&t.name)) {
            let in_key = match () {
                _ if !related.is_empty() && (part.is_some() || found.key.is_empty()) => related.contains(&t.raw.as_str()),
                _ if !found.key.is_empty() => found.key.contains(&t.heading),
                _ => !t.nulls && t.distinct > 1,
            };
            if in_key { about.push(*t) } else { rest.push(*t) }
        }
        let holds = |about: &[&Column]| unique(&[about, &[from][..]].concat());
        if related.is_empty() && found.key.is_empty()
            && let Some(n) = (1..=about.len()).find(|n| holds(&about[..*n]))
        {
            rest.extend(about.drain(n..));
        }
        if sure && !about.is_empty() && (holds(&about) || !found.key.is_empty()) {
            let order = |c: &&Column| columns.iter().position(|o| o.name == c.name);
            rest.sort_by_key(order);
            key = [about, vec![from]].concat();
            attributes = [vec![to], rest].concat();
            gilt = Some((from, to));
        } else {
            s.questions.push(format!(
                "Gilt eine Zeile nur von '{0}' bis '{1}', sodass Berichte sie an anderen Tagen nicht zeigen sollen? Dann ergänze tabellen/{name}.yaml um 'gilt: {{von: {0}, bis: {1}}}'. '{0}' gehört dann in den 'schluessel' und '{1}' in die 'felder'", from.name, to.name));
        }
    }
    // In the one file that was looked at they are all the same.
    let (folders, others): (Vec<&Column>, Vec<&Column>) = attributes.into_iter().partition(|c| in_folder(c));
    key.extend(folders);
    let attributes = others;
    let kind = if (found.stream.is_none() || !found.key.is_empty()) && !key.is_empty() && (!found.key.is_empty() || unique(&key)) { Kind::State } else { Kind::Movements };
    let names = |c: &[&Column]| c.iter().flat_map(|c| std::iter::once(c.name.clone()).chain(c.through.as_ref().and_then(|t| t.beside.clone()))).collect::<Vec<_>>();

    // Reports by month are what most people want first.
    let date = traits.iter().find(|t| matches!(t.ty.meaning, Meaning::Date | Meaning::Timestamp));
    let month_free = p.traits.get("monat").is_none_or(|t| t.ty == Type::INTEGER) && !is_measure(p, "monat");
    let month = date.filter(|_| gilt.is_none() && month_free && !measures.is_empty() && !columns.iter().any(|c| c.name == "monat" || c.raw == "monat"));

    // Running numbers may begin again in the next file, and would replace rows of this one.
    let restarts = found.star.filter(|_| {
        let plain = kind == Kind::State && gilt.is_none() && found.turned.is_none() && !key.is_empty() && !key[0].month;
        plain && columns.iter().position(|c| c.name == key[0].name).is_some_and(|i| running(found.records[1..].iter().map(|r| r.values[i].trim())))
    }).map(|ty| {
        let used = |n: &str| columns.iter().any(|c| c.name == n || c.raw == n) || p.traits.get(n).is_some_and(|t| t.ty != ty) || is_measure(p, n);
        (free(if ty == Type::INTEGER { "dateijahr" } else { "dateizeitraum" }, used), ty)
    });
    // Without figures and days, it is rather a list of things that each file has again.
    let events = !measures.is_empty() || attributes.iter().any(|a| matches!(a.ty.meaning, Meaning::Date | Meaning::Timestamp));
    if let Some((field, ty)) = restarts.as_ref().filter(|_| !events) {
        s.questions.push(format!(
            "Die Nummern in '{0}' beginnen bei 1. Meint die nächste Datei mit denselben Nummern dasselbe? Wenn nicht, würde sie die alten Zeilen ersetzen. Ergänze dann \
             '{field}: {{typ: {1}, aus_dateiname: ja}}' in tabellen/{raw_table}.yaml und nimm '{field}' in den 'schluessel' und in die Umrechnung auf", key[0].name, ty.name()));
    }
    let restarts = restarts.filter(|_| events);

    // A table that only says more about one trait holds its master data.
    // With numbers in it, only a name beside each thing says that this is no list of orders.
    let named = || gilt.is_none() && !p.traits.contains_key(&key[0].name) && attributes.iter().any(|a| needs_owner(&a.raw) && a.distinct * 2 > key[0].distinct);
    let described = measures.iter().all(|m| describes(&m.name)) && (measures.is_empty() || gilt.is_none() && date.is_none());
    let master = (restarts.is_none() && kind == Kind::State && key.len() == 1 + usize::from(gilt.is_some()) && (described || named()) && attributes.len() > usize::from(gilt.is_some())).then(|| {
        // A name is rarely shared. What many have in common is a group.
        let names = attributes.iter().filter(|a| a.ty == Type::TEXT && a.distinct * 2 > key[0].distinct);
        // What has Stammdaten itself is something else that belongs to it.
        let names = names.filter(|a| p.traits.get(&a.name).is_none_or(|t| t.master.is_none()));
        let first = |raw: &dyn Fn(&str) -> bool| names.clone().find(|a| raw(&a.raw));
        let text = first(&|n| n == "nachname").or(first(&needs_owner)).or(names.clone().rev().max_by_key(|a| a.distinct));
        let text = text.map_or(String::new(), |t| format!("text: {}\n", t.name));
        (key[0], format!("stammdaten: {name}\n{text}"))
    });
    let amount = product(&measures).filter(|_| whole && master.is_none() && gilt.is_none()).map(|(count, price)| {
        let used = |n: &str| columns.iter().any(|c| c.name == n || c.raw == n) || p.traits.contains_key(n) || is_measure(p, n);
        let field = free(if used("betrag") { format!("{name}_betrag") } else { "betrag".into() }.as_str(), used);
        let places = |c: &Column| if let Meaning::Decimal(scale) = c.ty.meaning { scale } else { 0 };
        let ty = if [count, price].iter().any(|c| c.ty == Type::FLOAT) { Type::FLOAT } else { Type::decimal(places(count) + places(price)) };
        (field, count, price, ty)
    });
    let mut belongs = None;
    if let Some((of, lines)) = master.as_ref().filter(|(of, _)| p.traits.contains_key(&of.name)) {
        let own: Vec<&str> = attributes.iter().filter(|a| gilt.is_none_or(|(_, to)| to.name != a.name)).map(|a| a.name.as_str()).collect();
        let (changes, question) = describe_more(p, &of.name, name, lines, &own, gilt.is_some());
        belongs = (!changes.is_empty()).then(|| question.clone());
        s.changes.extend(changes);
        s.questions.push(question);
    }
    let months = |t: &Column| t.heading == MONTH && t.ty == Type::INTEGER && found.turned.as_ref().is_some_and(|f| f.dated);
    for t in &traits {
        if !p.traits.contains_key(&t.name) {
            let more = if t.month || months(t) { "erlaubt: monate\n" } else { "" };
            let more = master.as_ref().filter(|(of, _)| of.name == t.name).map_or(more, |(_, lines)| lines);
            let text = format!("merkmal: {}\ntyp: {}\nbezeichnung: {}\n{more}", t.name, t.ty.name(), quote(&t.label));
            s.files.push((format!("merkmale/{}.yaml", t.name), text));
        }
    }
    if month.is_some() && !p.traits.contains_key("monat") {
        s.files.push(("merkmale/monat.yaml".into(), "merkmal: monat\ntyp: ganzzahl\nbezeichnung: \"Monat (JJJJMM)\"\nerlaubt: monate\n".into()));
    }
    // What follows from the month, so that a report can show it too.
    let new_month = month.map(|_| "monat").or(traits.iter().find(|t| months(t)).map(|t| t.name.as_str())).filter(|m| !p.traits.contains_key(*m));
    for (part, label) in [("jahr", "Jahr"), ("quartal", "Quartal (JJJJQ)")] {
        let used = p.traits.contains_key(part) || p.hierarchies.contains_key(part) || is_measure(p, part) || columns.iter().any(|c| c.name == part);
        if let Some(m) = new_month.filter(|_| !used) {
            s.files.push((format!("merkmale/{part}.yaml"), format!("merkmal: {part}\nbezeichnung: \"{label}\"\nzeit: {{aus: {m}, teil: {part}}}\n")));
        }
    }

    let mut raw = format!("tabelle: {raw_table}\nart: rohdaten\n{}", found.raw);
    if let Some(t) = &found.turned {
        raw.push_str(&t.raw);
    }
    if gilt.is_some() && found.query.is_none() {
        if part.is_some() {
            raw.push_str("lieferung: vollstaendig\n");
            s.questions.push("Ich nehme an, dass jede neue Datei wieder alles enthält und die vorige ersetzt. Stimmt das? Enthält sie nur Änderungen, dann lösche die Zeile \
                              'lieferung: vollstaendig'".into());
        } else {
            s.questions.push(format!("Enthält jede neue Datei wieder alles? Dann ergänze tabellen/{raw_table}.yaml um 'lieferung: vollstaendig', sonst bleiben \
                                      gelöschte Zeilen stehen"));
        }
    }
    if let Some((heading, late)) = &found.since && let Some(c) = columns.iter().find(|c| c.heading == *heading) {
        let _ = writeln!(raw, "neu_ab: {}\nueberlappung: {late}", c.raw);
    }
    raw.push_str("felder:\n");
    if let Some((field, ty)) = &restarts {
        let _ = writeln!(raw, "  {field}: {{typ: {}, aus_dateiname: ja}}", ty.name());
        if !p.traits.contains_key(field) {
            let label = if *ty == Type::INTEGER { "Jahr der Datei" } else { "Zeitraum der Datei" };
            s.files.push((format!("merkmale/{field}.yaml"), format!("merkmal: {field}\ntyp: {}\nbezeichnung: {label}\n", ty.name())));
        }
        s.questions.push(format!(
            "Die Nummern in '{}' beginnen bei 1. Beginnen sie in der nächsten Datei wieder bei 1? Dann würde diese die alten Zeilen ersetzen. Deshalb gehört '{field}' aus dem \
             Namen der Datei mit zum Schlüssel. Es schadet nicht, wenn sie weiterzählen. Nur wenn spätere Dateien Zeilen aus früheren berichtigen, muss es aus dem \
             'schluessel' heraus", key[0].name));
    }
    for c in &columns {
        if let Some(t) = &found.turned {
            match c.heading.as_str() {
                MONTH => {
                    raw.push_str(&t.fields);
                    continue;
                }
                VALUE => {
                    let _ = writeln!(raw, "  wert: {}", quote(&c.ty.name()));
                    continue;
                }
                _ => {}
            }
        }
        if let Some(about) = found.stream.as_ref().and_then(|a| a.get(&c.heading)) {
            let _ = writeln!(raw, "  {}: {{typ: {}, aus_nachricht: {about}}}", c.raw, quote(&c.ty.name()));
            continue;
        }
        if let Some((_, number)) = found.folders.iter().find(|f| f.0 == c.heading) {
            let _ = writeln!(raw, "  {}: {{typ: {}, aus_dateiname: {number}}}", c.raw, quote(&c.ty.name()));
            continue;
        }
        if c.heading == SHEET {
            let _ = writeln!(raw, "  {}: {{typ: {}, aus_blatt: ja}}", c.raw, quote(&c.ty.name()));
            continue;
        }
        // A flow map ends a plain scalar at a comma.
        let _ = writeln!(raw, "  {}: {{typ: {}, spalte: {}}}", c.raw, quote(&if c.month { Type::DATE } else { c.ty }.name()), quote(c.heading.trim()));
    }
    if found.stream.is_some() && !columns.iter().any(|c| c.raw == number) {
        let _ = writeln!(raw, "  {number}: {{typ: ganzzahl, aus_nachricht: nummer}}");
    }
    raw.push_str(&told);
    raw.push_str(&found.own_field);
    s.files.push((format!("tabellen/{raw_table}.yaml"), raw));

    s.files.extend(found.query);

    let names_of: Vec<&str> = columns.iter().map(|c| c.raw.as_str()).collect();
    let mut rows = sap::Rows::new(&names_of, found.records[1..].iter().map(|r| &r.values[..]));
    if part == Some(sap::Part::Objects) && let Some(m) = sap::objects(p, &raw_table, &mut rows) {
        // Its columns become those of other tables.
        s.files.retain(|f| !f.0.starts_with("merkmale/"));
        s.files.extend(m.files);
        s.questions.extend(m.questions);
        return Ok(s);
    }
    let sql_file = format!("umrechnungen/{name}.sql");
    let (mut key_names, mut more) = (names(&key), names(&attributes));
    key_names.splice(0..0, restarts.iter().map(|r| r.0.clone()));
    more.extend(month.map(|_| "monat".to_string()));
    let list_of = |n: &[String]| list(&n.iter().map(String::as_str).collect::<Vec<_>>());
    let mut table = format!("tabelle: {name}\n");
    if kind == Kind::State {
        let _ = write!(table, "art: bestand\nschluessel: {}\n", list_of(&key_names));
        if !more.is_empty() {
            let _ = writeln!(table, "felder: {}", list_of(&more));
        }
        if found.stream.is_some() {
            let _ = writeln!(table, "reihenfolge: {number}");
        }
        if changes.is_some() {
            let _ = writeln!(table, "geloescht: {away}");
        }
    } else {
        let _ = write!(table, "art: bewegungen\nmerkmale: {}\n", list_of(&[key_names.clone(), more].concat()));
    }
    if let Some((from, to)) = gilt {
        let _ = writeln!(table, "gilt: {{von: {}, bis: {}}}", from.name, to.name);
    }
    if !measures.is_empty() {
        table.push_str("kennzahlen:\n");
    } else if kind == Kind::Movements {
        table.push_str("kennzahlen: {}\n");
    }
    let over = date.filter(|_| gilt.is_none()).map(|d| d.name.as_str()).or(traits.iter().find(|t| months(t)).map(|t| t.name.as_str()));
    let mut folded = Vec::new();
    // Counted on a day, not on the days since the last one.
    let counted = columns.iter().any(|c| c.raw == Course::DAY && c.ty == Type::DATE);
    for m in &measures {
        // What is measured again and again is rather a state, such as a pressure, than an amount.
        let mean = || (found.since.is_some() && m.ty == Type::FLOAT).then(|| "durchschnitt".to_string());
        let guessed = total_of(&m.name, over).is_none().then(mean).flatten();
        // What stood once beside all months is there in each of them now.
        let beside = found.turned.is_some() && m.heading != VALUE;
        let once = || traits.iter().find(|t| beside && t.heading == MONTH).map(|t| format!("{{letzter: {}}}", t.name));
        if beside {
            s.questions.push(format!("Die Spalte \"{}\" steht neben den Monaten und gilt für alle zusammen. Deshalb zählt '{}' über mehrere Monate nur einmal, und zwar die \
                                      des letzten Monats. Stimmt das, oder soll die Spalte weg?", m.heading.trim(), m.name));
        }
        let total = once().or_else(|| total_of(&m.name, over)).or(guessed).or(over.filter(|_| counted).map(|o| format!("{{letzter: {o}}}"))).filter(|_| m.ty.is_number());
        folded.extend(total.iter().map(|t| (m.name.as_str(), t.clone())));
        let total = total.map_or(String::new(), |t| format!(", zusammenfassen: {t}"));
        let update = if kind == Kind::State { ", aktualisieren: ueberschreiben" } else { "" };
        let (label, unit) = labelled(&m.heading);
        let unit = unit.map_or(String::new(), |u| format!(", einheit: {}", quote(u)));
        let _ = writeln!(table, "  {}: {{typ: {}{update}{total}{unit}, bezeichnung: {}}}", m.name, quote(&m.ty.name()), quote(&shown(label)));
    }
    if let Some((field, count, price, ty)) = &amount {
        let update = if kind == Kind::State { ", aktualisieren: ueberschreiben" } else { "" };
        let unit = labelled(&price.heading).1.map_or(String::new(), |u| format!(", einheit: {}", quote(u)));
        let _ = writeln!(table, "  {field}: {{typ: {}{update}{unit}, bezeichnung: Betrag}}", quote(&ty.name()));
        s.questions.push(format!("Ich habe die Kennzahl '{field}' ergänzt: {} mal {}. Stimmt das, auch bei Rabatten, Steuern und Rückgaben? Gib ihr den Namen, den ihr benutzt, etwa Umsatz, mit 'bezeichnung' in tabellen/{name}.yaml", count.name, price.name));
    }
    let through: Vec<(&Column, &Through)> = columns.iter().filter_map(|c| Some((c, c.through.as_ref()?))).collect();
    if !through.is_empty() {
        table.push_str("regeln:\n");
        through.iter().for_each(|(_, t)| table.push_str(&t.rule()));
    }
    for (c, of, beside) in through.iter().filter_map(|(c, t)| Some((c, &t.of, t.beside.as_ref()?))).filter(|(_, _, b)| !p.traits.contains_key(*b)) {
        s.files.push((format!("merkmale/{beside}.yaml"), format!("merkmal: {beside}\ntyp: text\nbezeichnung: {}\nnennt: {of}\n", quote(&format!("{} laut Datei", c.label)))));
    }
    let _ = writeln!(table, "aus: {sql_file}");
    s.files.push((format!("tabellen/{name}.yaml"), table));

    let mut select: Vec<String> = restarts.iter().map(|r| format!("  {}", ident(&r.0))).collect();
    for c in &columns {
        if let Some(t) = found.turned.as_ref().filter(|_| c.heading == MONTH) {
            select.push(format!("  {} AS {}", t.sql, ident(&c.name)));
            continue;
        }
        if c.month {
            select.push(format!("  {} AS {}", month_number(&c.raw), ident(&c.name)));
            continue;
        }
        if let Some(t) = &c.through {
            select.push(format!("  {} AS {}", t.value(&c.raw), ident(&c.name)));
            select.extend(t.beside.as_ref().map(|b| format!("  {} AS {}", ident(&c.raw), ident(b))));
            continue;
        }
        // A tag that a point does not have is the same as an empty one there.
        if found.since.is_some() && kind == Kind::State && c.ty == Type::TEXT && key.iter().any(|k| k.name == c.name) {
            select.push(format!("  COALESCE({}, '') AS {}", ident(&c.raw), ident(&c.name)));
            continue;
        }
        let alias = if c.raw == c.name { String::new() } else { format!(" AS {}", ident(&c.name)) };
        select.push(format!("  {}{alias}", ident(&c.raw)));
    }
    if let Some((field, count, price, _)) = &amount {
        select.push(format!("  {} * {} AS {}", ident(&count.raw), ident(&price.raw), ident(field)));
    }
    if let Some(d) = month {
        select.push(format!("  {} AS \"monat\"", month_number(&d.raw)));
    }
    if kind == Kind::State && found.stream.is_some() {
        select.push(format!("  \"{number}\""));
    }
    if let Some(c) = &changes {
        select.push(format!("  {} AS \"{away}\"", c.gone));
    }
    let more = (part == Some(sap::Part::Relations) && gilt.is_some()).then(|| sap::relations(p, name, &mut rows));
    let only = more.as_ref().filter(|m| !m.only.is_empty()).map(|m| m.only.join(" AND "));
    let only = [only.or(changes.and_then(|c| c.only)), found.only.clone()].into_iter().flatten().map(|o| format!("({o})")).reduce(|a, b| format!("{a} AND {b}"));
    let only = only.map(|o| if o.contains(") AND (") { o } else { o[1..o.len() - 1].to_string() }).map_or(String::new(), |o| format!("WHERE {o}\n"));
    let joins: String = through.iter().map(|(c, t)| t.join(&c.raw) + "\n").collect();
    s.files.push((sql_file, format!("SELECT\n{}\nFROM {}\n{joins}{only}", select.join(",\n"), ident(&raw_table))));
    if let Some(m) = more {
        let new = m.files.into_iter().filter(|f| !s.files.iter().any(|o| o.0 == f.0)).collect::<Vec<_>>();
        s.files.extend(new);
        s.questions.extend(m.questions);
        return Ok(s);
    }
    let rows = relations::Rows {
        columns: &columns,
        rows: lines(),
        valid: gilt.and_then(|(a, b)| Some((columns.iter().position(|c| c.name == a.name)?, columns.iter().position(|c| c.name == b.name)?))),
    };
    if let Some(t) = typed.filter(|_| kind == Kind::State) {
        let m = relations::typed(p, name, &rows, &t);
        s.files.extend(m.files);
        s.questions.extend(m.questions);
        if gilt.is_some() {
            s.questions.push(format!("Eine Beziehung gilt von '{}' bis '{}'. Berichte zeigen nur, was am Stichtag gilt. Stimmt das?", key[key.len() - 1].name, attributes[0].name));
        }
        return Ok(s);
    }
    let mut tree = None;
    if whole && kind == Kind::State && let Some(t) = rows.tree() {
        let m = relations::tree(p, name, &rows, &t);
        s.files.extend(m.files);
        s.questions.extend(m.questions);
        tree = m.tree;
    }
    if let Some(question) = belongs {
        if !measures.is_empty() {
            let own: Vec<_> = measures.iter().map(|m| m.name.as_str()).collect();
            s.questions.push(format!("Die Zahlen dieser Datei ({}) zeigt noch kein Bericht. Sollen sie in einen? Dann braucht er eine Sicht mit 'vereint: [{name}]'", own.join(", ")));
        }
        // Every view with the Merkmal has its columns now.
        return Ok(with_alternative(s, &question));
    }
    // Whatever is counted by these things brings a view that knows all of it.
    if let Some((of, _)) = master.as_ref().filter(|_| described && tree.is_none() && gilt.is_none() && part.is_none()) {
        s.questions.push(format!(
            "Eine Zeile ist eindeutig durch: {0}. Kommt sie noch einmal, ersetzt sie die alte. Stimmt das?", key_names.join(", ")));
        s.questions.push(format!(
            "Die Datei ist eine Liste, die '{0}' beschreibt. Jeder Bericht mit '{0}' kennt ihre Spalten, sobald es Dateien gibt, in denen etwas gezählt wird, etwa Aufträge oder Buchungen. \
             Soll es Berichte über die Liste selbst geben? Dann braucht es eine Sicht mit 'vereint: [{name}]'", of.name));
        return Ok(s);
    }
    // Levels only say more about relations.
    if part != Some(sap::Part::Levels) {
        s.files.push((format!("sichten/{view}.yaml"), format!("sicht: {view}\nvereint: [{name}]\n")));
    }

    if !found.complete && found.key.is_empty() && found.stream.is_none() && from_database {
        s.questions.push("Die Tabelle hat keinen Primärschlüssel, und ich habe nur ihre ersten Zeilen gelesen. Der Vorschlag kann deshalb falsch sein".into());
    }
    match kind {
        Kind::State if !found.key.is_empty() => {}
        Kind::State if gilt.is_some() => s.questions.push(format!(
            "Eine Zeile gilt von '{}' bis '{}' und ist eindeutig durch: {}. Berichte zeigen nur, was am Stichtag gilt. Stimmt das?", key[key.len() - 1].name, attributes[0].name, key_names.join(", "))),
        Kind::State => s.questions.push(format!(
            "Eine Zeile ist eindeutig durch: {}. Kommt sie noch einmal, ersetzt sie die alte. Stimmt das?", key_names.join(", "))),
        _ if found.stream.is_some() => {}
        _ => s.questions.push(
            match found.raw.contains("datei: ") {
                true => format!("Ich finde keinen eindeutigen Schlüssel. Deshalb zählt jede Zeile. Enthält eine neue Datei auch die alten Zeilen wieder? Dann ergänze \
                                 tabellen/{raw_table}.yaml um 'lieferung: vollstaendig', sonst zählen sie doppelt"),
                false => "Ich finde keinen eindeutigen Schlüssel. Deshalb zählt jede Zeile, auch wenn eine neue Lieferung alte Zeilen wiederholt. Stimmt das?".into(),
            }),
    }
    if let ([k], None, Kind::State) = (&key[..], &master, kind) && p.traits.contains_key(&k.name) && !measures.is_empty() {
        s.questions.push(format!(
            "Zu jedem Wert von '{0}' gibt es genau eine Zeile. Beschreiben ihre Zahlen '{0}' selbst, wie eine Größe oder ein Baujahr? Dann gehören sie als Merkmale zu dessen Stammdaten \
             und nicht als Kennzahlen in eine eigene Tabelle", k.name));
    }
    if let Some((other, shared)) = (!measures.is_empty()).then(|| neighbour(p, &traits)).flatten() {
        s.questions.push(format!(
            "Sollen Berichte diese Zahlen neben denen aus der Sicht '{other}' zeigen? Gemeinsam ist: {}. Dann ergänze in sichten/{other}.yaml bei 'vereint' die Tabelle '{name}'. \
             Die Sicht '{view}' und was auf ihr aufbaut, braucht es dann nicht", shared.join(", ")));
    }
    let others: Vec<_> = folded.iter().filter(|(n, _)| !is_rate(n)).map(|(n, t)| format!("{n} ({t})")).collect();
    if !others.is_empty() {
        s.questions.push(format!("Nicht jede Zahl darf man über die Zeit summieren. Deshalb fasse ich so zusammen: {}. Stimmt das?", others.join(", ")));
    }
    let rates: Vec<_> = measures.iter().filter(|m| is_rate(&m.name)).map(|m| m.name.as_str()).collect();
    if !rates.is_empty() {
        s.questions.push(format!("Summen über {} ergeben vermutlich keinen Sinn. Ich nehme den Durchschnitt, und im Bericht fehlen sie. Stimmt das?", rates.join(", ")));
    }
    let units: Vec<_> = traits.iter().filter(|t| t.ty == Type::TEXT && says_unit(&t.name)).map(|t| t.name.as_str()).collect();
    if let [unit] = units[..] && !measures.is_empty() {
        s.questions.push(format!("'{unit}' nennt vermutlich eine Einheit. Für welche Zahlen gilt sie? Mit 'einheit: {{merkmal: {unit}}}' bei der Kennzahl werden verschiedene Einheiten nicht zusammengezählt"));
    }
    let sums: Vec<&&Column> = measures.iter().filter(|m| !is_rate(&m.name)).collect();

    if part == Some(sap::Part::Levels) {
        return Ok(s);
    }
    // The month that is one already.
    let turned = columns.iter().find(|c| c.month || found.turned.is_some() && c.heading == MONTH).map(|c| c.name.clone());

    // Rows of a report: a trait with some, but not too many values, rather text than numbers.
    let is_date = |t: &Column| matches!(t.ty.meaning, Meaning::Date | Meaning::Timestamp);
    let fit = |t: &&&Column| (t.distinct < 2 || t.distinct > 50, is_date(t), t.ty != Type::TEXT);
    let row = traits.iter().filter(|t| !is_date(t) || month.is_none()).min_by_key(fit);
    if let (Some(row), false) = (row, sums.is_empty()) {
        let shown: Vec<_> = amount.iter().map(|a| a.0.as_str()).chain(sums.iter().map(|m| m.name.as_str())).take(3).collect();
        let column = month.is_some().then(|| "monat".to_string()).or(turned.clone().filter(|m| *m != row.name));
        let follows = |m: &str, part: &&str| {
            let known = p.traits.get(*part).and_then(|t| t.derived.as_ref()).is_some_and(|d| d.of.0 == m);
            known || s.files.iter().any(|f| f.0 == format!("merkmale/{part}.yaml") && f.1.contains(&format!("zeit: {{aus: {m},")))
        };
        let column = column.map_or(String::new(), |m| {
            let more: Vec<_> = ["quartal", "jahr"].into_iter().filter(|part| follows(&m, part)).collect();
            let more = if more.is_empty() { String::new() } else { format!("aufriss: [{}]\n", more.join(", ")) };
            format!("spalten: {m}\n{more}diagramm: linien\n")
        });
        s.files.push((
            format!("berichte/{name}_bericht.yaml"),
            format!("bericht: {name}_bericht\ntitel: {}\nsicht: {view}\n{}zeilen: [{}]\n{column}kennzahlen: {}\n", quote(&format!("{title} nach {}", row.label)), if gilt.is_some() { "stichtag: waehlbar\n" } else { "" }, tree.as_ref().unwrap_or(&row.name), list(&shown)),
        ));
        let reserved = ["version", "differenz", "nutzer", "zeit"].contains(&row.name.as_str());
        if let Some(m) = sums.iter().find(|m| gilt.is_none() && m.ty != Type::FLOAT && !folded.iter().any(|f| f.0 == m.name)).filter(|_| !reserved && !described) {
            let more = month.map(|_| "monat".to_string()).or(turned.clone().filter(|m| *m != row.name)).map_or(String::new(), |m| format!(", {m}"));
            s.planning = Some((
                format!("planungen/{name}_planung.yaml"),
                format!("planung: {name}_planung\ntitel: {}\nbasis: {view}\nmerkmale: [{}{more}]\nkennzahl: {}\nversionen: [plan]\n", quote(&format!("Planung {title}")), row.name, m.name),
            ));
        }
    }
    Ok(s)
}

/// The type of the values below a heading.
pub fn guess(values: &[&str], format: &Format) -> Type {
    if values.is_empty() {
        return Type::TEXT;
    }
    if all(values, Type::BOOL, format) {
        return Type::BOOL;
    }
    date_type(values, format).or_else(|| number_type(values, format)).unwrap_or(Type::TEXT)
}

/// Whether a column rather is a `Kennzahl` than a `Merkmal`.
pub fn is_figure(name: &str, ty: Type) -> bool {
    ty.is_number() && !names_something(name)
}

/// The view that shares most with a new table, apart from the time, which nearly all have.
fn neighbour<'a>(p: &'a Project, traits: &[&Column]) -> Option<(&'a String, Vec<String>)> {
    let own = |t: &&&Column| p.traits.get(&t.name).is_some_and(|x| (x.ty == t.ty || t.through.is_some()) && x.derived.is_none()) && t.ty.meaning == Meaning::Plain && !t.month;
    let shared = |view: &str| {
        let there = p.view_columns(view).traits;
        traits.iter().filter(own).filter(|t| !needs_owner(&t.name)).filter(|t| there.contains(&t.name)).map(|t| t.name.clone()).collect::<Vec<_>>()
    };
    let all = p.views.iter().filter(|(_, v)| v.query.is_none()).map(|(n, _)| (n, shared(n))).filter(|v| !v.1.is_empty());
    all.reduce(|a, b| if b.1.len() > a.1.len() { b } else { a })
}

/// Attributes for a `Merkmal` that the project has already, from the new table `name`: what to
/// change for them, and a question.
fn describe_more(p: &Project, of: &str, name: &str, lines: &str, new: &[&str], over_time: bool) -> (Vec<Addition>, String) {
    let t = &p.traits[of];
    let read = |file: String| Some((std::fs::read_to_string(p.root.join(&file)).ok()?, file));
    let added = lines.trim_end().replace('\n', ", ");
    let ask = || (Vec::new(), format!("Die Datei beschreibt das Merkmal '{of}'. Sollen Berichte ihre Spalten nutzen, dann ergänze merkmale/{of}.yaml um: {added}"));
    if t.derived.is_some() || t.attribute.is_some() {
        return ask();
    }
    let Some((master, _)) = &t.master else {
        let Some((old, file)) = read(format!("merkmale/{of}.yaml")) else { return ask() };
        let text = format!("{}\n{lines}", old.trim_end());
        let shown = lines.lines().find_map(|l| l.strip_prefix("text: ")).map_or(String::new(), |t| format!(" Neben seinem Wert steht in Berichten jetzt '{t}'."));
        return (vec![Addition { file, old, new: text }], format!(
            "Die Datei beschreibt das Merkmal '{of}', das es schon gibt. Deshalb ist '{name}' jetzt dessen 'stammdaten', und jeder Bericht mit '{of}' kennt auch: {}.{shown} Stimmt das?", new.join(", ")));
    };
    let Some(m) = p.tables.get(master) else { return ask() };
    let own = crate::check::columns(m);
    let missing: Vec<String> = new.iter().map(ToString::to_string).filter(|n| !own.contains(n)).collect();
    if missing.is_empty() {
        return (Vec::new(), format!("Das Merkmal '{of}' hat schon Stammdaten in '{master}', und zwar mit allen Spalten dieser Datei. Ist sie eine andere Quelle für dasselbe? Dann \
                                     lösche die neuen Dateien wieder und nimm nur eine davon"));
    }
    let hand = (Vec::new(), format!("Das Merkmal '{of}' hat schon Stammdaten in '{master}'. Sollen Berichte auch {} kennen, dann nimm sie dort in 'felder' auf und verbinde \
                                     in {} die neue Tabelle '{name}' mit LEFT JOIN", missing.join(", "), m.sql.0));
    if over_time || m.key.len() != 1 || m.valid.is_some() || m.kind != Kind::State {
        return hand;
    }
    let (Some((old, file)), Some((sql, sql_file))) = (read(format!("tabellen/{master}.yaml")), read(m.sql.0.clone())) else { return hand };
    let Some(text) = extend::add(&old, "felder", &missing, false) else { return hand };
    let joined = extend::join(&sql, &own, of, name, &missing);
    (vec![Addition { file, old, new: text }, Addition { file: sql_file, old: sql, new: joined }], format!(
        "Die Datei beschreibt das Merkmal '{of}', zu dem es in '{master}' schon Stammdaten gibt. Ich habe {} dort ergänzt, statt eine zweite Beschreibung daneben zu stellen. Was nur \
         in der neuen Datei vorkommt und nicht in '{master}', fehlt dort weiterhin. Stimmt das?", missing.join(", ")))
}

/// With the same proposal without changes of files that are there, in case the project does not work with them.
fn with_alternative(mut s: Suggestion, question: &str) -> Suggestion {
    let mut plain = s.clone();
    let files: Vec<&str> = plain.changes.iter().map(|c| c.file.as_str()).collect();
    for q in plain.questions.iter_mut().filter(|q| *q == question) {
        *q = format!("Die Datei beschreibt ein Merkmal, das es schon gibt. Ihre Spalten wollte ich in {} ergänzen, aber damit hätte das Modell Fehler. Dort ist \
                      deshalb nichts geändert. Sollen Berichte sie nutzen, dann ergänze sie dort von Hand", files.join(", "));
    }
    plain.changes.clear();
    s.otherwise = Some(Box::new(plain));
    s
}

/// The month of a date as a number such as 202702.
fn month_number(date: &str) -> String {
    let d = ident(date);
    format!("EXTRACT(YEAR FROM {d}) * 100 + EXTRACT(MONTH FROM {d})")
}

fn is_measure(p: &Project, name: &str) -> bool {
    p.tables.values().any(|t| t.kind != Kind::Raw && t.fields.iter().any(|f| f.name == name))
}

fn profile(p: &Project, table: &str, found: &Found, questions: &mut Vec<String>) -> Vec<Column> {
    let (format, records) = (&found.format, &found.records);
    let mut columns: Vec<Column> = Vec::new();
    let known_names = sap::fields(&records[0].values);
    for (i, heading) in records[0].values.iter().enumerate() {
        let values = filled(records, i);
        let used = |n: &str| columns.iter().any(|c| c.raw == n || c.name == n) || ["ladung", "pruefsumme"].contains(&n);
        let of_sap = known_names[i].map(|k| k.0).or((heading == SHEET).then_some("blatt"));
        let raw = free(&of_sap.map_or_else(|| name_of(heading), String::from), used);
        let label = match of_sap {
            Some("gueltig_ab") => "Gültig ab".into(),
            Some("gueltig_bis") => "Gültig bis".into(),
            Some(n) => n[..1].to_uppercase() + &n[1..].replace('_', " "),
            None if needs_owner(&raw) => format!("{} ({table})", shown(heading)),
            None => shown(heading),
        };
        let is_bool = !values.is_empty() && all(&values, Type::BOOL, format);
        let ty = match found.types.get(i).copied().flatten() {
            Some(ty) => ty,
            None if values.is_empty() => Type::TEXT,
            None if is_bool => Type::BOOL,
            None => date_type(&values, format).or_else(|| number_type(&values, format)).unwrap_or(Type::TEXT),
        };
        if ty == Type::TEXT && found.types.get(i).copied().flatten().is_none() {
            let told = questions.iter().any(|q| q.contains(&format!("In der Spalte \"{}\" ist das Dezimalzeichen", heading.trim())));
            let told = told || questions.iter().any(|q| q.starts_with(&format!("In der Spalte \"{}\" stehen Zahlen als Text", heading.trim())));
            questions.extend(nearly_numbers(heading.trim(), &values, format).filter(|_| !told));
        }
        for (odd, v) in [Odd::Shortened, Odd::Failed, Odd::Garbled, Odd::Narrow].into_iter().filter_map(|o| Some((o, values.iter().find(|v| Odd::of(v) == Some(o))?))) {
            questions.push(odd.says(heading, &format!("\"{}\"", v.trim())));
        }
        // Days as Excel counts them, from 2000 to 2100.
        let speaks_of_days = raw.split('_').any(|p| p.ends_with("datum") || p == "date" || p == "tag");
        let counted = ty == Type::INTEGER && speaks_of_days && values.iter().all(|v| v.trim().parse().is_ok_and(|n: i64| (36_526..73_051).contains(&n)));
        if counted && let Ok(n) = values[0].trim().parse::<i64>() {
            questions.push(format!("In \"{}\" stehen Zahlen wie {n}. So zählt Excel die Tage, gemeint ist wohl {}. Ich nehme sie als Zahl, und im Bericht fehlt die Zeit. Formatiere die Spalte in Excel als Datum und speichere die Datei neu",
                heading.trim(), jssdb_types::time::format_date(n - 25_569)));
        }
        if i == 0 && ty == Type::TEXT && values.len() < records.len() - 1 && found.raw.starts_with("datei:") && !records[1].values[0].trim().is_empty() {
            questions.push(format!("In der ersten Spalte \"{}\" sind {} Zeilen leer. Gilt dort der Wert darüber, etwa weil Zellen verbunden sind? JSSDB lässt sie leer, \
                                    dann fehlen diese Zeilen beim Wert darüber. Fülle sie in der Datei aus", heading.trim(), records.len() - 1 - values.len()));
        }
        // Numbers of things look like amounts, unless the project knows these very ones.
        let listed = ty == Type::INTEGER && p.traits.get(&raw).is_some_and(|t| t.ty == Type::TEXT) && are_values_of(p, &raw, &values);
        let ty = if listed { Type::TEXT } else { ty };
        if values.is_empty() && found.types.get(i).copied().flatten().is_none() {
            questions.push(format!("Die Spalte \"{}\" ist leer. Ich nehme Text an. Was soll darin stehen?", heading.trim()));
        }
        let mut numbers = HashMap::new();
        let mut code = |r: &Record| {
            let v = value(&r.values[i], ty, format).unwrap_or(Value::Null).to_string();
            let next = numbers.len() as u32;
            *numbers.entry(v).or_insert(next)
        };
        let codes: Vec<u32> = records[1..].iter().map(&mut code).collect();
        let nulls = values.len() < codes.len();
        let distinct = numbers.len() - usize::from(nulls);

        let month = ty == Type::DATE && format.date.is_month() && found.types.get(i).copied().flatten().is_none();
        let ty = if month { Type::INTEGER } else { ty };
        // Whatever its heading is, tables are only connected by the same name.
        let wanted = if month && !used("monat") { "monat".to_string() } else { raw.clone() };

        let plain = ty == Type::INTEGER;
        let known = p.traits.get(&wanted).is_some_and(|t| t.ty == ty);
        let sure = known || counted || ty != Type::FLOAT && found.key.contains(heading) || !ty.is_number() || month || plain && (names_something(&raw) || names_year(&raw) && are_years(&values));
        // Sales of the current year can happen to look like years.
        if plain && !known && !names_something(&raw) && names_year(&raw) && raw.contains('_') && are_years(&values) {
            questions.push(format!("In \"{}\" sehen alle Zahlen wie Jahre aus. Ich halte sie für Jahre, nicht für Mengen. Stimmt das?", heading.trim()));
        }
        let is_trait = sure || plain && looks_like_numbers_of_things(&values, distinct, i == 0);
        if is_trait && !sure {
            questions.push(format!("In \"{}\" stehen lauter Zahlen mit gleich vielen Ziffern. Ich halte sie für Nummern, nicht für Mengen. Stimmt das?", heading.trim()));
        }
        // The same name must mean the same everywhere.
        let clash = match is_trait {
            true => p.traits.get(&wanted).is_some_and(|t| t.ty != ty) || is_measure(p, &wanted),
            false => p.traits.contains_key(&wanted),
        };
        let days_across = wanted == Course::DAY && is_trait && p.reports.values().any(|r| r.course.is_some());
        let owned = is_trait && of_sap.is_none() && ty == Type::TEXT && needs_owner(&wanted);
        let name = if clash || days_across || owned { free(&format!("{table}_{wanted}"), |n| used(n) || p.traits.contains_key(n) || is_measure(p, n)) } else { wanted.clone() };
        if days_across {
            questions.push(format!("'{wanted}' heißen in Berichten mit 'verlauf' die Spalten. Deshalb nenne ich die neue Spalte '{name}'. Passt das?"));
        } else if clash && !owned {
            questions.push(format!("'{wanted}' gibt es im Projekt schon mit anderer Bedeutung oder anderem Typ. Ich nenne die neue Spalte '{name}'. Passt das?"));
        }
        let day = |r: &Record| match value(&r.values[i], ty, format) {
            Some(Value::Int64(d)) => d,
            // An end that is not known is after all others.
            _ => i64::MAX,
        };
        let days = if ty == Type::DATE { records[1..].iter().map(day).collect() } else { Vec::new() };
        columns.push(Column { heading: heading.clone(), label, raw, name, ty, month, is_trait, nulls, distinct, codes, days, through: None });
    }
    columns
}

/// A text with spaces around it, and its heading.
fn spaced(records: &[Record], format: &Format) -> Option<(String, String)> {
    (0..records[0].values.len()).find_map(|i| {
        let values = filled(records, i);
        let v = values.iter().find(|v| Odd::of(v) == Some(Odd::Spaces))?;
        // Numbers and days are read without them anyway.
        (date_type(&values, format).is_none() && number_type(&values, format).is_none()).then(|| (records[0].values[i].clone(), v.to_string()))
    })
}

/// Takes out lines with the sum of others, and says so.
fn sum_lines(records: &mut Vec<Record>, format: &Format, questions: &mut Vec<String>) -> bool {
    let width = records[0].values.len();
    let said = |r: &Record| r.values.iter().find_map(|v| Some((Said::of(v)?, v.clone())));
    let all: Vec<Option<(Said, String)>> = records.iter().map(said).collect();
    // What is a number does not depend on lines that are none of the data.
    let column = |i: usize| -> Option<Type> {
        let values: Vec<&str> = records.iter().zip(&all).skip(1).filter(|(_, s)| s.is_none()).map(|(r, _)| r.values[i].as_str()).filter(|v| !v.trim().is_empty()).collect();
        if values.is_empty() || date_type(&values, format).is_some() { None } else { number_type(&values, format) }
    };
    let types: Vec<Option<Type>> = (0..width).map(column).collect();
    let (numbers, traits): (Vec<usize>, Vec<usize>) = (0..width).partition(|i| types[*i].is_some());
    if numbers.is_empty() {
        return false;
    }
    let mut sums = Sums::new(numbers.len());
    let mut found: Vec<Sum> = Vec::new();
    for (r, said) in records.iter().zip(&all).skip(1) {
        let units = |i: &usize| types[*i].and_then(|ty| untidy::units(&value(&r.values[*i], ty, format)?, ty.meaning));
        let line = untidy::Line {
            line: r.line, said: said.as_ref().map(|(s, v)| (*s, v.as_str())), numbers: numbers.iter().map(units).collect(), traits: traits.len(),
            empty: traits.iter().filter(|i| r.values[**i].trim().is_empty()).count(),
        };
        if sums.look(&line) == Verdict::Sum {
            found.push(Sum { line: r.line, label: said.as_ref().map(|s| s.1.trim().into()) });
        }
    }
    let (above, others) = sums.finish();
    if let Some((f, _)) = above.iter().find(|f| !f.1) {
        questions.push(format!("{} steht über den Zeilen, deren Summe sie ist, und zählt doppelt. Weglassen kann JSSDB so etwas nicht. Lösche diese Zeilen in der Datei, oder speichere sie ohne Ergebniszeilen",
            csv::lines(std::slice::from_ref(f))));
        return false;
    }
    found.extend(above.into_iter().map(|f| f.0));
    // With a name that is no sum the run would stop. `sum_row` looks at the last one.
    if found.is_empty() || !others.is_empty() {
        return false;
    }
    found.sort_by_key(|f| f.line);
    questions.push(format!("{} {} wohl die Summe der anderen. Ich lasse sie beim Laden weg, auch in späteren Dateien, sonst zählte alles doppelt. Stimmt das?",
        csv::lines(&found), if found.len() == 1 { "ist" } else { "sind jeweils" }));
    let gone: HashSet<usize> = found.iter().map(|f| f.line).collect();
    let mut first = true;
    records.retain(|r| std::mem::take(&mut first) || !gone.contains(&r.line));
    true
}

/// Takes out a last row with the sum of all others. Returns the condition that keeps it out of the table, which is
/// empty if the run refuses the row anyway.
fn sum_row(records: &mut Vec<Record>, format: &Format, questions: &mut Vec<String>) -> Option<String> {
    const WORDS: [&str; 10] = ["summe", "gesamt", "gesamtsumme", "gesamtergebnis", "ergebnis", "endsumme", "total", "grand total", "sum", "summe gesamt"];
    if records.len() < 3 {
        return None;
    }
    let last = records.last()?;
    let at = last.values.iter().position(|v| WORDS.contains(&v.trim().trim_end_matches(':').to_lowercase().as_str()))?;
    let (word, line, heading) = (last.values[at].clone(), last.line, records[0].values[at].trim().to_string());
    if heading.is_empty() {
        return None;
    }
    // A name that occurs more often is something else.
    if records[1..records.len() - 1].iter().any(|r| r.values[at] == word) {
        return None;
    }
    records.pop();
    let values = filled(records, at);
    let is_text = values.is_empty() || date_type(&values, format).is_none() && number_type(&values, format).is_none();
    let known = sap::fields(&records[0].values);
    let raw = known[at].map_or_else(|| name_of(&records[0].values[at]), |k| k.0.into());
    questions.push(format!("Zeile {line} ist wohl die Summe der anderen, denn in \"{heading}\" steht dort \"{}\". {}", word.trim(), if is_text {
        "Ich lasse solche Zeilen in der Umrechnung weg, sonst zählte alles doppelt. Stimmt das?"
    } else {
        "So lässt sich die Datei nicht laden. Lösche die Zeile dort"
    }));
    Some(if is_text { format!("{0} IS NULL OR {0} <> '{1}'", ident(&raw), word.replace('\'', "''")) } else { String::new() })
}

/// What to say about a column that becomes text although most of it looks like numbers or days.
fn nearly_numbers(heading: &str, values: &[&str], format: &Format) -> Option<String> {
    let is = |v: &str| [',', '.'].iter().any(|d| plain_number(v, *d).is_some()) || DateFormat::ALL.iter().any(|d| d.parse(v).is_some());
    let strip = |v: &str| {
        let v = v.trim();
        let v = v.strip_prefix('(').and_then(|v| v.strip_suffix(')')).unwrap_or(v);
        let units = ["€", "$", "£", "%", "EUR", "USD", "CHF", "GBP"];
        let v = units.iter().find_map(|u| v.strip_suffix(u)).unwrap_or(v);
        units.iter().find_map(|u| v.strip_prefix(u)).unwrap_or(v).trim().to_string()
    };
    if may_be_codes(values, format) {
        return Some(format!("\"{heading}\" enthält ganze Zahlen mit Leerzeichen, Apostroph, Plus oder einem Minus am Ende, zum Beispiel \"{}\". Das können Beträge sein, aber auch Nummern. Ich nehme sie als Text. \
                             Sind es Beträge? Dann setz den Typ auf ganzzahl", values.iter().find(|v| !v.trim().bytes().all(|b| b.is_ascii_digit())).unwrap_or(&"").trim()));
    }
    // Codes such as 00012 are numbers too, and remain texts.
    let odd = values.iter().find(|v| plain_number(v.trim(), format.decimal).is_none())?;
    if values.iter().filter(|v| is(&strip(v))).count() * 2 <= values.len() {
        return None;
    }
    Some(format!("In \"{heading}\" stehen vor allem Zahlen oder Daten, aber nicht in einer Schreibweise, zum Beispiel \"{}\". Deshalb nehme ich die ganze Spalte als Text, und im Bericht fehlt sie als Kennzahl oder Zeit. \
                  Kann die Datei dort nur Zahlen oder nur Daten in einer Schreibweise enthalten?", odd.trim()))
}

/// Asks whether names mean those that they resemble. Nobody but the user can say it: a company and its
/// branch may differ in one word.
fn nearly(close: &[(String, String)], place: &str, column: &str) -> String {
    const MOST: usize = 10;
    let text = |t: &str| format!("'{}'", t.replace('\'', "''"));
    let pairs: Vec<String> = close.iter().take(MOST).map(|(new, old)| format!("\"{new}\" und \"{old}\"")).collect();
    let more = if close.len() > MOST { format!(" (und {} weitere)", close.len() - MOST) } else { String::new() };
    let cases: String = close.iter().take(MOST).map(|(new, old)| format!(" WHEN {} THEN {}", text(new), text(old))).collect();
    format!("Diese Namen gleichen sich fast, der erste steht in der Datei, der zweite in den Stammdaten: {}{more}. Ich habe sie nicht gleichgesetzt. Ist jeweils dasselbe gemeint? \
             Dann berichtige sie in der Datei, oder ersetze {place} {1} durch CASE {1}{cases} ELSE {1} END. Nimm nur die Paare, die stimmen", pairs.join(", "), ident(column))
}

/// Give columns the name of the `Merkmal` that they are under another name, or ask whether they are.
/// Only a new query can `translate` names into keys.
fn share(p: &Project, table: &str, found: &Found, columns: &mut [Column], questions: &mut Vec<String>, translate: bool) {
    // One without Stammdaten may have come in with another file before anybody saw what it is.
    let open = |c: &Column| p.traits.get(&c.name).is_none_or(|t| t.master.is_none() && t.derived.is_none() && t.attribute.is_none());
    let has_names = |c: &Column| p.traits.get(&c.name).is_some_and(|t| t.ty == Type::TEXT && t.master.is_some() && t.text.is_some());
    let candidate = |c: &Column| c.is_trait && !c.month && comparable(c.ty) && (open(c) || has_names(c)) && !(found.turned.is_some() && c.heading == MONTH);
    let which: Vec<usize> = (0..columns.len()).filter(|i| candidate(&columns[*i])).collect();
    let fresh: Vec<Fresh> = which.iter().map(|i| {
        let at = found.records[0].values.iter().position(|h| *h == columns[*i].heading).unwrap_or(*i);
        let values = filled(&found.records, at).iter().filter_map(|v| value(v, columns[*i].ty, &found.format)).map(|v| v.to_string()).collect();
        Fresh { name: &columns[*i].raw, ty: columns[*i].ty, values, is: p.traits.contains_key(&columns[*i].name).then_some(&columns[*i].name[..]) }
    }).collect();
    let matches = matches(p, &fresh);
    let values: Vec<HashSet<String>> = fresh.into_iter().map(|f| f.values).collect();
    // A list with a row for each name and nothing that happens says more about the names themselves.
    let list = |c: &Column| c.distinct + 1 == found.records.len() && !c.nulls;
    let events = columns.iter().any(|c| matches!(c.ty.meaning, Meaning::Date | Meaning::Timestamp) || c.month || !c.is_trait && !describes(&c.name));
    // What was said about a name that the column does not get after all.
    let renamed = |questions: &mut Vec<String>, raw: &str| questions.retain(|q| !q.starts_with(&format!("'{raw}' gibt es im Projekt schon mit")));
    for ((i, m), values) in which.into_iter().zip(matches).zip(values) {
        // Reports connect by the key, and a file for people often has only the name.
        let own = p.traits.contains_key(&columns[i].name).then(|| columns[i].name.clone());
        let named = m.as_ref().filter(|m| m.values.is_some() && !m.other_type).map(|m| &m.of).or(own.as_ref().filter(|_| m.is_none()));
        let named = named.and_then(|n| Through::find(p, n)).filter(|t| own.as_ref().is_none_or(|o| *o == t.text || *o == t.of) && columns.iter().enumerate().all(|(j, c)| j == i || c.name != t.of));
        if let Some(t) = named {
            let c = &mut columns[i];
            let beside = t.beside.is_some();
            let close = alike(p, &t.text, &values);
            if translate && !events && list(c) {
                if !close.is_empty() {
                    questions.push(nearly(&close, &format!("in umrechnungen/{table}.sql"), &c.raw));
                }
                if c.name != t.text {
                    questions.push(format!("Die Spalte \"{}\" halte ich für '{}', den Namen zu '{}', und nenne sie so. Stimmt das?", c.heading.trim(), t.text, t.of));
                    c.name = t.text;
                    renamed(questions, &c.raw);
                }
                continue;
            }
            let loose = m.as_ref().is_some_and(|m| m.loose);
            let known = m.as_ref().and_then(|m| m.values).map_or(String::new(), |(here, _, both)| format!(" ({both} von {here} verschiedenen Werten kommen dort vor{})", if loose { ", die meisten davon etwas anders geschrieben" } else { "" }));
            let what = format!("Die Spalte \"{}\" nennt '{}' beim Namen, wie '{}' in '{}'{known}. Berichte verbinden über '{1}'", c.heading.trim(), t.of, t.text, t.table);
            if translate {
                questions.push(format!("{what}, deshalb übersetzt umrechnungen/{table}.sql die Namen über diese Tabelle. {}. Stimmt das?", t.unknown()));
                c.name.clone_from(&t.of);
                c.through = Some(t);
                renamed(questions, &c.raw);
            } else {
                questions.push(format!("{what}. Soll die Spalte dazu dienen, dann nimm in der Umrechnung zusätzlich zum Namen {} AS {} und ergänze nach FROM: {}. {}",
                    t.value(&c.raw), ident(&t.of), t.join(&c.raw).replace("\n ", "").replace('\n', " "), t.unknown()));
            }
            if !close.is_empty() {
                let question = nearly(&close, &format!("in umrechnungen/{table}.sql in der Zeile mit ON"), &c.raw);
                // The key is then all that is left of the name.
                let same = if beside { "" } else { ". Stehen beide in Zeilen, die sonst denselben Schlüssel haben, gelten diese danach als eine" };
                questions.push(question + same);
            }
            continue;
        }
        // A table has each Merkmal once.
        let Some(m) = m.filter(|m| !m.loose && !has_names(&columns[i]) && columns.iter().all(|c| c.name != m.of)) else { continue };
        let c = &mut columns[i];
        let (heading, old, of) = (c.heading.trim(), &c.name, &m.of);
        let values = match m.values {
            None => "Die Namen ähneln sich, die Werte konnte ich nicht vergleichen".into(),
            Some((here, there, both)) => format!(
                "{both} Werte kommen {}in beiden vor (hier gibt es {here} verschiedene, dort {there})",
                if m.other_type { "ohne führende Nullen " } else { "" }),
        };
        if m.certain {
            questions.push(format!("Die Spalte \"{heading}\" halte ich für das Merkmal '{of}' und nenne sie so: {values}. Stimmt das?"));
            renamed(questions, &c.raw);
            c.name = m.of;
            continue;
        }
        // This says it better.
        questions.retain(|q| !(q.starts_with(&format!("'{}' gibt es im Projekt schon mit", c.raw)) && *of == c.raw));
        let column = ident(&c.raw);
        let (column, convert) = match m.length {
            Some(n) => (format!("LPAD({column}, {n}, '0')"), " LPAD setzt die führenden Nullen davor, die hier fehlen."),
            None if m.other_type => (column, " Weil die Typen verschieden sind, muss vorher eine der beiden Spalten umgewandelt werden."),
            None => (column, ""),
        };
        if p.traits.contains_key(old) {
            questions.push(format!(
                "Das Merkmal '{old}' gibt es schon, aber ohne Stammdaten. Ist es dasselbe wie '{of}'? {values}. Wenn ja, soll es nur '{of}' geben: Schreib in \
                 umrechnungen/{table}.sql und in jeder anderen Umrechnung mit '{old}' {column} AS {}, ersetze '{old}' in den übrigen Dateien außer den Rohdaten durch \
                 '{of}' und lösche merkmale/{old}.yaml.{convert}", ident(of)));
            continue;
        }
        questions.push(format!(
            "Ist die Spalte \"{heading}\" dasselbe wie das Merkmal '{of}'? {values}. Nur mit gleichem Namen lassen sich die Daten verbinden. Wenn ja: \
             Schreib in umrechnungen/{table}.sql {} AS {}, ersetze in den anderen neuen Dateien außer tabellen/{table}_roh.yaml '{old}' durch '{of}' und lösche \
             merkmale/{old}.yaml. Zeilen mit 'stammdaten' und 'text' darin gehören dann in merkmale/{of}.yaml.{convert}",
            column, ident(of)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn years_and_months_are_recognized() {
        for (name, want) in [("kosten_2026", Some(("kosten_", "2026"))), ("Auftraege_2026_01-11", Some(("Auftraege_", "2026_01-11"))),
            ("bericht_12", None), ("2026", None), ("artikel_20267", None), ("plan_2026_neu", None), ("a_12026", None)] {
            assert_eq!(series(name), want, "{name}");
        }
        for (heading, want) in [("Jan", Some((1, None))), ("März", Some((3, None))), ("Dez 2026", Some((12, Some(2026)))), ("2026-02", Some((2, Some(2026)))),
            ("03.2027", Some((3, Some(2027)))), ("Marke", None), ("12", None), ("2026", None), ("13.2027", None)] {
            assert_eq!(month_of(heading), want, "{heading}");
        }
    }

    #[test]
    fn names_become_valid() {
        for (text, name) in [("Umsatz (€)", "umsatz"), ("Größe in m²", "groesse_in_m2"), ("2027", "spalte_2027"), ("€", "spalte"), ("", "spalte")] {
            assert_eq!(name_of(text), name);
            assert!(is_name(name));
        }
    }

    #[test]
    fn units_are_told_from_headings() {
        for (heading, want) in [("Umsatz (€)", ("Umsatz", Some("€"))), ("Umsatz €", ("Umsatz", Some("€"))), ("Menge [kg]", ("Menge", Some("kg"))), ("Wohnfläche m²", ("Wohnfläche", Some("m²"))),
            ("Menge", ("Menge", None)), ("€", ("€", None)), ("(€)", ("(€)", None)), ("Umsatz (nur Inland, netto)", ("Umsatz (nur Inland, netto)", None))] {
            assert_eq!(labelled(heading), want);
        }
    }

    #[test]
    fn numbers_of_things_are_told_from_amounts() {
        let is = |values: &[&str], first| {
            let distinct = values.iter().collect::<std::collections::BTreeSet<_>>().len();
            looks_like_numbers_of_things(values, distinct, first)
        };
        assert!(is(&["10010", "10020", "10030"], true) && is(&["4711", "4712"].repeat(5), false));
        assert!(!is(&["10010", "10020", "10030"], false) && !is(&["1000", "2500"].repeat(5), false));
        assert!(!is(&["900", "1200", "1500"], true) && !is(&["10", "12", "15"], true) && !is(&["-100", "-200", "-300"], true));
    }

    #[test]
    fn stocks_and_peaks_are_recognized() {
        let of = |name| total_of(name, Some("tag")).unwrap_or_default();
        assert_eq!([of("lagerbestand"), of("zaehlerstand"), of("bestandswert")], ["{letzter: tag}"; 3]);
        assert_eq!([of("spitze_kw"), of("temperatur_c"), of("einzelpreis"), of("umsatz"), of("gegenstaende")], ["maximum", "durchschnitt", "durchschnitt", "", ""]);
        assert_eq!(total_of("bestand", None), None);
    }

    #[test]
    fn units_are_recognized() {
        let found = ["einheit", "mengeneinheit", "waehrung", "unit", "einheitspreis", "unit_price_eur", "community"].map(says_unit);
        assert_eq!(found, [true, true, true, true, false, true, false]);
    }

    #[test]
    fn sums_of_rates_are_avoided() {
        for (name, rate) in [("umsatz", false), ("absatz_stueck", false), ("einzelpreis_netto", true), ("steuersatz", true), ("strategie", false)] {
            assert_eq!(is_rate(name), rate, "{name}");
        }
    }

    #[test]
    fn formats_are_recognized() {
        let find = |s: &str| {
            let mut q = Vec::new();
            let f = detect_csv(s.as_bytes(), &mut q).unwrap().0;
            (f.separator, f.decimal, f.date, q.len())
        };
        assert_eq!(find("a;b\n1,5;01.02.27\n"), (';', ',', DateFormat::GermanShort, 1));
        assert_eq!(find("a;b\n100,00-;01-02-2027\n1.250,50;02-02-2027\n"), (';', ',', DateFormat::Dashes, 0));
        assert_eq!(find("a;b;c\n1,5;x,y;01.02.2027\n"), (';', ',', DateFormat::German, 0));
        assert_eq!(find("a,b\n1.5,2027-01-02\n"), (',', '.', DateFormat::Iso, 0));
        assert_eq!(find("a,b\n\"1,234.5\",12/31/2027\n"), (',', '.', DateFormat::MonthFirst, 0));
        assert_eq!(find("a\tb\n1.234\t1/2/2027\n"), ('\t', '.', DateFormat::DayFirst, 2));
        assert!(detect_csv(b"a,b\n1\n", &mut Vec::new()).is_err());
    }
}

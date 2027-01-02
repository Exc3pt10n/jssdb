//! Reports as files for spreadsheets, and the names that people read.

use crate::model::{Computed, Course, Limit, Project, Report};
use crate::lights::Colour;
use crate::report::{Pivot, german, show, today};
use jssdb_types::time::format_date;
use jssdb_types::{Field, Meaning, Value};
use crate::steps::ASIDE;
use rust_xlsxwriter::{Format, Workbook, XlsxError};

/// What people read for a `Merkmal` or a hierarchy.
pub fn trait_label<'a>(p: &'a Project, name: &'a str) -> &'a str {
    if name == Course::DAY && !p.traits.contains_key(name) {
        return "Stichtag";
    }
    p.traits.get(name).map(|t| &t.label).or(p.hierarchies.get(name).map(|h| &h.label)).or(p.structures.get(name).map(|s| &s.label)).map_or(name, String::as_str)
}

/// The heading of a `Kennzahl` of a view with its unit. Behind the name may stand which plan it is.
pub fn measure_label(p: &Project, view: &str, computed: &[Computed], name: &str) -> String {
    if let Some(c) = computed.iter().find(|c| c.name == name) {
        return c.unit.as_ref().map_or(c.label.clone(), |u| format!("{} ({u})", c.label));
    }
    let (own, more) = name.split_once(' ').map_or((name, String::new()), |(n, m)| (n, format!(" {m}")));
    let found: Vec<_> = p.view_measures(view).into_iter().filter(|f| f.name == own).collect();
    let label = found.iter().map(|f| f.label.as_str()).find(|l| !l.is_empty()).unwrap_or(own);
    let unit = found.iter().find_map(|f| f.unit.as_ref()).map_or(String::new(), |u| format!(" ({u})"));
    format!("{label}{more}{unit}")
}

/// More would be read by nobody on the page.
const FEW: usize = 5;

/// What a report is limited to, one text for each filter. If `short`, long lists say only how they begin.
pub fn filters_text(p: &Project, r: &Report, short: bool) -> Vec<String> {
    let names = |all: &[(String, usize)]| {
        let shown = if short && all.len() > FEW { FEW - 2 } else { all.len() };
        let text = all[..shown].iter().map(|v| v.0.as_str()).collect::<Vec<_>>().join(", ");
        if shown < all.len() { format!("{text} und {} weitere", all.len() - shown) } else { text }
    };
    let one = |(of, _, limit): &(String, usize, Limit)| {
        let what = match limit {
            Limit::Values(all) => names(all),
            Limit::Except(all) => format!("alle außer {}", names(all)),
            Limit::Period(period) if r.course.is_some() => return format!("{}: {} zu jedem Stichtag", trait_label(p, of), period.of.0),
            Limit::Period(period) => match period.limit(p, of, r.day.unwrap_or_else(today)) {
                Ok(Limit::Range(Some(from), Some(to))) if from.0 == to.0 => from.0,
                Ok(Limit::Range(Some(from), Some(to))) => format!("von {} bis {}", from.0, to.0),
                _ => period.of.0.clone(),
            },
            Limit::Range(from, to) => {
                let end = |word: &str, v: &Option<(String, usize)>| v.as_ref().map(|v| format!("{word} {}", v.0));
                [end("von", from), end("bis", to)].into_iter().flatten().collect::<Vec<_>>().join(" ")
            }
        };
        format!("{}: {what}", trait_label(p, of))
    };
    let cut = r.sort.as_ref().and_then(|s| s.most.map(|most| {
        let order = if s.descending { "größte" } else { "kleinste" };
        let column = s.across.as_ref().and_then(|a| p.structures.get(&r.column.as_ref()?.0)?.lines.iter().find(|l| l.name == *a));
        let column = column.map_or(String::new(), |l| format!(" in {}", l.label));
        format!("{}: höchstens {most}, {order} zuerst nach {}{column}", trait_label(p, &r.rows[0].0), measure_label(p, &r.view.0, &r.computed, &s.by))
    }));
    let converted = r.convert.as_ref().map(|c| {
        let at = c.at.as_ref().map_or(String::new(), |a| format!(", Kurs nach {}", trait_label(p, &a.0)));
        let plan = c.plan.as_ref().map_or(String::new(), |n| format!(", Plan mit den Kursen '{}'", n.0));
        format!("umgerechnet in {}{at}{plan}", c.to[0].0)
    });
    let day = (r.any_day || r.day.is_some()).then(|| format!("Stichtag: {}", format_date(r.day.unwrap_or_else(today))));
    day.into_iter().chain(r.filters.iter().map(one)).chain(cut).chain(converted).collect()
}

fn headings(p: &Project, of: &Report, r: &Pivot) -> Vec<String> {
    r.headings(|f| if r.rows.contains(f) { trait_label(p, &f.name).into() } else { measure_label(p, &of.view.0, &of.computed, &f.name) })
}

/// Rows that were set aside. Everything is text, since that is why most of them are there.
pub fn aside_xlsx(rows: &[[String; 5]]) -> Result<Vec<u8>, String> {
    let save = || -> Result<Vec<u8>, XlsxError> {
        let mut book = Workbook::new();
        let (sheet, bold) = (book.add_worksheet(), Format::new().set_bold());
        for (c, h) in (0..).zip(ASIDE) {
            sheet.write_string_with_format(0, c, h, &bold)?;
        }
        for (r, row) in (1..).zip(rows) {
            for (c, v) in (0..).zip(row) {
                // A cell holds no more than this.
                sheet.write_string(r, c, v.chars().take(32_000).collect::<String>())?;
            }
        }
        sheet.autofit();
        book.save_to_buffer()
    };
    save().map_err(|e| e.to_string())
}

/// A text that spreadsheets show instead of computing it. They take what begins with one of these signs in a CSV file
/// for a formula, which can send data elsewhere or start programs. A plain number does no harm.
fn harmless(s: &str) -> std::borrow::Cow<'_, str> {
    let begin = s.trim_start_matches(|c: char| c.is_whitespace() || c.is_control());
    let number = || begin.chars().skip(1).all(|c| c.is_ascii_digit() || ".,".contains(c)) && begin.len() > 1;
    let formula = begin.starts_with(['=', '@', '＝', '＠', '＋', '－']) || (begin.starts_with(['+', '-']) && !number());
    if formula || s.starts_with(|c: char| c.is_control()) { format!("'{s}").into() } else { s.into() }
}

/// With semicolons and commas in numbers, as German spreadsheets expect it.
pub fn csv(p: &Project, of: &Report, r: &Pivot) -> String {
    let quoted = |s: &str| if s.contains([';', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.into() };
    // Tells Excel that it is UTF-8.
    let mut out = String::from('\u{feff}');
    let mut line = |cells: Vec<String>| {
        out.push_str(&cells.iter().map(|c| quoted(c)).collect::<Vec<_>>().join(";"));
        out.push_str("\r\n");
    };
    line(headings(p, of, r).iter().map(|h| harmless(h).into_owned()).collect());
    for (n, (keys, cells)) in r.lines.iter().enumerate() {
        let number = |(i, (f, v)): (usize, (&Field, &Value))| if let Err(instead) = r.unit(n, i) { instead.into() } else if *v == Value::Null { String::new() } else { r.field(n, i).unwrap_or(f.clone()).show(v).replace('.', ",") };
        line(r.head(keys).iter().map(|k| harmless(k).into_owned()).chain(r.measures.iter().cycle().zip(cells).enumerate().map(number)).collect());
    }
    out
}

/// A workbook with the report as a table, and a second sheet that says what it is, with the lines of `about`.
pub fn xlsx(p: &Project, of: &Report, r: &Pivot, about: &[String]) -> Result<Vec<u8>, String> {
    write(p, of, r, about).map_err(|e| format!("die Excel-Datei ließ sich nicht erstellen: {e}"))
}

/// The colours that spreadsheets themselves use for good, neutral and bad.
fn lit(light: Option<Colour>) -> Format {
    let Some(light) = light else { return Format::new() };
    let (back, text) = match light {
        Colour::Green => (0xC6EFCE, 0x006100),
        Colour::Yellow => (0xFFEB9C, 0x9C5700),
        Colour::Red => (0xFFC7CE, 0x9C0006),
    };
    Format::new().set_background_color(back).set_font_color(text)
}

/// The limits of all lights in a report, each with what they are for.
pub fn lights_text(p: &Project, r: &Report) -> Vec<(String, String)> {
    let own = r.lights.iter().map(|(name, l)| (measure_label(p, &r.view.0, &r.computed, name), l));
    let lines = r.rows.iter().chain(&r.column).filter_map(|(t, _)| p.structures.get(t)).flat_map(|s| &s.lines);
    let lines = lines.filter_map(|l| Some((l.look.unit.as_ref().map_or(l.label.clone(), |u| format!("{} ({u})", l.label)), l.look.light.as_deref()?)));
    own.chain(lines).map(|(label, l)| (label, l.text(german))).collect()
}

fn write(p: &Project, of: &Report, r: &Pivot, about: &[String]) -> Result<Vec<u8>, XlsxError> {
    let mut book = Workbook::new();
    let sheet = book.add_worksheet();
    sheet.set_name("Bericht")?;
    let at = |i: usize| u16::try_from(i).map_err(|_| XlsxError::RowColumnLimitError);
    let head = Format::new().set_bold();
    for (i, h) in headings(p, of, r).iter().enumerate() {
        sheet.write_string_with_format(0, at(i)?, h, &head)?;
    }
    for (n, (keys, cells)) in r.lines.iter().enumerate() {
        let row = u32::try_from(n + 1).map_err(|_| XlsxError::RowColumnLimitError)?;
        let (level, node) = r.places.get(n).copied().unwrap_or_default();
        let bold = |f: Format| if node || keys.len() < r.rows.len() { f.set_bold() } else { f };
        for (i, shown) in r.head(keys).iter().enumerate() {
            let indent = if r.hierarchy == Some(i) { u8::try_from(level.min(15)).unwrap_or(15) } else { 0 };
            let format = bold(Format::new().set_indent(indent));
            let value = keys.get(i).filter(|v| r.text_of(i, v).is_none());
            match (value, r.rows[i].meaning) {
                (Some(Value::Int64(v)), Meaning::Plain) => sheet.write_number_with_format(row, at(i)?, *v as f64, &format)?,
                // Spreadsheets count days from 1899-12-30.
                (Some(Value::Int64(v)), Meaning::Date) => sheet.write_number_with_format(row, at(i)?, (*v + 25_569) as f64, &format.set_num_format("dd.mm.yyyy"))?,
                _ => sheet.write_string_with_format(row, at(i)?, shown, &format)?,
            };
        }
        for (i, (f, v)) in r.measures.iter().cycle().zip(cells).enumerate() {
            let column = at(r.rows.len() + i)?;
            let unit = match r.unit(n, i) {
                Ok(unit) => unit.map_or(String::new(), |u| format!(" \"{}\"", u.replace('"', ""))),
                Err(instead) => {
                    sheet.write_string(row, column, instead)?;
                    continue;
                }
            };
            let digits = |places: usize| if places == 0 { "#,##0".into() } else { format!("#,##0.{}", "0".repeat(places)) };
            let seen = r.decimals(n, i);
            // The cell keeps the exact value, only its format rounds.
            let (number, format) = match (v, r.field(n, i).map_or(f.meaning, |f| f.meaning)) {
                (Value::Int64(v), Meaning::Decimal(places)) => {
                    (*v as f64 / 10f64.powi(places.into()), digits(seen.map_or(places.into(), |n| n.min(places.into()))))
                }
                (Value::Int64(v), _) => (*v as f64, "#,##0".into()),
                (Value::Float64(v), _) if v.is_finite() => (*v, seen.map_or("General".into(), digits)),
                (Value::Null, _) => continue,
                _ => {
                    sheet.write_string(row, column, show(f, v))?;
                    continue;
                }
            };
            sheet.write_number_with_format(row, column, number, &bold(lit(r.light(n, i)).set_num_format(format + &unit)))?;
        }
    }
    sheet.set_freeze_panes(1, at(r.rows.len())?)?;
    sheet.autofit();
    let sheet = book.add_worksheet();
    sheet.set_name("Angaben")?;
    sheet.write_string_with_format(0, 0, &of.title, &head)?;
    sheet.write_string(1, 0, format!("Stand: {}", crate::runs::show_time(crate::runs::now())))?;
    for (row, f) in (2..).zip(about) {
        sheet.write_string(row, 0, f)?;
    }
    sheet.autofit();
    book.save_to_buffer()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_text_becomes_a_formula() {
        for s in ["=1+1", "+1+1", "-2+3+cmd|' /C calc'!A0", "@SUM(1)", " =1+1", "\t=1+1", "\rx", "\0x", "＝1+1", "-", "- ohne -", "+49 30 1"] {
            assert_eq!(harmless(s), format!("'{s}"));
        }
        for s in ["", "Obst", "-5", "+1.234,50", "a=b", "2026-01-01", "'x"] {
            assert_eq!(harmless(s), s);
        }
    }
}

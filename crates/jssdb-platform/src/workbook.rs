//! A planning form as an Excel file, and back. What somebody changed there is told from what the
//! file had at first, which a hidden sheet keeps, so that nobody overwrites what others entered
//! meanwhile.

use crate::access::{Gate, Reach};
use crate::build::checksum;
use crate::csv::{self, Format as Written};
use crate::export::trait_label;
use crate::functions::rounded;
use crate::locks::Locks;
use crate::model::{Limit, Project, Type};
use crate::planning::{self, Actual, Done, Key, Mask, Refused, base};
use crate::structure::Form;
use calamine::{Data, DataRef, Reader, Xlsx};
use jssdb_persist::Store;
use jssdb_storage::Database;
use jssdb_types::{DataType, Field, Meaning, Value};
use rust_xlsxwriter::{Color, Format, FormatAlign, Formula, Workbook, Worksheet, XlsxError};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;

const PLAN: &str = "Planung";
const ACTUAL: &str = "Ist";
/// Name and version of the planning, then the `Merkmale` and the plan of each cell.
const BEFORE: &str = "Stand";
const SUM: &str = "Summe (wird berechnet)";
/// More than a form can have, with room for notes beside it.
const MAX_CELLS: usize = 500_000;
/// Beyond it a number in a spreadsheet is no longer exact.
const EXACT: i64 = 1_000_000_000_000_000;

fn places(f: &Field) -> u8 {
    if let Meaning::Decimal(places) = f.meaning { places } else { 0 }
}

#[allow(clippy::cast_precision_loss, reason = "spreadsheets have no other numbers")]
fn number(v: i64, measure: &Field) -> f64 {
    v as f64 / 10f64.powi(places(measure).into())
}

/// The headings of the `Merkmale`, which `load` finds again.
fn headings(p: &Project, traits: &[Field]) -> Vec<String> {
    let label = |f: &Field| trait_label(p, &f.name).to_string();
    let alone = |f: &Field| traits.iter().filter(|o| label(o) == label(f)).count() == 1;
    traits.iter().map(|f| if alone(f) { label(f) } else { f.name.clone() }).collect()
}

/// The value of a `Merkmal`, so that `load` reads the same.
fn put(sheet: &mut Worksheet, row: u32, column: u16, f: &Field, v: &Value, format: &Format) -> Result<(), XlsxError> {
    #[allow(clippy::cast_precision_loss, reason = "checked")]
    match (v, f.meaning) {
        (Value::Null, _) => sheet.write_string_with_format(row, column, Limit::NOTHING, format)?,
        (Value::Int64(v), Meaning::Plain) if v.abs() < EXACT => sheet.write_number_with_format(row, column, *v as f64, format)?,
        // Spreadsheets count days from 1899-12-30, and right only from March 1900 on.
        (Value::Int64(v), Meaning::Date) if *v > -25_000 => {
            sheet.write_number_with_format(row, column, (*v + 25_569) as f64, &format.clone().set_num_format("dd.mm.yyyy"))?
        }
        _ => sheet.write_string_with_format(row, column, f.show(v), format)?,
    };
    Ok(())
}

/// The form as a workbook. `m` has only what the reader may see.
pub fn save(p: &Project, name: &str, version: &str, m: &Mask, locks: &Locks) -> Result<Vec<u8>, String> {
    write(p, name, version, m, locks).map_err(|e| format!("die Excel-Datei ließ sich nicht erstellen: {e}"))
}

fn write(p: &Project, name: &str, version: &str, m: &Mask, locks: &Locks) -> Result<Vec<u8>, XlsxError> {
    let mut book = Workbook::new();
    let at = |i: usize| u16::try_from(i).map_err(|_| XlsxError::RowColumnLimitError);
    let row_at = |i: usize| u32::try_from(i).map_err(|_| XlsxError::RowColumnLimitError);
    let traits: Vec<Field> = m.rows.iter().chain(&m.column).cloned().collect();
    let heads = headings(p, &traits);
    // `Merkmale` with texts get a second column for these.
    let mut columns: Vec<(usize, bool)> = Vec::new();
    for (i, texts) in m.texts[..m.rows.len()].iter().enumerate() {
        columns.push((i, false));
        if !texts.is_empty() {
            columns.push((i, true));
        }
    }
    let first = columns.len();
    let digits = places(&m.measure);
    let format = Format::new().set_num_format(if digits == 0 { "#,##0".into() } else { format!("#,##0.{}", "0".repeat(digits.into())) });
    let closed = format.clone().set_background_color(Color::RGB(0x00E4_E7EC));
    let number_format = if digits == 0 { "#,##0".to_string() } else { format!("#,##0.{}", "0".repeat(digits.into())) };
    // The unit belongs to the format, so that the cell stays a number.
    let with_unit = |f: &Format, c: &planning::Cell| match c.unit {
        planning::CellUnit::One(i) => f.clone().set_num_format(format!("{number_format} \"{}\"", m.units[i].replace('"', ""))),
        _ => f.clone(),
    };
    let (bold, sum) = (Format::new().set_bold(), format.clone().set_bold());
    for (title, plan) in [(PLAN, true), (ACTUAL, false)] {
        let sheet = book.add_worksheet();
        sheet.set_name(title)?;
        for (c, (i, text)) in columns.iter().enumerate() {
            let head = if *text { format!("{} (Text)", heads[*i]) } else { heads[*i].clone() };
            sheet.write_string_with_format(0, at(c)?, head, &bold)?;
        }
        for (i, v) in m.across.iter().enumerate() {
            match &m.column {
                Some(f) => put(sheet, 0, at(first + i)?, f, v, &bold)?,
                None => drop(sheet.write_string_with_format(0, at(first + i)?, m.measure.name.as_str(), &bold)?),
            }
        }
        let end = first + m.across.len();
        if m.column.is_some() {
            sheet.write_string_with_format(0, at(end)?, SUM, &bold)?;
        }
        for (r, (keys, cells, total)) in m.lines.iter().enumerate() {
            let row = row_at(r + 1)?;
            for (c, (i, text)) in columns.iter().enumerate() {
                if !text {
                    put(sheet, row, at(c)?, &m.rows[*i], &keys[*i], &Format::new())?;
                } else if let Some(text) = m.texts[*i].get(&m.rows[*i].show(&keys[*i])) {
                    sheet.write_string(row, at(c)?, text)?;
                }
            }
            let value = |c: &planning::Cell| if plan { c.plan } else { c.actual };
            for (i, cell) in cells.iter().enumerate() {
                let is_closed = plan && (locks.whole || m.column.as_ref().map_or_else(|| keys.last(), |_| m.across.get(i)).is_some_and(|v| locks.value(v) || locks.fixed(v)));
                let format = if is_closed { &closed } else { &format };
                let format = &with_unit(format, cell);
                match value(cell) {
                    Some(v) => sheet.write_number_with_format(row, at(first + i)?, number(v, &m.measure), format)?,
                    None => sheet.write_blank(row, at(first + i)?, format)?,
                };
            }
            if m.column.is_some() {
                let [from, to] = [first, end - 1].map(|c| rust_xlsxwriter::utility::column_number_to_name(at(c).unwrap_or(0)));
                let formula = Formula::new(format!("=SUM({from}{0}:{to}{0})", row + 1)).set_result(number(value(total).unwrap_or(0), &m.measure).to_string());
                if total.unit == planning::CellUnit::Several {
                    sheet.write_string_with_format(row, at(end)?, "*", &sum.clone().set_align(FormatAlign::Right))?;
                } else {
                    sheet.write_formula_with_format(row, at(end)?, formula, &with_unit(&sum, total))?;
                }
            }
        }
        sheet.set_freeze_panes(1, at(first)?)?;
        sheet.autofit();
    }
    let sheet = book.add_worksheet();
    sheet.set_name(BEFORE)?.set_hidden(true);
    sheet.write_string(0, 0, name)?;
    sheet.write_string(0, 1, base(version))?;
    let mut row = 1;
    for (keys, cells, _) in &m.lines {
        for (cell, across) in cells.iter().zip(&m.across) {
            let Some(v) = cell.plan else { continue };
            let key = keys.iter().chain(m.column.as_ref().map(|_| across));
            for (i, (f, v)) in traits.iter().zip(key).enumerate() {
                put(sheet, row, at(i)?, f, v, &Format::new())?;
            }
            sheet.write_number(row, at(traits.len())?, number(v, &m.measure))?;
            row += 1;
        }
    }
    book.save_to_buffer()
}

type Cells = BTreeMap<(u32, u32), Data>;

/// The cells of a sheet that have something in them. One far out must not cost the space between.
fn cells(book: &mut Xlsx<Cursor<&[u8]>>, sheet: &str) -> Result<Cells, String> {
    if !book.sheet_names().iter().any(|n| n == sheet) {
        return Err(format!("der Datei fehlt das Blatt '{sheet}'. Einlesen lassen sich nur Dateien, die aus dieser Planung gespeichert wurden"));
    }
    let wrong = |e: calamine::XlsxError| format!("die Excel-Datei ist nicht lesbar: {e}");
    let mut reader = book.worksheet_cells_reader(sheet).map_err(wrong)?;
    let mut out = Cells::new();
    while let Some(cell) = reader.next_cell().map_err(wrong)? {
        let value = match cell.get_value() {
            DataRef::Empty => continue,
            DataRef::SharedString(s) if s.trim().is_empty() => continue,
            DataRef::String(s) if s.trim().is_empty() => continue,
            value => Data::from(value.clone()),
        };
        out.insert(cell.get_position(), value);
        if out.len() > MAX_CELLS {
            return Err(format!("das Blatt '{sheet}' hat zu viele Zellen"));
        }
    }
    Ok(out)
}

/// The formulas of a sheet without a result. Programs that change a file without computing it leave these.
fn uncomputed(book: &mut Xlsx<Cursor<&[u8]>>, sheet: &str) -> Result<Vec<(u32, u32)>, String> {
    let wrong = |e: calamine::XlsxError| format!("die Excel-Datei ist nicht lesbar: {e}");
    let mut formulas = BTreeSet::new();
    let mut reader = book.worksheet_cells_reader(sheet).map_err(wrong)?;
    while let Some(cell) = reader.next_formula().map_err(wrong)? {
        if !cell.get_value().is_empty() {
            formulas.insert(cell.get_position());
        }
    }
    drop(reader);
    let mut reader = book.worksheet_cells_reader(sheet).map_err(wrong)?;
    while let Some(cell) = reader.next_cell().map_err(wrong)? {
        if !matches!(cell.get_value(), DataRef::Empty) {
            formulas.remove(&cell.get_position());
        }
    }
    Ok(formulas.into_iter().collect())
}

fn place((row, column): (u32, u32)) -> String {
    format!("{}{}", u16::try_from(column).map_or("?".into(), rust_xlsxwriter::utility::column_number_to_name), row + 1)
}

fn key_value(cell: Option<&Data>, at: (u32, u32), f: &Field) -> Result<Value, String> {
    let text = cell.map_or(String::new(), crate::source::cell);
    let ty = Type { ty: f.ty, meaning: f.meaning };
    match csv::value(text.trim(), ty, &Written::default()) {
        _ if text.trim() == Limit::NOTHING => Ok(Value::Null),
        Some(Value::Null) => Err(format!("in {} fehlt ein Wert für '{}'", place(at), f.name)),
        Some(v) => Ok(v),
        None => Err(format!("in {} steht '{text}', das ist kein Wert vom Typ {} für '{}'", place(at), ty.name(), f.name)),
    }
}

/// A plan value in the smallest unit of `measure`. Nothing counts as 0, as in the form.
fn plan_value(cell: Option<&Data>, at: (u32, u32), measure: &Field) -> Result<i64, String> {
    let v = match cell {
        None => return Ok(0),
        #[allow(clippy::cast_precision_loss, reason = "a spreadsheet has no larger ones")]
        Some(Data::Int(v)) => *v as f64,
        Some(Data::Float(v)) => *v,
        // A text such as 1.234 could be either of two numbers.
        Some(other) => return Err(format!("in {} steht '{}' statt einer Zahl", place(at), crate::source::cell(other))),
    };
    units(v, measure).ok_or_else(|| format!("die Zahl in {} ist zu groß", place(at)))
}

fn units(v: f64, measure: &Field) -> Option<i64> {
    rounded(&Value::Float64(v), &Field::new("wert", DataType::Float64, false), measure)
}

/// One value that loading a file changes, as the form shows it.
#[derive(Debug)]
pub struct Change {
    pub key: Vec<Value>,
    /// The cell in the file.
    pub place: String,
    /// Now in the planning, if there is a value.
    pub before: Option<i64>,
    pub after: i64,
    /// Neither the plan nor `ist` had a value, so a name may be mistyped.
    pub fresh: bool,
    /// What the file had at first, if somebody has changed the value since. It stays unless it is chosen.
    pub conflict: Option<i64>,
}

/// What loading a file would do.
#[derive(Debug)]
pub struct Preview {
    pub traits: Vec<Field>,
    pub measure: Field,
    pub changes: Vec<Change>,
    /// About values that stay as they are.
    pub notes: String,
    /// Tells this preview from every other. Loading needs it, so nothing happens that nobody has seen.
    pub print: String,
}

/// What somebody changed in a saved form.
struct Changed {
    traits: Vec<Field>,
    measure: Field,
    planned: BTreeMap<Key, i64>,
    /// The new value and the cell in the file.
    values: BTreeMap<Key, (i64, String)>,
    /// What the file had at first, for values that somebody has changed since.
    conflicts: BTreeMap<Key, i64>,
}

/// What `load` would change. Rows missing in the file stay as they are.
pub fn preview(p: &Project, (name, version): (&str, &str), file: &[u8], actual: &Actual, reach: &Reach, db: &Database) -> Result<Preview, Refused> {
    weigh(p, (name, version), file, actual, reach, db).map(|w| w.0)
}

fn weigh(p: &Project, (name, version): (&str, &str), file: &[u8], actual: &Actual, reach: &Reach, db: &Database) -> Result<(Preview, Changed), Refused> {
    let plan = planning::planning(p, name, version)?;
    let gate = planning::gate(p, plan, reach, db)?;
    let form = Form::read(p, plan, db)?;
    let c = changed(p, (name, version), file, (&gate, form.as_ref()), db)?;
    let new = c.values.iter().map(|(k, v)| (k.clone(), v.0)).collect();
    let (entries, notes) = planning::weigh(p, (name, version), &new, (&c.planned, actual), (&gate, *reach == Reach::All), db)?;
    let print = checksum(format!("{name} {version} {entries:?} {:?} {notes}", c.conflicts.keys().map(|k| &k.0).collect::<Vec<_>>()).as_bytes());
    let changes = entries.into_iter().map(|(key, _, after)| {
        let key = Key(key);
        let shown = |v: i64| if form.as_ref().is_some_and(|f| f.turned(&key.0)) { v.saturating_neg() } else { v };
        Change {
            place: c.values.get(&key).map_or(String::new(), |v| v.1.clone()),
            before: c.planned.get(&key).copied().map(shown),
            after: shown(after),
            fresh: !c.planned.contains_key(&key) && !actual.sums.contains_key(&key),
            conflict: c.conflicts.get(&key).copied().map(shown),
            key: key.0,
        }
    }).collect();
    Ok((Preview { traits: c.traits.clone(), measure: c.measure.clone(), changes, notes, print }, c))
}

/// Enter what `preview` has shown, all or nothing. Of the values that somebody has changed since the
/// file was saved only those whose cells are in `chosen`. Refused if the preview would be another one now.
#[allow(clippy::too_many_arguments, reason = "all of it is known to the caller already")]
pub fn load(p: &Project, (name, version): (&str, &str), file: &[u8], (print, chosen): (&str, &[&str]), actual: &Actual, reach: &Reach, user: &str, store: &mut Store) -> Result<Done, Refused> {
    let (seen, c) = weigh(p, (name, version), file, actual, reach, store.database())?;
    if seen.print != print {
        return Err(Refused::Changed("die Planung hat sich eben geändert. Nichts wurde eingelesen, sieh dir die Änderungen noch einmal an".into()));
    }
    let new = c.values.into_iter().filter(|(k, (_, place))| !c.conflicts.contains_key(k) || chosen.contains(&place.as_str())).map(|(k, v)| (k, v.0)).collect();
    let gate = planning::gate(p, planning::planning(p, name, version)?, reach, store.database())?;
    let mut done = planning::set(p, (name, version), &new, (&c.planned, actual), (&gate, *reach == Reach::All), user, store)?;
    done.message.insert_str(0, "Eingelesen, ");
    Ok(done)
}

/// Read a file and compare it with what it had at first and with the planning.
fn changed(p: &Project, (name, version): (&str, &str), file: &[u8], (gate, form): (&Gate, Option<&Form>), db: &Database) -> Result<Changed, Refused> {
    let plan = planning::planning(p, name, version)?;
    let (fields, planned) = planning::planned(name, plan, version, db)?;
    let (measure, traits) = fields.split_last().ok_or("die Kennzahl fehlt".to_string())?;
    crate::unpack::parts(file, crate::unpack::budget().min(512 << 20))?;
    let mut book: Xlsx<_> = Xlsx::new(Cursor::new(file)).map_err(|e| format!("das ist keine lesbare Excel-Datei (.xlsx): {e}"))?;
    let (sheet, before) = (cells(&mut book, PLAN)?, cells(&mut book, BEFORE)?);

    let of = [0, 1].map(|c| before.get(&(0, c)).map_or(String::new(), crate::source::cell));
    if of != [name, base(version)] {
        return Err(Refused::Wrong(format!("die Datei gehört zur Planung '{}', Version '{}'", of[0], of[1])));
    }
    let width = u32::try_from(traits.len()).map_err(|e| e.to_string())?;
    let mut old = BTreeMap::new();
    for row in 1..=before.keys().next_back().map_or(0, |k| k.0) {
        let key = (0..width).zip(traits).map(|(c, f)| key_value(before.get(&(row, c)), (row, c), f)).collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("das Blatt '{BEFORE}' wurde verändert: {e}"))?;
        let value = plan_value(before.get(&(row, width)), (row, width), measure)?;
        // The file has the signs of the form.
        let turned = form.is_some_and(|f| f.turned(&key));
        old.insert(Key(key), if turned { value.checked_neg().ok_or("ein Wert ist zu groß".to_string())? } else { value });
    }

    // Columns are found by their headings, wherever somebody moved them.
    let across = traits.len() > 1;
    let down = if across { traits.len() - 1 } else { 1 };
    let heads = headings(p, traits);
    let mut key_columns: Vec<Option<u32>> = vec![None; down];
    let mut values: Vec<(u32, Option<Value>)> = Vec::new();
    for ((_, c), cell) in sheet.range((0, 0)..(1, 0)) {
        let text = crate::source::cell(cell);
        let text = text.trim();
        if let Some(i) = heads[..down].iter().position(|h| h == text) {
            if key_columns[i].replace(*c).is_some() {
                return Err(Refused::Wrong(format!("die Spalte '{text}' steht doppelt in der Datei")));
            }
        } else if across && text != SUM && !heads[..down].iter().any(|h| format!("{h} (Text)") == text) {
            let v = key_value(Some(cell), (0, *c), &traits[down])?;
            if values.iter().any(|(_, o)| o.as_ref() == Some(&v)) {
                return Err(Refused::Wrong(format!("die Spalte '{text}' steht doppelt in der Datei")));
            }
            values.push((*c, Some(v)));
        } else if !across && text == measure_name(plan) {
            values.push((*c, None));
        }
    }
    let key_columns = key_columns.into_iter().zip(&heads).map(|(c, h)| c.ok_or_else(|| format!("in der Datei fehlt die Spalte '{h}'"))).collect::<Result<Vec<_>, _>>()?;

    // Read as nothing, they would set the plan to 0.
    let read = |c: u32| key_columns.contains(&c) || values.iter().any(|(v, _)| *v == c);
    if let Some(at) = uncomputed(&mut book, PLAN)?.into_iter().find(|(_, c)| read(*c)) {
        return Err(Refused::Wrong(format!("die Formel in {} hat noch kein Ergebnis. Öffne die Datei in Excel, speichere sie und lies sie dann ein", place(at))));
    }

    let mut rows = BTreeMap::new();
    let mut changed = BTreeMap::new();
    let mut conflicts = BTreeMap::new();
    let mut row = 0;
    while let Some(((next, _), _)) = sheet.range((row + 1, 0)..).next() {
        row = *next;
        let filled = |c: u32| sheet.contains_key(&(row, c));
        // Such as a note below the table.
        if !key_columns.iter().any(|c| filled(*c)) && !values.iter().any(|(c, _)| filled(*c)) {
            continue;
        }
        let key = key_columns.iter().zip(traits).map(|(c, f)| key_value(sheet.get(&(row, *c)), (row, *c), f)).collect::<Result<Vec<_>, _>>()?;
        if let Some(other) = rows.insert(Key(key.clone()), row) {
            return Err(Refused::Wrong(format!("die Zeilen {} und {} haben dieselben Merkmale", other + 1, row + 1)));
        }
        let turned = form.is_some_and(|f| f.turned(&key));
        for (c, v) in &values {
            let new = plan_value(sheet.get(&(row, *c)), (row, *c), measure)?;
            let new = if turned { new.checked_neg().ok_or("ein Wert ist zu groß".to_string())? } else { new };
            let key = Key(key.iter().chain(v).cloned().collect());
            let old = old.get(&key).copied().unwrap_or(0);
            if new == old {
                continue;
            }
            let now = planned.get(&key).copied().unwrap_or(0);
            // As the file would have it, or large numbers would always differ.
            let now_there = units(number(now, measure), measure).unwrap_or(now);
            // Beyond somebody's rights it counts as a change all the same, or they could guess the value.
            if now_there == new && gate.admits(&key.0) {
                continue;
            }
            // Nobody learns about values beyond their rights, which are refused below.
            if now_there != old && gate.admits(&key.0) {
                conflicts.insert(key.clone(), old);
            }
            changed.insert(key, (new, place((row, *c))));
        }
    }
    Ok(Changed { traits: traits.to_vec(), measure: Field { name: plan.measure.0.clone(), ..measure.clone() }, planned, values: changed, conflicts })
}

fn measure_name(plan: &crate::model::Planning) -> &str {
    &plan.measure.0
}

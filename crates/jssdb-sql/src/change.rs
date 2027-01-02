//! `DELETE` and `UPDATE`, also as parts of `MERGE`. They become queries that find the rows by their number and
//! compute their new values, so conditions and expressions mean the same as in `SELECT`.

use crate::compile::{compile, compile_rows};
use crate::parser::{Ast, Edit, Input, Item, Join, Kind, Select, Source, clip};
use crate::rules::default_value;
use crate::types::Type;
use crate::{Content, ONE_ROW, Res, one_row, schema_of, semantic};
use jssdb_jqir::{Catalog, Node, Plan, ValidatedPlan, validate};
use jssdb_storage::{Column, ColumnData, Database, Part, Room, Spool, Table, each_column};
use jssdb_types::{DataType, Error, Field, Schema, Value, View};
use std::collections::BTreeSet;
use std::ops::Range;

/// The same if other tables are read for each of these pieces again.
const JOINED_PIECE: usize = 1 << 22;
/// Rows searched at once. What a statement needs besides its result depends on this and
/// not on the size of the table.
const PIECE: usize = 1 << 20;
/// About what storing a change takes for each range of removed rows, all copies together.
const BYTES_PER_RANGE: usize = 48;
/// A change that takes no more memory than this is never refused.
const SMALL: usize = 16 << 20;

/// A compiled `DELETE`, `UPDATE` or `MERGE` of one table.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub table: String,
    pub kind: ChangeKind,
    /// The columns that get new values.
    columns: Vec<usize>,
    /// What the queries see of the table, a piece at a time: these columns, then one with row numbers.
    inputs: Vec<usize>,
    numbers: String,
    /// The name of a piece. Under its own name the queries see the whole table.
    piece: String,
    /// Of the whole table.
    schema: Schema,
    /// Each yields the number of each row to change, for `MERGE` whether the row stays, and the new values of `columns`.
    finds: Vec<Plan>,
    /// For `MERGE`, new rows with the values of these columns.
    adds: Option<(Plan, Vec<usize>)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Delete,
    Update,
    Merge,
}

/// The effect of a `Change`: rows to take out and rows to add instead.
#[derive(Clone, Debug)]
pub struct Replacement {
    /// Ascending ranges that are not empty, do not overlap and do not touch.
    pub removed: Vec<Range<usize>>,
    pub added: Table,
    /// How many of the added rows are new, and not changed ones.
    pub inserted: usize,
}

impl Replacement {
    /// Number of rows deleted, changed or inserted.
    pub fn rows(&self) -> usize {
        self.removed.iter().map(Range::len).sum::<usize>() + self.inserted
    }
}

/// A catalog with one table.
pub(crate) struct One<'a>(pub &'a str, pub Schema);

impl Catalog for One<'_> {
    fn table_schema(&self, name: &str) -> Option<&Schema> {
        (name == self.0).then_some(&self.1)
    }
}

/// A catalog with one more table and the one that a SELECT without FROM reads. It says nothing about sums, because the tables can change before the plan runs.
struct And<'a>(One<'a>, Schema, &'a dyn Catalog);

impl Catalog for And<'_> {
    fn table_schema(&self, name: &str) -> Option<&Schema> {
        if name == ONE_ROW { Some(&self.1) } else { self.0.table_schema(name).or_else(|| self.2.table_schema(name)) }
    }
    fn view(&self, name: &str) -> Option<&View> {
        if name == self.0.0 { None } else { self.2.view(name) }
    }
}

/// The table that a statement changes.
pub(crate) struct Target<'a> {
    pub catalog: &'a dyn Catalog,
    pub table: String,
    pub alias: String,
    pub pos: usize,
    pub schema: &'a Schema,
    numbers: String,
    piece: String,
}

impl<'a> Target<'a> {
    pub fn new(sql: &str, catalog: &'a dyn Catalog, table: String, alias: Option<String>, pos: usize) -> Res<Target<'a>> {
        let schema = schema_of(catalog, &table, pos)?;
        let (mut numbers, mut piece) = ("row number".to_string(), "some rows".to_string());
        while sql.contains(&numbers) || schema.fields.iter().any(|f| f.name == numbers) {
            numbers.push('+');
        }
        while sql.contains(&piece) || catalog.table_schema(&piece).is_some() || catalog.view(&piece).is_some() {
            piece.push('+');
        }
        Ok(Target { catalog, alias: alias.unwrap_or_else(|| table.clone()), table, pos, schema, numbers, piece })
    }

    /// What the queries can read, the pieces having these columns.
    fn with(&self, fields: Vec<Field>) -> And<'_> {
        And(One(&self.piece, Schema::new(fields)), one_row().schema().clone(), self.catalog)
    }

    /// The plan for new rows with values for these columns.
    pub fn add(&self, query: &Select, columns: Vec<usize>) -> Res<(Plan, Vec<usize>)> {
        let types: Vec<_> = columns.iter().map(|c| self.type_of(*c)).collect();
        Ok((compile_rows(self.pos, query, &types, &self.with(vec![]))?, columns))
    }

    pub fn column(&self, name: &str) -> Ast {
        Ast::leaf(self.pos, Kind::Column { table: Some(self.alias.clone()), name: name.into() })
    }

    /// The new value of the column at `c`, which may be its default.
    pub fn stored(&self, c: usize, value: Ast) -> Ast {
        let ty = self.type_of(c);
        match value.kind {
            Kind::Default => Ast::leaf(value.pos, Kind::Value(default_value(self.catalog, &self.table, &self.schema.fields[c].name), ty)),
            _ => value.stored(ty),
        }
    }

    /// Where a column is, and its type.
    pub fn place(&self, at: usize, name: &str) -> Res<(usize, Type)> {
        let Some(i) = self.schema.index_of(name) else {
            return semantic(at, format!("unknown column '{}'", clip(name)));
        };
        Ok((i, self.type_of(i)))
    }

    pub fn type_of(&self, column: usize) -> Type {
        let f = &self.schema.fields[column];
        Type::of(f.ty, f.meaning)
    }

    /// The table itself in `FROM`, or else the piece of it that is searched.
    pub fn source(&self, whole: bool) -> Source {
        let input = Input::Table(if whole { &self.table } else { &self.piece }.clone());
        Source { input, name: Some(self.alias.clone()), columns: vec![], pos: self.pos, on: None, join: Join::Inner }
    }

    /// The query for the numbers of some rows and for `values`, perhaps together with other rows.
    pub fn find(&self, values: Vec<Ast>, others: Vec<Source>, filter: Option<Ast>, distinct: bool) -> Select {
        let values = std::iter::once(self.column(&self.numbers)).chain(values);
        let from = std::iter::once(self.source(false)).chain(others).collect();
        Select { distinct, ..select(values.collect(), from, filter) }
    }

    /// The statement whose queries are `finds`.
    pub fn change(self, kind: ChangeKind, columns: Vec<usize>, finds: &[Select], adds: Option<(Plan, Vec<usize>)>) -> Res<Change> {
        let number = Field::new(&self.numbers, DataType::Int64, false);
        let plans = |inputs: &[usize]| {
            let mut fields: Vec<Field> = inputs.iter().map(|i| self.schema.fields[*i].clone()).collect();
            fields.push(number.clone());
            let catalog = self.with(fields);
            finds.iter().map(|s| Ok(compile(s, &catalog)?.plan)).collect::<Res<Vec<_>>>()
        };
        // First with all columns, to see which ones are read.
        let all: Vec<usize> = (0..self.schema.fields.len()).collect();
        let mut used = BTreeSet::new();
        plans(&all)?.iter().for_each(|p| scanned(&p.root, &self.piece, &mut used));
        let inputs: Vec<usize> = all.into_iter().filter(|i| used.contains(i)).collect();
        let finds = plans(&inputs)?;
        let Target { table, piece, numbers, schema, .. } = self;
        Ok(Change { table, kind, columns, inputs, numbers, piece, schema: schema.clone(), finds, adds })
    }
}

/// `SELECT values FROM from WHERE filter`.
pub(crate) fn select(values: Vec<Ast>, from: Vec<Source>, filter: Option<Ast>) -> Select {
    let item = |(i, ast)| Item::Expr { ast, alias: None, name: format!("v{i}") };
    let items = values.into_iter().enumerate().map(item).collect();
    Select { distinct: false, items, from, filter, group: vec![], having: None, qualify: None, order: vec![], limit: None, offset: 0 }
}

/// The columns of a table that a plan reads.
fn scanned(n: &Node, table: &str, used: &mut BTreeSet<usize>) {
    match n {
        Node::Scan { table: t, columns } => {
            if t == table {
                used.extend(columns);
            }
        }
        Node::Join { left, right, .. } => {
            scanned(left, table, used);
            scanned(right, table, used);
        }
        Node::Union { inputs } => inputs.iter().for_each(|n| scanned(n, table, used)),
        Node::Filter { input, .. } | Node::Project { input, .. } | Node::Aggregate { input, .. } | Node::Window { input, .. }
        | Node::Sort { input, .. } | Node::Limit { input, .. } => scanned(input, table, used),
    }
}

/// What gets a column a new value, or refuses it.
pub(crate) fn check_value(a: &Ast) -> Res<()> {
    // The query sees the table in pieces.
    if a.has_window {
        return semantic(a.pos, "window functions are not allowed in DELETE, UPDATE and MERGE, except in subqueries");
    }
    if a.has_aggregate {
        return semantic(a.pos, "aggregates are not allowed here, except in subqueries");
    }
    Ok(())
}

pub(crate) fn compile_change(sql: &str, edit: Edit, catalog: &dyn Catalog) -> Res<Change> {
    let Edit { table, alias, pos, set, from, filter } = edit;
    let t = Target::new(sql, catalog, table, alias, pos)?;
    if let Some(a) = filter.as_ref().filter(|a| a.has_window) {
        check_value(a)?;
    }
    let kind = if set.is_empty() { ChangeKind::Delete } else { ChangeKind::Update };
    let (mut columns, mut values) = (Vec::new(), Vec::new());
    for (at, name, value) in set {
        let (i, _) = t.place(at, &name)?;
        if columns.contains(&i) {
            return semantic(at, format!("column '{}' is set twice", clip(&name)));
        }
        check_value(&value)?;
        columns.push(i);
        values.push(t.stored(i, value));
    }
    // A row found together with several others is deleted once.
    let distinct = kind == ChangeKind::Delete && !from.is_empty();
    let find = t.find(values, from, filter, distinct);
    t.change(kind, columns, &[find], None)
}

/// Whether nothing tells two values apart.
fn alike(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Float64(a), Value::Float64(b)) => a.to_bits() == b.to_bits(),
        _ => a == b,
    }
}

fn ranges(numbers: impl Iterator<Item = usize>) -> Vec<Range<usize>> {
    let mut found: Vec<Range<usize>> = Vec::new();
    for n in numbers {
        match found.last_mut() {
            Some(l) if l.end == n => l.end += 1,
            _ => found.push(n..n.saturating_add(1)),
        }
    }
    found
}

impl Change {
    /// The columns of the table to load before. Of those that no query reads, only the values of changed rows are wanted, so a
    /// column is left out if it is in memory but [not put together yet](Column::is_elsewhere).
    pub fn needs(&self, db: &Database) -> Vec<usize> {
        let elsewhere = |c: &usize| db.table(&self.table).and_then(|t| t.columns().get(*c)).is_some_and(Column::is_elsewhere);
        let copied = |c: &usize| self.kind != ChangeKind::Delete && elsewhere(c);
        (0..self.schema.fields.len()).filter(|c| self.inputs.contains(c) || copied(c)).collect()
    }

    /// Whether the result depends on what is in the table `name`.
    pub fn reads(&self, name: &str) -> bool {
        let plans = self.finds.iter().chain(self.adds.as_ref().map(|a| &a.0));
        self.table == name || plans.flat_map(|p| &p.tables).any(|(t, _)| t == name)
    }

    /// What has happened to the rows.
    pub fn done(&self) -> &'static str {
        match self.kind {
            ChangeKind::Delete => "deleted",
            ChangeKind::Update => "updated",
            ChangeKind::Merge => "merged",
        }
    }

    /// Find the rows to change and their new values. `run` executes a plan on a database, one
    /// piece of the table at a time, and returns the result with its rows in any order.
    /// Fails if the new values break a rule of the table, such as NOT NULL, or if several rows of other tables give
    /// a row different ones.
    ///
    /// Columns that are not loaded stay so, and are read in pieces. Loading the columns of `needs` before is faster.
    pub fn prepare<E: From<Error>, R: Into<Content>>(
        &self,
        db: &Database,
        run: impl FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
    ) -> Result<Replacement, E> {
        self.prepare_in(db, Room::default(), run)
    }

    /// Like `prepare`, but new rows that do not fit into `room` go to a temporary file.
    pub fn prepare_in<E: From<Error>, R: Into<Content>>(
        &self,
        db: &Database,
        room: Room,
        mut run: impl FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
    ) -> Result<Replacement, E> {
        let table = db.table(&self.table).filter(|t| *t.schema() == self.schema);
        let table = table.ok_or_else(|| Error::Validation(format!("table '{}' is gone or was changed", self.table)))?;
        // Only what else the queries read has to be there.
        let joined = self.finds.iter().any(|p| p.tables.iter().any(|(t, _)| *t != self.piece));
        let mut others = if joined || self.adds.is_some() { db.clone() } else { Database::default() };
        if others.table(&self.table).is_some() {
            others.insert(ONE_ROW, one_row());
        }
        let size = if joined { JOINED_PIECE } else { PIECE };

        let mut removed: Vec<Range<usize>> = Vec::new();
        // The new rows of some pieces, and how many bytes they take. Together they become a table only once.
        let (mut pending, mut held) = (Vec::new(), 0);
        let bytes = |t: &Table| t.columns().iter().map(Column::heap_bytes).sum::<usize>();
        let spool = Spool::new(Room { bytes: 0, ..room });
        let mut parts: Vec<Vec<Part>> = table.columns().iter().map(|_| vec![]).collect();
        // Counted from the start of a piece, so that all pieces share them.
        let numbers = (0..table.rows().min(size) as i64).collect();
        let numbers = Column::from_parts(ColumnData::Int64(numbers), None, table.rows().min(size))?;
        for from in (0..if self.finds.is_empty() { 0 } else { table.rows() }).step_by(size) {
            let piece = from..table.rows().min(from + size);
            let mut fields = Vec::new();
            let mut columns = Vec::new();
            for i in &self.inputs {
                fields.push(table.schema().fields[*i].clone());
            }
            columns.extend(table.read_rows(&self.inputs, std::slice::from_ref(&piece))?);
            fields.push(Field::new(&self.numbers, DataType::Int64, false));
            columns.push(numbers.slice(0..piece.len())?);
            let mut db = others.clone();
            db.insert(&self.piece, Table::new(Schema::new(fields), columns)?);
            let mut results = Vec::new();
            for plan in &self.finds {
                let plan = validate(plan.clone(), &db)?;
                let found = run(&plan, &db)?.into().into_table(plan.output_schema())?;
                found.load()?;
                results.push(found);
            }
            drop(db);

            let (rows, mut found) = self.pick(&results, piece.len(), joined)?;
            found.iter_mut().for_each(|r| *r = r.start + from..r.end + from);
            if self.kind != ChangeKind::Delete {
                let new = self.new_rows(table, &results, rows, from, &found)?;
                if new.rows() > 0 {
                    held += bytes(&new);
                    pending.push(new);
                }
                // Joining them needs the space twice, and the rows found so far take some too.
                if held > room.bytes / 4 {
                    pending.drain(..).try_for_each(|t: Table| spool.put_table(&t, &mut parts))?;
                    held = 0;
                }
            }
            // A range may go on in the next piece.
            if let (Some(l), Some(f)) = (removed.last_mut(), found.first())
                && l.end == f.start
            {
                l.end = f.end;
                found.remove(0);
            }
            removed.append(&mut found);
            if removed.len().saturating_mul(BYTES_PER_RANGE) > room.bytes.max(SMALL) {
                let m = "the rows to change lie in too many places for the memory; change fewer at once, in several statements";
                return Err(Error::ResourceLimit(m.into()).into());
            }
        }
        table.check_remove(&removed)?;
        let mut pending = pending.into_iter();
        let mut added = pending.next().map_or_else(|| table.select(&[]), Ok)?;
        added.append_all(pending.as_slice())?;
        let mut inserted = 0;
        if let Some((plan, columns)) = &self.adds {
            let plan = validate(plan.clone(), &others)?;
            let new = whole_rows(db, &self.table, &self.schema, columns, run(&plan, &others)?.into())?;
            inserted = new.rows();
            if added.rows() == 0 {
                added = new;
            } else if new.columns().iter().all(Column::is_loaded) && bytes(&added).saturating_add(bytes(&new)) <= room.bytes / 4 {
                added.append(&new)?;
            } else {
                spool.put_table(&added, &mut parts)?;
                added = new;
            }
        }
        if parts.iter().any(|p| !p.is_empty()) {
            spool.put_table(&added, &mut parts)?;
            added = spool.table(table.schema().fields.clone(), parts, 1)?;
        }
        Ok(Replacement { removed, added, inserted })
    }
}

/// Rows of a piece to change, and where their values are.
type Picked = Vec<(u32, u32)>;

impl Change {
    /// What was found in a piece of `len` rows: for each row to change, in order, its number in the piece and where its values are,
    /// counted through all results, and the same numbers as ranges.
    fn pick(&self, results: &[Table], len: usize, joined: bool) -> Result<(Picked, Vec<Range<usize>>), Error> {
        const NONE: u32 = u32::MAX;
        let wrong = || Error::Storage("a query found a row that is not there".into());
        let all = results.iter().map(Table::rows).sum::<usize>();
        if all >= NONE as usize {
            return Err(Error::ResourceLimit("too many rows found at once".into()));
        }
        let mut rows = Vec::with_capacity(all);
        for t in results {
            let numbers = t.columns()[0].data().integers(0..t.rows()).ok_or_else(wrong)?;
            for n in numbers.iter() {
                let n = usize::try_from(*n).ok().filter(|n| *n < len).ok_or_else(wrong)?;
                rows.push((n as u32, rows.len() as u32));
            }
        }
        if !rows.is_sorted() {
            if rows.len() < len / 64 || joined && rows.len() > len {
                rows.sort_unstable();
            } else {
                // Each row has one place, unless it was found several times. Those rows are put behind the others.
                let (mut at, mut again) = (vec![NONE; len], vec![]);
                for (n, i) in &rows {
                    let at = &mut at[*n as usize];
                    if *at == NONE { *at = *i } else { again.push((*n, *i)) }
                }
                rows.clear();
                rows.extend(at.iter().enumerate().filter(|(_, i)| **i != NONE).map(|(n, i)| (n as u32, *i)));
                if !again.is_empty() {
                    rows.append(&mut again);
                    rows.sort_unstable();
                }
            }
        }
        if joined && rows.windows(2).any(|w| w[0].0 == w[1].0) {
            let value = |mut i: usize, c: usize| {
                let of = results.iter().find(|t| {
                    let here = i < t.rows();
                    i -= if here { 0 } else { t.rows() };
                    here
                });
                of.expect("counted through all").columns()[c].get(i)
            };
            let width = results[0].columns().len();
            rows.dedup_by(|b, a| a.0 == b.0 && (1..width).all(|c| alike(&value(a.1 as usize, c), &value(b.1 as usize, c))));
            if rows.windows(2).any(|w| w[0].0 == w[1].0) {
                return Err(Error::Refused(format!(
                    "several rows with different values belong to one row of '{}'; choose one of them before, \
                     for example in a subquery with MAX(...) and GROUP BY, or with QUALIFY",
                    clip(&self.table)
                )));
            }
        }
        let found = ranges(rows.iter().map(|r| r.0 as usize));
        Ok((rows, found))
    }

    /// The rows that take the place of those picked in the piece that begins at `from`. `found` are all of these rows.
    fn new_rows(&self, table: &Table, results: &[Table], mut rows: Picked, from: usize, found: &[Range<usize>]) -> Result<Table, Error> {
        let of = |c: usize| results.iter().map(|t| &t.columns()[c]).collect::<Vec<_>>();
        let merge = self.kind == ChangeKind::Merge;
        let mut kept = None;
        if merge {
            let at: Vec<u32> = rows.iter().map(|r| r.1).collect();
            let stays = Column::gather(DataType::Bool, &of(1), &at)?;
            let mut i = 0..;
            rows.retain(|_| stays.get(i.next().expect("endless")) == Value::Bool(true));
            if rows.len() < stays.len() {
                kept = Some(ranges(rows.iter().map(|r| from + r.0 as usize)));
            }
        }
        let others: Vec<usize> = (0..self.schema.fields.len()).filter(|c| !self.columns.contains(c)).collect();
        let mut old = table.read_rows(&others, kept.as_deref().unwrap_or(found))?.into_iter();
        let at: Vec<u32> = rows.iter().map(|r| r.1).collect();
        let new = |i: usize| Column::gather(self.schema.fields[self.columns[i]].ty, &of(i + 1 + usize::from(merge)), &at);
        let new = each_column((0..self.columns.len()).collect(), at.len(), new)?;
        let column = |c: usize| match self.columns.iter().position(|own| *own == c) {
            Some(i) => new[i].clone(),
            None => old.next().expect("one for each other column"),
        };
        Table::new(table.schema().clone(), (0..self.schema.fields.len()).map(column).collect())
    }
}

/// Whole rows of a table from the values of some columns. The others get their default. There can be more columns behind them.
pub(crate) fn whole_rows(db: &Database, table: &str, schema: &Schema, columns: &[usize], content: Content) -> Result<Table, Error> {
    let defaults: Vec<_> = schema.fields.iter().map(|f| default_value(db, table, &f.name)).collect();
    match content {
        Content::Rows(rows) => {
            let whole = |row: Vec<Value>| {
                let mut out = defaults.clone();
                columns.iter().zip(row).for_each(|(c, v)| out[*c] = v);
                out
            };
            let rows: Vec<_> = rows.into_iter().map(whole).collect();
            Table::from_rows(schema.fields.clone(), &rows)
        }
        Content::Columns(t) => {
            let one = |(i, f): (usize, &Field)| match columns.iter().position(|c| *c == i) {
                Some(from) => Ok(t.columns()[from].clone()),
                None => Column::same(f.ty, &defaults[i], t.rows()),
            };
            Table::new(schema.clone(), schema.fields.iter().enumerate().map(one).collect::<Result<_, _>>()?)
        }
    }
}

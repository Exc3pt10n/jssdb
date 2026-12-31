//! When queries use the codes of texts that `Column::code_text` makes, and when it does.

use crate::memory::Memory;
use jssdb_jqir::{Expr, JoinKind, Node};
use jssdb_storage::{Column, Database};
use jssdb_types::{Cancel, Result};

/// The columns of plain text by which a plan groups. Makes codes for those by which queries have grouped for long.
pub(crate) fn prepare<'a>(plan: &Node, db: &'a Database, threads: usize, memory: &Memory, cancel: &Cancel) -> Result<Vec<&'a Column>> {
    let mut columns: Vec<&Column> = vec![];
    grouped(plan, &mut |table, i| columns.extend(db.table(table).and_then(|t| t.columns().get(i))));
    columns.sort_unstable_by_key(|c| std::ptr::from_ref(*c) as usize);
    columns.dedup_by_key(|c| std::ptr::from_ref(*c) as usize);
    for c in &columns {
        let Some(bytes) = c.wants_codes(threads) else { continue };
        // Never at the expense of other columns, which would have to be read again.
        let room = db.room();
        if bytes <= room / 4 && db.releasable_bytes().saturating_add(bytes) <= room && memory.has_plenty(bytes) {
            c.code_text(threads, cancel)?;
        }
    }
    columns.retain(|c| c.coded().is_none());
    Ok(columns)
}

/// Call `f` with table and column of the keys of all groupings that are columns of a table.
fn grouped(n: &Node, f: &mut impl FnMut(&str, usize)) {
    if let Node::Aggregate { keys, input, .. } = n {
        keys.iter().for_each(|(_, e)| if let Expr::Column(c) = e { origin(input, *c, f) });
    }
    match n {
        Node::Scan { .. } => {}
        Node::Join { left, right, .. } => {
            grouped(left, f);
            grouped(right, f);
        }
        Node::Union { inputs } => inputs.iter().for_each(|i| grouped(i, f)),
        Node::Filter { input, .. } | Node::Project { input, .. } | Node::Aggregate { input, .. }
        | Node::Window { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => grouped(input, f),
    }
}

/// Where a column of a node comes from.
fn origin(n: &Node, c: usize, f: &mut impl FnMut(&str, usize)) {
    let mut through = |e: Option<&(String, Expr)>, input| if let Some((_, Expr::Column(c))) = e { origin(input, *c, f) };
    match n {
        Node::Scan { table, columns, .. } => if let Some(i) = columns.get(c) { f(table, *i) },
        Node::Filter { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => origin(input, c, f),
        Node::Project { exprs, input } => through(exprs.get(c), input),
        Node::Aggregate { keys, input, .. } => through(keys.get(c), input),
        Node::Window { input, .. } => if c < width(input) { origin(input, c, f) },
        Node::Join { left, right, .. } => match c.checked_sub(width(left)) {
            None => origin(left, c, f),
            Some(c) => origin(right, c, f),
        },
        Node::Union { inputs } => inputs.iter().for_each(|i| origin(i, c, f)),
    }
}

/// The number of columns.
fn width(n: &Node) -> usize {
    match n {
        Node::Scan { columns, .. } => columns.len(),
        Node::Project { exprs, .. } => exprs.len(),
        Node::Aggregate { keys, aggs, .. } => keys.len() + aggs.len(),
        Node::Filter { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => width(input),
        Node::Window { input, funcs, .. } => width(input) + funcs.len(),
        Node::Join { left, kind: JoinKind::Semi | JoinKind::Anti, .. } => width(left),
        Node::Join { left, right, .. } => width(left) + width(right),
        Node::Union { inputs } => inputs.first().map_or(0, width),
    }
}

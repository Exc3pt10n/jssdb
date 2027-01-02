//! Columns in memory whose change is only noted.
//!
//! `Table::remove` has to write every column anew. In a table with many columns most of that is for nothing: the next query reads
//! a few of them, and the next change may come before any is read. So a large column keeps its old values, which rows are gone and
//! which were added. Whoever reads it first puts it together, and then all clones have the result.

use crate::select::others;
use crate::stored::{Gone, Held, Removal, Values};
use crate::{Column, ZONE_ROWS};
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// There may be one range of removed rows for so many rows. More would take longer to go through than the values.
const ROWS_PER_RANGE: usize = 16;

/// Smaller columns are changed at once. In tests, hardly any is that small.
const FEW_ROWS: usize = if cfg!(debug_assertions) { 4 } else { ZONE_ROWS };

pub(crate) struct Changed {
    /// The values as they are now, once somebody has asked for them.
    now: OnceLock<Arc<Values>>,
    /// How to get them. `None` as soon as `now` is there, so that the old values can go. Locked while somebody puts
    /// them together, so that others wait for the result.
    todo: Mutex<Option<Todo>>,
    /// What the values take in memory, about.
    bytes: usize,
    nullable: bool,
}

#[derive(Clone)]
pub(crate) struct Todo {
    old: Arc<Values>,
    /// Places as in `Origin`: first the old rows, then those added.
    gone: Arc<Gone>,
    added: Option<Arc<Values>>,
}

fn column(v: &Arc<Values>) -> Column {
    Column::holding(v.clone())
}

impl Todo {
    fn places(&self) -> usize {
        self.old.len + self.added.as_ref().map_or(0, |a| a.len)
    }

    /// The same removed rows as positions in the old values and in the added ones.
    fn split(&self) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
        let (mut old, mut added) = (vec![], vec![]);
        for r in &self.gone.rows {
            let (from, to, n) = (r.start as usize, r.end as usize, self.old.len);
            if from < n {
                old.push(from..to.min(n));
            }
            if to > n {
                added.push(from.max(n) - n..to - n);
            }
        }
        (old, added)
    }

    fn values(&self) -> Arc<Values> {
        let (from_old, from_added) = self.split();
        let more = self.added.as_ref().map(|a| if from_added.is_empty() { column(a) } else { column(a).without(&from_added) });
        let (kept, rows) = others(&from_old, self.old.len);
        // An update adds the new versions, and another one may follow. Memory that nobody writes to costs nothing.
        let room = (rows / 4).max(more.as_ref().map_or(0, Column::len));
        let mut all = column(&self.old).select(&kept, rows, room, Some(&from_old));
        if let Some(more) = more.filter(|m| !m.is_empty()) {
            all.append(&more);
        }
        all.into_values()
    }

    /// Some rows, given as ranges of the rows that are left, without putting the whole column together.
    fn rows(&self, wanted: &[Range<usize>]) -> Column {
        let (mut old, mut added) = (vec![], vec![]);
        let mut put = |from: usize, to: usize| {
            let n = self.old.len;
            if from < n.min(to) {
                old.push(from..to.min(n));
            }
            if to > n {
                added.push(from.max(n) - n..to - n);
            }
        };
        for r in wanted {
            self.gone.each_place(r.clone(), &mut put);
        }
        let take = |v: &Arc<Values>, rows: &[Range<usize>]| match rows {
            [one] => column(v).slice(one.clone()).expect("valid rows in memory"),
            _ => column(v).select(rows, rows.iter().map(Range::len).sum(), 0, None),
        };
        match &self.added {
            Some(a) if !added.is_empty() => {
                let more = take(a, &added);
                if old.is_empty() {
                    return more;
                }
                let mut all = take(&self.old, &old);
                all.append(&more);
                all
            }
            _ => take(&self.old, &old),
        }
    }
}

impl Changed {
    fn new(todo: Todo) -> Changed {
        let nulls = |v: &Values| v.validity.is_some();
        let (places, gone) = (todo.places(), todo.gone.count());
        let added = todo.added.as_ref().map_or(0, |a| a.values_bytes());
        let bytes = (todo.old.values_bytes() + added) as u128 * (places - gone) as u128 / places.max(1) as u128;
        let nullable = nulls(&todo.old) || todo.added.as_deref().is_some_and(nulls);
        Changed { now: OnceLock::new(), bytes: bytes as usize, nullable, todo: Mutex::new(Some(todo)) }
    }

    pub(crate) fn ready(&self) -> Option<&Arc<Values>> {
        self.now.get()
    }

    /// What there is to do, unless it is done.
    fn todo(&self) -> Option<Todo> {
        // Whoever has the lock sees either one or the other.
        self.todo.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub(crate) fn values(&self) -> &Arc<Values> {
        if let Some(v) = self.now.get() {
            return v;
        }
        let mut todo = self.todo.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(t) = &*todo {
            let _ = self.now.set(t.values());
            *todo = None;
        }
        self.now.get().expect("put together before its parts are given up")
    }

    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(crate) fn may_have_nulls(&self) -> bool {
        self.nullable
    }
}

impl Column {
    /// What is to be done with the old values, if the change of this column was only noted so far.
    fn noted(&self) -> Option<Todo> {
        if let Held::Changed(c) = &self.held { c.todo() } else { None }
    }

    fn note(&mut self, todo: Todo) {
        self.change_to(todo.places() - todo.gone.count(), Held::Changed(Arc::new(Changed::new(todo))));
    }

    /// Note which rows are removed from a column in memory, if that is worth it.
    pub(crate) fn note_removal(&mut self, removal: &mut Removal) -> bool {
        let todo = match self.noted() {
            Some(t) => t,
            None if self.is_loaded() => Todo { old: self.shared_values(), gone: Arc::default(), added: None },
            None => return false,
        };
        let gone = removal.after(&todo.gone);
        let (places, left) = (todo.places(), todo.places() - gone.count());
        // With few rows left, the old values would take memory for nothing.
        if places < FEW_ROWS || left < places / 2 || gone.rows.len() > places / ROWS_PER_RANGE {
            return false;
        }
        self.note(Todo { gone, ..todo });
        true
    }

    /// Note that rows are added to a column whose change was only noted, too.
    pub(crate) fn note_added(&mut self, more: &Column) -> bool {
        let Some(mut todo) = self.noted() else { return false };
        let added = todo.added.as_ref().map_or(0, |a| a.len) + more.len();
        if added > todo.old.len / 2 {
            return false;
        }
        todo.added = Some(match todo.added.take() {
            None => more.shared_values(),
            Some(a) => {
                let mut all = column(&a);
                drop(a);
                all.append(more);
                all.into_values()
            }
        });
        self.note(todo);
        true
    }

    /// Some rows of a column whose change is only noted. `None` for any other column.
    pub(crate) fn noted_rows(&self, rows: &[Range<usize>]) -> Option<Column> {
        Some(self.noted()?.rows(rows))
    }
}

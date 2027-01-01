//! `MERGE`. One query finds the rows of the table together with those of the source, one each the rows that are
//! only in the table or only in the source. See `change` for how they run.

use crate::change::{Change, ChangeKind, Target, check_value, select};
use crate::insert::named_columns;
use crate::parser::{Ast, Kind, Matched, Merge, Source, Then, When, clip};
use crate::rules::default_value;
use crate::{Res, semantic, unsupported};
use jssdb_jqir::Catalog;
use jssdb_types::Value;

pub(crate) fn compile_merge(sql: &str, merge: Merge, catalog: &dyn Catalog) -> Res<Change> {
    let Merge { table, alias, pos, source, on, whens } = merge;
    let t = Target::new(sql, catalog, table, alias, pos)?;
    if on.has_subquery {
        return unsupported(on.pos, "a subquery in the ON of MERGE; put it into the source");
    }
    check_value(&on)?;
    let (mut columns, mut inserted) = (Vec::new(), Vec::new());
    for w in &whens {
        w.condition.iter().try_for_each(check_value)?;
        match &w.then {
            Then::Update(set) => {
                let mut own = Vec::new();
                for (at, name, value) in set {
                    check_value(value)?;
                    let (i, _) = t.place(*at, name)?;
                    if own.contains(&i) {
                        return semantic(*at, format!("column '{}' is set twice", clip(name)));
                    }
                    own.push(i);
                }
                columns.extend(own);
            }
            Then::Insert(names, values) => {
                values.iter().try_for_each(check_value)?;
                let own = named_columns(catalog, &t.table, w.pos, names.as_deref(), t.schema)?;
                if own.len() != values.len() {
                    return semantic(w.pos, format!("{} columns need a value, but there are {}", own.len(), values.len()));
                }
                inserted.extend(own);
            }
            Then::Nothing | Then::Delete => {}
        }
    }
    for c in [&mut columns, &mut inserted] {
        c.sort_unstable();
        c.dedup();
    }

    let of = |kind| whens.iter().filter(move |w| w.kind == kind).collect::<Vec<&When>>();
    let changes = |whens: &[&When]| {
        let stays = choose(whens, |w| literal(w.pos, Value::Bool(matches!(w.then, Then::Update(_)))), None);
        let new = columns.iter().map(|c| {
            let name = &t.schema.fields[*c].name;
            let value = |w: &When| match &w.then {
                Then::Update(set) => set.iter().find(|s| s.1 == *name).map_or_else(|| t.column(name), |s| s.2.clone()),
                _ => literal(w.pos, Value::Null),
            };
            choose(whens, |w| value(w).stored(t.type_of(*c)), None)
        });
        std::iter::once(stays).chain(new).collect::<Vec<_>>()
    };
    let mut finds = Vec::new();
    // Also without such a WHEN it finds names that could mean a column of both.
    let both = of(Matched::Both);
    let filter = all([Some(on.clone()), acting(&both)]);
    if both.iter().any(|w| !matches!(w.then, Then::Nothing)) {
        finds.push(t.find(changes(&both), vec![source.clone()], filter, false));
    } else {
        let check = t.find(vec![], vec![source.clone()], Some(on.clone()), false);
        Target::new(sql, catalog, t.table.clone(), Some(t.alias.clone()), pos)?.change(ChangeKind::Merge, vec![], &[check], None)?;
    }
    let without = |other: Source| {
        let exists = select(vec![literal(pos, Value::Int64(1))], vec![other], Some(on.clone()));
        Ast::of(pos, Kind::Not(Ast::of(pos, Kind::Exists(exists.into())).into()))
    };
    let alone = of(Matched::Table);
    if alone.iter().any(|w| !matches!(w.then, Then::Nothing)) {
        finds.push(t.find(changes(&alone), vec![], all([Some(without(source.clone())), acting(&alone)]), false));
    }
    let new = of(Matched::Source);
    let mut adds = None;
    if new.iter().any(|w| !matches!(w.then, Then::Nothing)) {
        let values = inserted.iter().map(|c| {
            let value = |w: &When| match &w.then {
                Then::Insert(names, values) => {
                    let place = names.as_ref().map_or(Some(*c), |n| n.iter().position(|n| n.1 == t.schema.fields[*c].name));
                    match place.map(|i| &values[i]) {
                        Some(v) if !matches!(v.kind, Kind::Default) => v.clone(),
                        _ => {
                            let default = default_value(catalog, &t.table, &t.schema.fields[*c].name);
                            Ast::leaf(w.pos, Kind::Value(default, t.type_of(*c)))
                        }
                    }
                }
                _ => literal(w.pos, Value::Null),
            };
            choose(&new, |w| value(w).stored(t.type_of(*c)), None)
        });
        let query = select(values.collect(), vec![source.clone()], all([Some(without(t.source(true))), acting(&new)]));
        adds = Some(t.add(&query, inserted)?);
    }
    t.change(ChangeKind::Merge, columns, &finds, adds)
}

fn literal(pos: usize, v: Value) -> Ast {
    Ast::leaf(pos, Kind::Literal(v))
}

/// What the first of `whens` yields whose condition is true, else `other` or NULL.
fn choose(whens: &[&When], value: impl Fn(&When) -> Ast, other: Option<Ast>) -> Ast {
    let (mut pairs, mut other) = (Vec::new(), other);
    for w in whens {
        match &w.condition {
            Some(c) => pairs.push((c.clone(), value(w))),
            // It is the last one.
            None => other = Some(value(w)),
        }
    }
    match other {
        Some(only) if pairs.is_empty() => only,
        other => Ast::of(whens[0].pos, Kind::Case(None, pairs, other.map(Box::new))),
    }
}

/// The condition for one of `whens` to do something, if not always one does.
fn acting(whens: &[&When]) -> Option<Ast> {
    let all = whens.last()?.condition.is_none() && whens.iter().all(|w| !matches!(w.then, Then::Nothing));
    let does = |w: &When| literal(w.pos, Value::Bool(!matches!(w.then, Then::Nothing)));
    (!all).then(|| choose(whens, does, Some(literal(whens[0].pos, Value::Bool(false)))))
}

fn all<const N: usize>(conditions: [Option<Ast>; N]) -> Option<Ast> {
    let mut parts: Vec<_> = conditions.into_iter().flatten().collect();
    if parts.len() < 2 { parts.pop() } else { Some(Ast::of(parts[0].pos, Kind::And(parts))) }
}

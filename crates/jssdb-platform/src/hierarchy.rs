//! Hierarchies that people build themselves: trees of named nodes over the values of a `Merkmal`,
//! of any depth, from a file of the model or from a loaded table.

use crate::csv::{self, Format};
use crate::check::{master_sql, texts};
use crate::database::query;
use crate::model::{Item, Project, Source, Type};
use jssdb_storage::Database;
use jssdb_types::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Above the values that no node contains. No node can have this name.
pub const REST: &str = "(nicht zugeordnet)";
/// Columns of a table with a hierarchy.
pub const NODE: &str = "knoten";
pub const PARENT: &str = "eltern";
pub const LABEL: &str = "bezeichnung";
/// Deeper trees fit no screen.
const MAX_DEPTH: usize = 40;

/// A hierarchy with the values as `Field::show` writes them.
#[derive(Clone, Debug)]
pub struct Tree {
    items: Vec<Item>,
    /// All values that the nodes contain.
    known: HashSet<String>,
    ty: Type,
}

/// A line of a tree, from the top down.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub level: usize,
    /// Name and label of a node. A value has none.
    pub node: Option<(String, String)>,
    /// The values below, or the value itself.
    pub values: Vec<Value>,
}

/// A value of a hierarchy, written the way in which it is compared.
fn known(text: &str, ty: Type) -> Option<String> {
    csv::value(text, ty, &Format::default()).filter(|v| *v != Value::Null).map(|v| shown(&v, ty))
}

fn shown(v: &Value, ty: Type) -> String {
    ty.field("wert", true).show(v)
}

fn collect(items: &[Item], out: &mut HashSet<String>) {
    for i in items {
        match i {
            Item::Value(v, _) => drop(out.insert(v.clone())),
            Item::Node { items, .. } => collect(items, out),
        }
    }
}

/// A value that stands in more than one place.
fn repeated<'a>(items: &'a [Item], seen: &mut HashSet<&'a str>) -> Option<&'a str> {
    items.iter().find_map(|i| match i {
        Item::Value(v, _) => (!seen.insert(v)).then_some(v.as_str()),
        Item::Node { items, .. } => repeated(items, seen),
    })
}

fn find<'a>(items: &'a [Item], wanted: &str) -> Option<&'a [Item]> {
    items.iter().find_map(|i| match i {
        Item::Node { name, items, .. } if name == wanted => Some(&items[..]),
        Item::Node { items, .. } => find(items, wanted),
        Item::Value(..) => None,
    })
}

fn normal(items: &[Item], ty: Type) -> Vec<Item> {
    let one = |i: &Item| match i {
        Item::Value(v, line) => known(v, ty).map(|v| Item::Value(v, *line)),
        Item::Node { name, label, items, line } => {
            Some(Item::Node { name: name.clone(), label: label.clone(), items: normal(items, ty), line: *line })
        }
    };
    items.iter().filter_map(one).collect()
}

impl Tree {
    /// As it is on `day`, if its table has several states.
    pub fn read(p: &Project, name: &str, day: i64, db: &Database) -> Result<Tree, String> {
        let h = p.hierarchies.get(name).ok_or_else(|| format!("die Hierarchie '{name}' gibt es nicht"))?;
        let ty = p.traits.get(&h.of.0).ok_or_else(|| format!("das Merkmal '{}' gibt es nicht", h.of.0))?.ty;
        let items = match &h.source {
            Source::Items(items) => normal(items, ty),
            Source::Table((table, _)) => {
                let t = p.tables.get(table).ok_or_else(|| format!("die Tabelle '{table}' gibt es nicht"))?;
                let label = t.attributes.iter().any(|(a, _)| a == LABEL);
                let since = (t.key.get(1).map(|k| k.0.as_str()), t.valid.as_ref());
                let columns: Vec<_> = [PARENT, LABEL].into_iter().take(1 + usize::from(label)).map(String::from).collect();
                let mut items = normal(&from_table(name, table, &master_sql(table, NODE, since, &columns, &columns, day), db)?, ty);
                if !label {
                    // A unit is often a node and a value, and the text of the value says what it is.
                    name_nodes(&mut items, &texts(p, &h.of.0, day, db)?, ty);
                }
                items
            }
        };
        // Files are checked with the model, but the rows of a table can say '1' and '01'.
        if let Some(v) = repeated(&items, &mut HashSet::new()) {
            return Err(format!("'{v}' steht mehrfach in der Hierarchie '{name}' und würde doppelt zählen"));
        }
        let mut known = HashSet::new();
        collect(&items, &mut known);
        Ok(Tree { items, known, ty })
    }

    /// The nodes that have any of these values, and the values, as they are shown one below the
    /// other. What no node contains comes last.
    pub fn steps(&self, present: &[Value]) -> Vec<Step> {
        let mut open: BTreeMap<String, Value> = BTreeMap::new();
        let mut rest = Vec::new();
        for v in present {
            let text = shown(v, self.ty);
            if *v != Value::Null && self.known.contains(&text) {
                open.insert(text, v.clone());
            } else if !rest.contains(v) {
                rest.push(v.clone());
            }
        }
        let mut out = Vec::new();
        walk(&self.items, 0, &open, &mut out);
        if !rest.is_empty() {
            rest.sort_by(crate::report::compare);
            out.push(Step { level: 0, node: Some((REST.into(), REST.into())), values: rest.clone() });
            out.extend(rest.into_iter().map(|v| Step { level: 1, node: None, values: vec![v] }));
        }
        out
    }

    /// The values below these nodes. One can name a value too.
    pub fn values_of(&self, names: &[String]) -> Vec<Value> {
        let mut inside = HashSet::new();
        for n in names {
            match find(&self.items, n) {
                Some(items) => collect(items, &mut inside),
                None => drop(known(n, self.ty).filter(|v| self.known.contains(v)).map(|v| inside.insert(v))),
            }
        }
        let mut out: Vec<Value> = inside.iter().filter_map(|v| crate::access::value(v, self.ty)).collect();
        out.sort_by(crate::report::compare);
        out
    }

    /// Tells for each value whether it is below a node.
    pub fn below(&self, node: &str) -> Option<impl Fn(&Value) -> bool + '_> {
        let mut inside = HashSet::new();
        if node != REST {
            collect(find(&self.items, node)?, &mut inside);
        }
        let rest = node == REST;
        Some(move |v: &Value| {
            let text = shown(v, self.ty);
            if rest { *v == Value::Null || !self.known.contains(&text) } else { *v != Value::Null && inside.contains(&text) }
        })
    }
}

fn name_nodes(items: &mut [Item], texts: &HashMap<String, String>, ty: Type) {
    for i in items {
        if let Item::Node { name, label, items, .. } = i {
            if let Some(t) = known(name, ty).and_then(|v| texts.get(&v)) {
                *label = format!("{name} {t}");
            }
            name_nodes(items, texts, ty);
        }
    }
}

fn walk(items: &[Item], level: usize, open: &BTreeMap<String, Value>, out: &mut Vec<Step>) -> Vec<Value> {
    let mut all = Vec::new();
    for i in items {
        match i {
            Item::Value(v, _) => {
                if let Some(v) = open.get(v) {
                    out.push(Step { level, node: None, values: vec![v.clone()] });
                    all.push(v.clone());
                }
            }
            Item::Node { name, label, items, .. } => {
                let at = out.len();
                out.push(Step { level, node: Some((name.clone(), label.clone())), values: Vec::new() });
                let values = walk(items, level + 1, open, out);
                if values.is_empty() {
                    out.truncate(at);
                } else {
                    all.extend(values.iter().cloned());
                    out[at].values = values;
                }
            }
        }
    }
    all
}

/// Every row names a node and what it is below. One without anything below is a value.
fn from_table(name: &str, table: &str, rows: &str, db: &Database) -> Result<Vec<Item>, String> {
    let r = query(&format!("SELECT * FROM {rows} AS baum"), db)?;
    let text = |v: Option<&Value>| match v {
        Some(Value::Utf8(t)) if !t.is_empty() => Some(t.clone()),
        _ => None,
    };
    let (mut below, mut labels): (BTreeMap<Option<String>, BTreeSet<String>>, _) = (BTreeMap::new(), BTreeMap::new());
    for row in &r.rows {
        let Some(node) = text(row.first()) else { continue };
        if let Some(l) = text(row.get(2)) {
            labels.insert(node.clone(), format!("{node} {l}"));
        }
        below.entry(text(row.get(1))).or_default().insert(node);
    }
    // A parent without a row of its own stands at the top.
    let nodes: BTreeSet<&String> = below.values().flatten().collect();
    let tops: Vec<String> = below.keys().flatten().filter(|n| !nodes.contains(n)).cloned().collect();
    let count = nodes.len() + tops.len();
    below.entry(None).or_default().extend(tops);
    let mut placed = 0;
    let out = branch(&None, 0, &below, &labels, &mut placed).ok_or_else(|| format!("die Hierarchie '{name}' hat mehr als {MAX_DEPTH} Ebenen"))?;
    if placed < count {
        // Whoever is on a circle is below nothing at the top.
        let mut seen = HashSet::new();
        reached(&out, &mut seen);
        let lost: Vec<_> = below.values().flatten().filter(|n| !seen.contains(n.as_str())).take(5).cloned().collect();
        return Err(format!("in der Hierarchie '{name}' (Tabelle '{table}') liegen Knoten im Kreis: {}", lost.join(", ")));
    }
    Ok(out)
}

fn reached<'a>(items: &'a [Item], out: &mut HashSet<&'a str>) {
    for i in items {
        match i {
            Item::Value(v, _) => drop(out.insert(v)),
            Item::Node { name, items, .. } => {
                out.insert(name);
                reached(items, out);
            }
        }
    }
}

fn branch(
    of: &Option<String>,
    level: usize,
    below: &BTreeMap<Option<String>, BTreeSet<String>>,
    labels: &BTreeMap<String, String>,
    placed: &mut usize,
) -> Option<Vec<Item>> {
    let mut out = Vec::new();
    for n in below.get(of).into_iter().flatten() {
        if level == MAX_DEPTH {
            return None;
        }
        *placed += 1;
        let key = Some(n.clone());
        if below.contains_key(&key) {
            // Something can be booked on the node itself.
            let mut items = vec![Item::Value(n.clone(), 0)];
            items.extend(branch(&key, level + 1, below, labels, placed)?);
            out.push(Item::Node { name: n.clone(), label: labels.get(n).unwrap_or(n).clone(), items, line: 0 });
        } else {
            out.push(Item::Value(n.clone(), 0));
        }
    }
    Some(out)
}

/// What is wrong with a hierarchy in a file, with lines.
pub fn problems(items: &[Item], ty: Type) -> Vec<(usize, String)> {
    fn visit(items: &[Item], ty: Type, names: &mut HashSet<String>, values: &mut HashSet<String>, out: &mut Vec<(usize, String)>) {
        for i in items {
            match i {
                Item::Value(v, line) => match known(v, ty) {
                    None => out.push((*line, format!("'{v}' ist kein Wert vom Typ {}", ty.name()))),
                    Some(v) if values.contains(&v) => {
                        out.push((*line, format!("'{v}' steht mehrfach in der Hierarchie und würde doppelt zählen")));
                    }
                    Some(v) => drop(values.insert(v)),
                },
                Item::Node { name, items, line, .. } => {
                    if name == REST || name.trim().is_empty() {
                        out.push((*line, format!("ein Knoten kann nicht '{name}' heißen")));
                    } else if !names.insert(name.clone()) {
                        out.push((*line, format!("den Knoten '{name}' gibt es mehrfach")));
                    }
                    visit(items, ty, names, values, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    visit(items, ty, &mut HashSet::new(), &mut HashSet::new(), &mut out);
    out
}

/// Whether a hierarchy in a file has a node of this name.
pub fn has_node(items: &[Item], name: &str) -> bool {
    find(items, name).is_some()
}

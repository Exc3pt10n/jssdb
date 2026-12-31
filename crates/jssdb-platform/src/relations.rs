//! Finds in any file how things belong together: which column names the thing above another one, and
//! tables that hold relations between things of several types. The values decide, whatever the
//! columns are called. Headings only help where values could agree by chance.

use crate::database::ident;
use crate::model::{Kind, Project, Type};
use crate::suggest::{Column, name_of};
use crate::yaml::quote;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write;

/// More types than these are rather things themselves.
const MOST_TYPES: usize = 20;
/// Only so many columns are compared with each other.
const MOST_COLUMNS: usize = 16;

/// The columns of a file and its values.
pub struct Rows<'a> {
    pub columns: &'a [Column],
    pub rows: Vec<&'a [String]>,
    /// The columns with the first and the last day of a row.
    pub valid: Option<(usize, usize)>,
}

/// One column names what is above the thing in another one.
pub struct Tree {
    pub child: usize,
    pub parent: usize,
    /// Some things are below several others, so that no tree is possible.
    pub many: bool,
}

/// Each row connects a thing of one type with one of another type.
pub struct Typed {
    /// Type and thing on both sides.
    pub from: (usize, usize),
    pub to: (usize, usize),
    /// Columns that tell relations between the same types apart.
    pub kinds: Vec<usize>,
    /// Headings say so too.
    pub sure: bool,
}

#[derive(Default)]
pub struct Model {
    pub files: Vec<(String, String)>,
    pub questions: Vec<String>,
    /// The hierarchy, if there is one.
    pub tree: Option<String>,
}

fn says(name: &str, words: &[&str]) -> bool {
    words.iter().any(|w| name.contains(w))
}

impl<'a> Rows<'a> {
    fn value(&self, row: usize, column: usize) -> &'a str {
        self.rows[row][column].trim()
    }
    fn values(&self, column: usize) -> HashSet<&'a str> {
        (0..self.rows.len()).map(|r| self.value(r, column)).filter(|v| !v.is_empty()).collect()
    }
    /// Columns that can name things.
    fn names(&self) -> Vec<usize> {
        let fit = |c: &Column| c.is_trait && !c.month && (c.ty == Type::TEXT || c.ty == Type::INTEGER);
        (0..self.columns.len()).filter(|i| fit(&self.columns[*i])).take(MOST_COLUMNS).collect()
    }
    /// Whether equal values are hardly chance: small numbers are in many columns.
    fn telling(&self, column: usize, values: &HashSet<&str>) -> bool {
        self.columns[column].ty == Type::TEXT && values.iter().any(|v| v.chars().any(char::is_alphabetic)) || values.iter().all(|v| v.len() >= 4)
    }

    pub fn tree(&self) -> Option<Tree> {
        let columns = self.names();
        let values: HashMap<usize, HashSet<&str>> = columns.iter().map(|c| (*c, self.values(*c))).collect();
        let mut found: Vec<(bool, bool, Tree)> = Vec::new();
        for (&child, &parent) in columns.iter().flat_map(|c| columns.iter().map(move |p| (c, p))) {
            let (below, above) = (&values[&child], &values[&parent]);
            if child == parent || self.columns[child].nulls || self.columns[child].ty != self.columns[parent].ty {
                continue;
            }
            // What is above is mostly below something else, or at least has a row of its own.
            let both = above.intersection(below).count();
            let named = says(&self.columns[parent].raw, &["ober", "ueber", "parent", "eltern", "teil_von", "gehoert", "vorgesetzt", "mutter"]);
            if both < 2 && !(named && both == 1) || both * 2 < above.len() || !named && !self.telling(child, above) {
                continue;
            }
            let pairs: BTreeSet<(&str, &str)> = self.pairs(child, parent).collect();
            // Several things are below the same one. Otherwise it is rather a successor or a substitute.
            if pairs.len() <= above.len() || !self.has_no_circle(child, parent) {
                continue;
            }
            let mut seen = HashSet::new();
            let once = (0..self.rows.len()).all(|r| seen.insert((self.value(r, child), self.valid.map(|v| self.value(r, v.0)))));
            found.push((!once, !named, Tree { child, parent, many: !once }));
        }
        found.sort_by_key(|f| (f.0, f.1));
        found.into_iter().next().map(|f| f.2)
    }

    /// Thing and what is above it. Some files name the thing itself if nothing is.
    fn pairs(&self, child: usize, parent: usize) -> impl Iterator<Item = (&'a str, &'a str)> {
        (0..self.rows.len()).map(move |r| (self.value(r, child), self.value(r, parent))).filter(|(c, p)| !p.is_empty() && c != p)
    }

    /// Of rows that hold for a time only the last one of each thing counts, since things may change places.
    fn has_no_circle(&self, child: usize, parent: usize) -> bool {
        let mut above: HashMap<&str, Vec<&str>> = HashMap::new();
        if let Some((from, _)) = self.valid {
            let mut last: HashMap<&str, usize> = HashMap::new();
            // Codes count the values in the order of the file, so days are compared as they sort.
            let day = |r: usize| self.columns[from].days.get(r).copied().unwrap_or_default();
            for r in 0..self.rows.len() {
                let e = last.entry(self.value(r, child)).or_insert(r);
                if day(r) > day(*e) {
                    *e = r;
                }
            }
            for (c, r) in last {
                let p = self.value(r, parent);
                if !p.is_empty() && p != c {
                    above.entry(c).or_default().push(p);
                }
            }
        } else {
            self.pairs(child, parent).for_each(|(c, p)| above.entry(c).or_default().push(p));
        }
        // Take away what has nothing above it, again and again. A circle remains.
        let mut below: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut open: HashMap<&str, usize> = HashMap::new();
        for (c, ps) in &above {
            *open.entry(c).or_insert(0) += ps.len();
            for p in ps {
                below.entry(p).or_default().push(c);
                open.entry(p).or_insert(0);
            }
        }
        let mut free: Vec<&str> = open.iter().filter(|(_, n)| **n == 0).map(|(v, _)| *v).collect();
        let mut done = 0;
        while let Some(v) = free.pop() {
            done += 1;
            for c in below.get(v).into_iter().flatten() {
                let n = open.get_mut(c).expect("every thing is counted");
                *n -= 1;
                if *n == 0 {
                    free.push(c);
                }
            }
        }
        done == open.len()
    }

    /// Relations between things of several types, such as machine M1 in hall H1 and hall H1 in plant W1.
    pub fn typed(&self) -> Option<Typed> {
        let names = self.names();
        let values: HashMap<usize, HashSet<&str>> = names.iter().map(|c| (*c, self.values(*c))).collect();
        let few = |c: &usize| self.columns[*c].ty == Type::TEXT && !self.columns[*c].nulls && values[c].len() <= MOST_TYPES && values[c].len() * 2 <= self.rows.len();
        let types: Vec<usize> = names.iter().copied().filter(few).collect();
        let things: Vec<usize> = names.iter().copied().filter(|c| !self.columns[*c].nulls && values[c].len() > 2).collect();
        let mut best: Option<((bool, i64), Typed)> = None;
        for (&x, &y) in types.iter().flat_map(|x| types.iter().map(move |y| (x, y))) {
            // Two types at least, and one of them on both sides: something is in the middle of a chain.
            if x == y || values[&x].is_disjoint(&values[&y]) || values[&x].union(&values[&y]).count() < 2 {
                continue;
            }
            for (&a, &b) in things.iter().flat_map(|a| things.iter().map(move |b| (a, b))) {
                if a >= b || [x, y].contains(&a) || [x, y].contains(&b) || self.columns[a].ty != self.columns[b].ty {
                    continue;
                }
                let side = |t: usize, c: usize| (0..self.rows.len()).map(|r| (self.value(r, t), self.value(r, c))).collect::<HashSet<_>>();
                let (one, other) = (side(x, a), side(y, b));
                let shared = one.intersection(&other).count();
                // The same thing must have the same type on both sides.
                if shared < 2 || shared * 2 < values[&a].intersection(&values[&b]).count() {
                    continue;
                }
                let named = [x, y].iter().any(|c| says(&self.columns[*c].raw, &["typ", "art", "klasse", "kind", "class"]));
                // With the types of the wrong side things have more than one.
                let things = values[&a].union(&values[&b]).count();
                let score = shared as i64 - (one.union(&other).count() as i64 - things as i64);
                if best.as_ref().is_none_or(|b| (named, score) > b.0) {
                    best = Some(((named, score), Typed { from: (x, a), to: (y, b), kinds: Vec::new(), sure: named }));
                }
            }
        }
        let mut t = best?.1;
        let ends = [t.from.0, t.from.1, t.to.0, t.to.1];
        let decides = |of: &dyn Fn(usize) -> Vec<&'a str>, what: &dyn Fn(usize) -> Vec<&'a str>| {
            let mut seen = HashMap::new();
            (0..self.rows.len()).all(|r| *seen.entry(of(r)).or_insert_with(|| what(r)) == what(r))
        };
        t.kinds = types.into_iter().filter(|k| !ends.contains(k) && values[k].len() > 1).filter(|k| {
            let kind = |r: usize| vec![self.value(r, *k)];
            let between = |r: usize| vec![self.value(r, t.from.0), self.value(r, t.to.0)];
            says(&self.columns[*k].raw, &["beziehung", "verkn", "relation", "rolle"]) || decides(&kind, &between) || decides(&between, &kind)
        }).collect();
        Some(t)
    }
}

/// `Merkmale` for a table of nodes, unless the project uses the names for something else.
fn node_traits(p: &Project, files: &mut Vec<(String, String)>) -> bool {
    let fit = |n: &str| p.traits.get(n).is_none_or(|t| t.ty == Type::TEXT) && !p.tables.values().any(|t| t.kind != Kind::Raw && t.fields.iter().any(|f| f.name == n));
    if !fit("knoten") || !fit("eltern") {
        return false;
    }
    for (name, label) in [("knoten", "Knoten"), ("eltern", "Übergeordnet")] {
        let file = format!("merkmale/{name}.yaml");
        if !p.traits.contains_key(name) && !files.iter().any(|f| f.0 == file) {
            files.push((file, format!("merkmal: {name}\ntyp: text\nbezeichnung: {label}\n")));
        }
    }
    true
}

fn is_taken(p: &Project, name: &str) -> bool {
    p.tables.contains_key(name) || p.views.contains_key(name) || p.reports.contains_key(name) || p.hierarchies.contains_key(name) || p.traits.contains_key(name)
}

/// The table and the hierarchy for a tree. `child` and `parent` are SQL for columns of `table`.
#[expect(clippy::too_many_arguments, reason = "each says one thing about the tree")]
fn hierarchy(p: &Project, files: &mut Vec<(String, String)>, name: &str, of: &str, table: &str, child: &str, parent: &str, only: &str, days: Option<(&str, &str)>) -> Option<String> {
    let (tree, nodes) = (format!("{name}_struktur"), format!("{name}_baum"));
    if is_taken(p, &tree) || is_taken(p, &nodes) || !node_traits(p, files) {
        return None;
    }
    let (key, more, gilt, select) = days.map_or_else(Default::default, |(from, to)| (
        format!(", {from}"), format!(", {to}"), format!("gilt: {{von: {from}, bis: {to}}}\n"), format!(", {}, {}", ident(from), ident(to))));
    files.push((format!("tabellen/{nodes}.yaml"), format!(
        "tabelle: {nodes}\nart: bestand\nschluessel: [knoten{key}]\nfelder: [eltern{more}]\n{gilt}aus: umrechnungen/{nodes}.sql\n")));
    files.push((format!("umrechnungen/{nodes}.sql"), format!("SELECT {child} AS knoten, {parent} AS eltern{select}\nFROM {}\n{only}", ident(table))));
    files.push((format!("hierarchien/{tree}.yaml"), format!("hierarchie: {tree}\nmerkmal: {of}\nbezeichnung: {}\ntabelle: {nodes}\n", quote(&format!("Struktur ({of})")))));
    Some(tree)
}

/// Whether the file has a column of its own under one of these names that cannot be a node.
fn nodes_differ(columns: &[Column]) -> bool {
    columns.iter().any(|c| ["knoten", "eltern"].contains(&c.name.as_str()) && !(c.is_trait && c.ty == Type::TEXT))
}

fn as_text(c: &Column) -> String {
    if c.ty == Type::TEXT { ident(&c.name) } else { format!("CAST({} AS VARCHAR)", ident(&c.name)) }
}

/// What a tree in the table `name` adds to its model.
pub fn tree(p: &Project, name: &str, rows: &Rows, t: &Tree) -> Model {
    let mut out = Model::default();
    let (child, parent) = (&rows.columns[t.child], &rows.columns[t.parent]);
    let (c, up) = (child.heading.trim(), parent.heading.trim());
    if t.many {
        out.questions.push(format!(
            "\"{up}\" nennt vermutlich, wozu etwas aus \"{c}\" gehört. Manches gehört zu mehreren, daraus wird keine Hierarchie. Sollen Berichte auch zeigen, was über \
             mehrere Stufen darin steckt? Dann folgt WITH RECURSIVE in einer Umrechnung den Stufen"));
        return out;
    }
    let days = rows.valid.map(|(a, b)| (rows.columns[a].name.as_str(), rows.columns[b].name.as_str()));
    let above = format!("NULLIF({}, {})", as_text(parent), as_text(child));
    if !nodes_differ(rows.columns) {
        out.tree = hierarchy(p, &mut out.files, name, &child.name, name, &as_text(child), &above, "", days);
    }
    out.questions.push(match &out.tree {
        Some(h) => format!("\"{up}\" nennt vermutlich, was über \"{c}\" steht. Daraus mache ich die Hierarchie '{h}', in der Berichte Summen über alle Ebenen zeigen. Stimmt das?"),
        None => format!("\"{up}\" nennt vermutlich, was über \"{c}\" steht. Eine Hierarchie schlage ich nicht vor, weil die Namen 'knoten' und 'eltern' oder die der neuen Dateien schon anders benutzt werden"),
    });
    out
}

/// All rows with the same types and kind.
struct Link<'a> {
    from: &'a str,
    to: &'a str,
    /// Whether `from` stands on the second side of the file.
    turned: bool,
    kinds: Vec<&'a str>,
    pairs: BTreeSet<(&'a str, &'a str)>,
}

impl Link<'_> {
    fn turn(&mut self) {
        std::mem::swap(&mut self.from, &mut self.to);
        self.turned = !self.turned;
        self.pairs = self.pairs.iter().map(|(a, b)| (*b, *a)).collect();
    }
    /// How many things there are on each side.
    fn sides(&self) -> (usize, usize) {
        let count = |second: bool| self.pairs.iter().map(|p| if second { p.1 } else { p.0 }).collect::<HashSet<_>>().len();
        (count(false), count(true))
    }
}

/// The relations of the table `name`, a tree for things within things, and a view along the longest chain.
pub fn typed(p: &Project, name: &str, rows: &Rows, t: &Typed) -> Model {
    let mut out = Model::default();
    let mut found: BTreeMap<Vec<&str>, Link> = BTreeMap::new();
    for r in 0..rows.rows.len() {
        let at = |c: usize| rows.value(r, c);
        let kinds: Vec<&str> = t.kinds.iter().map(|k| at(*k)).collect();
        let id = [vec![at(t.from.0), at(t.to.0)], kinds.clone()].concat();
        let link = found.entry(id).or_insert_with(|| Link { from: at(t.from.0), to: at(t.to.0), turned: false, kinds, pairs: BTreeSet::new() });
        link.pairs.insert((at(t.from.1), at(t.to.1)));
    }
    // From the few to the many, that is from the whole to its parts.
    let mut links: Vec<Link> = Vec::new();
    for mut l in found.into_values() {
        let (a, b) = l.sides();
        if a > b {
            l.turn();
        }
        // Some systems store each relation in both directions.
        if !links.iter().any(|o| o.from == l.from && o.to == l.to && o.pairs == l.pairs) {
            links.push(l);
        }
    }
    let list: Vec<_> = links.iter().map(|l| format!("{} und {}{} ({})", l.from, l.to, if l.kinds.is_empty() { String::new() } else { format!(" über {}", l.kinds.join(" ")) }, l.pairs.len())).collect();
    out.questions.push(format!("Die Datei verbindet Objekte verschiedener Typen: {}. Stimmt das?", list.join(", ")));

    // Between two types only the relation with the most rows leads on.
    let mut steps: Vec<&Link> = Vec::new();
    let mut by_size: Vec<&Link> = links.iter().filter(|l| l.from != l.to).collect();
    by_size.sort_by_key(|l| std::cmp::Reverse(l.pairs.len()));
    for l in by_size {
        if !steps.iter().any(|o| [o.from, o.to].contains(&l.from) && [o.from, o.to].contains(&l.to)) {
            steps.push(l);
        }
    }
    let mut chain = longest(&steps, &[]);
    if chain.is_empty() {
        return out;
    }
    let types: BTreeSet<&str> = steps.iter().flat_map(|l| [l.from, l.to]).collect();
    // A code such as M says nothing alone.
    let trait_of = |v: &str| if v.chars().count() <= 2 { name_of(&format!("{} {v}", rows.columns[t.from.0].raw)) } else { name_of(v) };
    let mut names: BTreeMap<&str, String> = BTreeMap::new();
    for v in &types {
        names.insert(v, trait_of(v));
    }
    let view = format!("{name}_kette");
    let different: BTreeSet<_> = names.values().collect();
    let clash = names.values().any(|n| rows.columns.iter().any(|c| c.name == *n) || p.hierarchies.contains_key(n)
        || p.traits.get(n).is_some_and(|t| t.ty != Type::TEXT) || p.tables.values().any(|t| t.kind != Kind::Raw && t.fields.iter().any(|f| f.name == *n)));
    if clash || different.len() < names.len() || rows.columns[t.from.1].ty != Type::TEXT || is_taken(p, &view) || is_taken(p, &format!("{view}_bericht")) {
        out.questions.push("Eine Sicht über mehrere Beziehungen schlage ich nicht vor, weil die Namen der Typen dafür nicht passen. Wie sollen sie heißen?".into());
        return out;
    }
    // Things that each member of the chain has one of add no rows.
    let single = |l: &Link| l.pairs.iter().map(|p| p.0).collect::<HashSet<_>>().len() == l.pairs.len();
    let mut on_chain: Vec<&str> = std::iter::once(chain[0].from).chain(chain.iter().map(|l| l.to)).collect();
    let main = on_chain.len();
    let mut turned: Vec<Link> = Vec::new();
    for l in &steps {
        let mut l = Link { from: l.from, to: l.to, turned: l.turned, kinds: l.kinds.clone(), pairs: l.pairs.clone() };
        if on_chain.contains(&l.to) && !on_chain.contains(&l.from) {
            l.turn();
        }
        if on_chain.contains(&l.from) && !on_chain.contains(&l.to) && single(&l) {
            on_chain.push(l.to);
            turned.push(l);
        }
    }
    chain.extend(&turned);
    let left: Vec<&str> = types.iter().copied().filter(|t| !on_chain.contains(t)).collect();
    if !left.is_empty() {
        out.questions.push(format!("Die Sicht '{view}' enthält noch nicht: {}. Brauchst du das auch?", left.join(", ")));
    }

    // What else connects two types of the chain is not in the view, and somebody might miss it.
    for l in &chain {
        let same = |o: &&Link| o.kinds != l.kinds && [(o.from, o.to), (o.to, o.from)].contains(&(l.from, l.to));
        let others: Vec<_> = links.iter().filter(same).map(|o| o.kinds.join(" ")).collect();
        if !others.is_empty() {
            out.questions.push(format!("Zwischen {} und {} gibt es mehrere Beziehungen. Die Sicht '{view}' folgt '{}', nicht: {}. Stimmt das?", l.from, l.to, l.kinds.join(" "), others.join(", ")));
        }
    }
    // The view begins at the top, so what nothing leads to is not counted.
    let mut reached: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::from([(chain[0].from, chain[0].pairs.iter().map(|p| p.0).collect())]);
    for l in &chain {
        let from = &reached[l.from];
        let to = l.pairs.iter().filter(|p| from.contains(p.0)).map(|p| p.1).collect();
        reached.insert(l.to, to);
    }
    let mut missing = Vec::new();
    for v in &on_chain {
        let all: BTreeSet<&str> = links.iter().flat_map(|l| l.pairs.iter().flat_map(move |p| [(l.from, p.0), (l.to, p.1)])).filter(|(t, _)| t == v).map(|(_, o)| o).collect();
        let left: Vec<&str> = all.difference(&reached[v]).copied().collect();
        if !left.is_empty() {
            missing.push(format!("{} von {} {v} ({}{})", left.len(), all.len(), left[..left.len().min(3)].join(", "), if left.len() > 3 { ", ..." } else { "" }));
        }
    }
    if !missing.is_empty() {
        out.questions.push(format!("Die Sicht '{view}' beginnt bei {}. Was von dort nicht erreichbar ist, fehlt darin und in ihren Anzahlen: {}. Ist das richtig?", chain[0].from, missing.join(", ")));
    }

    let text = |v: &str| format!("'{}'", v.replace('\'', "''"));
    let column = |c: usize| ident(&rows.columns[c].name);
    let is = |alias: &str, l: &Link| {
        let (a, b) = if l.turned { (l.to, l.from) } else { (l.from, l.to) };
        let ends = [(t.from.0, a), (t.to.0, b)].into_iter().chain(t.kinds.iter().copied().zip(l.kinds.iter().copied()));
        ends.map(|(c, v)| format!("{alias}{} = {}", column(c), text(v))).collect::<Vec<_>>().join(" AND ")
    };
    let side = |l: &Link, first: bool| column(if first != l.turned { t.from.1 } else { t.to.1 });
    for v in &on_chain {
        let n = &names[v];
        if !p.traits.contains_key(n) {
            out.files.push((format!("merkmale/{n}.yaml"), format!("merkmal: {n}\ntyp: text\nbezeichnung: {}\n", quote(v))));
        }
    }
    let days = rows.valid.map(|(a, b)| (rows.columns[a].name.as_str(), rows.columns[b].name.as_str()));
    // Where things of a type are below others of it, the first such type on the chain is a tree.
    for v in &on_chain {
        let Some(l) = links.iter().find(|l| l.from == *v && l.to == *v) else { continue };
        let (a, b) = if l.turned { (t.to.1, t.from.1) } else { (t.from.1, t.to.1) };
        let within = Rows { columns: rows.columns, valid: rows.valid, rows: rows.rows.iter().copied().filter(|r| {
            let at = |c: usize| r[c].trim();
            at(t.from.0) == *v && at(t.to.0) == *v && t.kinds.iter().zip(&l.kinds).all(|(k, w)| at(*k) == *w)
        }).collect() };
        let mut seen = HashSet::new();
        let once = (0..within.rows.len()).all(|r| seen.insert((within.value(r, b), rows.valid.map(|d| within.value(r, d.0)))));
        if once && within.has_no_circle(b, a) && !nodes_differ(rows.columns) {
            let above = format!("NULLIF({}, {})", column(a), column(b));
            out.tree = hierarchy(p, &mut out.files, &names[v], &names[v], name, &column(b), &above, &format!("WHERE {}\n", is("", l)), days);
            let others: Vec<_> = links.iter().filter(|o| o.from == *v && o.to == *v && o.kinds != l.kinds).map(|o| o.kinds.join(" ")).collect();
            if let Some(h) = out.tree.as_ref().filter(|_| !others.is_empty()) {
                out.questions.push(format!("Zwischen Objekten vom Typ {v} gibt es mehrere Beziehungen. Die Hierarchie '{h}' folgt '{}', nicht: {}. Stimmt das?", l.kinds.join(" "), others.join(", ")));
            }
            break;
        }
    }

    let mut select = vec![format!("b1.{} AS {}", side(chain[0], true), ident(&names[chain[0].from]))];
    let mut joins = format!("FROM {} AS b1\n", ident(name));
    let mut at: HashMap<&str, String> = HashMap::from([(chain[0].from, format!("b1.{}", side(chain[0], true)))]);
    for (i, l) in chain.iter().enumerate() {
        let alias = format!("b{}", i + 1);
        if i > 0 {
            let _ = writeln!(joins, "LEFT JOIN {} AS {alias} ON {alias}.{} = {} AND {}", ident(name), side(l, true), at[l.from], is(&format!("{alias}."), l));
        }
        let end = format!("{alias}.{}", side(l, false));
        select.push(format!("{end} AS {}", ident(&names[l.to])));
        at.insert(l.to, end);
    }
    let all: Vec<&str> = on_chain.iter().map(|v| names[v].as_str()).collect();
    let ones: Vec<_> = all.iter().map(|n| format!("1 AS anzahl_{n}")).collect();
    let note = if days.is_some() { "-- Tabellen mit 'gilt' enthalten hier nur, was am Stichtag gilt. So zählt eine Kette nur, wenn alle Glieder gelten.\n" } else { "" };
    out.files.push((format!("sichten/{view}.sql"), format!("{note}SELECT {},\n       {}\n{joins}WHERE {}\n", select.join(", "), ones.join(", "), is("b1.", chain[0]))));
    // Each thing counts once, however many rows it has.
    let mut text = format!("sicht: {view}\naus: sichten/{view}.sql\nmerkmale: [{}]\nkennzahlen:\n", all.join(", "));
    for (v, n) in on_chain.iter().zip(&all) {
        let _ = writeln!(text, "  anzahl_{n}: {{typ: ganzzahl, bezeichnung: {}, zusammenfassen: {{verschiedene: {n}}}}}", quote(&format!("Anzahl {v}")));
    }
    out.files.push((format!("sichten/{view}.yaml"), text));
    let first = if on_chain.iter().any(|v| *v == on_chain[0]) { out.tree.clone().filter(|h| *h == format!("{}_struktur", all[0])) } else { None };
    let mut drill: Vec<&str> = all[1..].to_vec();
    let other = out.tree.clone().filter(|_| first.is_none());
    drill.extend(other.as_deref());
    let figures: Vec<_> = all[1..main].iter().map(|n| format!("anzahl_{n}")).collect();
    out.files.push((format!("berichte/{view}_bericht.yaml"), format!(
        "bericht: {view}_bericht\nsicht: {view}\n{}zeilen: [{}]\naufriss: [{}]\nkennzahlen: [{}]\n",
        if days.is_some() { "stichtag: waehlbar\n" } else { "" }, first.as_deref().unwrap_or(all[0]), drill.join(", "), figures.join(", "))));
    out
}

/// The longest way along the relations that meets each type once.
fn longest<'a>(steps: &[&'a Link<'a>], so_far: &[&'a Link<'a>]) -> Vec<&'a Link<'a>> {
    let mut best = so_far.to_vec();
    // Enough for any chain a person would read.
    if so_far.len() >= 6 {
        return best;
    }
    for l in steps {
        let fits = match so_far.last() {
            None => true,
            Some(last) => last.to == l.from && so_far.iter().all(|o| o.from != l.to),
        };
        if fits {
            let way = longest(steps, &[so_far, &[*l]].concat());
            if way.len() > best.len() {
                best = way;
            }
        }
    }
    best
}

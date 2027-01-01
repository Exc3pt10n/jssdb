//! What is known about tables that come from SAP HR, whose headings say nothing to most people.
//! `HRP1000` has the objects of an organization, `HRP1001` how they belong together, `PA....` the
//! persons. The names are those of the ABAP dictionary.

use crate::model::{Kind, Project, Type};
use std::collections::BTreeMap;
use std::fmt::Write;

/// Heading, name in the model, and whether it stays text whatever is in it, since `003` is no number.
const FIELDS: [(&str, &str, bool); 38] = [
    ("MANDT", "mandant", true),
    ("PLVAR", "planvariante", true),
    ("OTYPE", "objekt_typ", true),
    ("OBJID", "objekt", true),
    ("ISTAT", "status", true),
    ("BEGDA", "gueltig_ab", false),
    ("ENDDA", "gueltig_bis", false),
    ("LANGU", "sprache", true),
    ("SPRSL", "sprache", true),
    ("SHORT", "kuerzel", true),
    ("STEXT", "name", true),
    ("RSIGN", "richtung", true),
    ("RELAT", "art", true),
    ("PRIOX", "prioritaet", true),
    ("SCLAS", "ziel_typ", true),
    ("SOBID", "ziel", true),
    ("PROZT", "prozent", false),
    ("ADATANR", "zusatz", true),
    ("CHARA", "stufe", false),
    ("INFTY", "infotyp", true),
    ("SUBTY", "subtyp", true),
    ("SEQNR", "laufnummer", true),
    ("VARYF", "ziel_ganz", true),
    ("AEDTM", "geaendert_am", false),
    ("UNAME", "geaendert_von", true),
    ("PERNR", "person", true),
    ("NACHN", "nachname", true),
    ("VORNA", "vorname", true),
    ("GBDAT", "geburtsdatum", false),
    ("USRID", "kennung", true),
    ("ORGEH", "orgeinheit", true),
    ("PLANS", "planstelle", true),
    ("STELL", "stelle", true),
    ("BUKRS", "buchungskreis", true),
    ("WERKS", "personalbereich", true),
    ("BTRTL", "personalteilbereich", true),
    ("KOSTL", "kostenstelle", true),
    ("PERSG", "mitarbeitergruppe", true),
];

/// The files that together describe an organization, in the order in which a model for them is built:
/// names first, so that what refers to them finds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    Levels,
    Objects,
    Persons,
    Relations,
}

pub fn part(head: &[String]) -> Option<Part> {
    let has = |all: &[&str]| all.iter().all(|h| head.iter().any(|x| x.trim() == *h));
    [
        (Part::Relations, &["OTYPE", "OBJID", "RSIGN", "RELAT", "SCLAS", "SOBID", "BEGDA", "ENDDA"][..]),
        (Part::Objects, &["OTYPE", "OBJID", "STEXT", "BEGDA", "ENDDA"]),
        (Part::Persons, &["PERNR", "NACHN", "BEGDA", "ENDDA"]),
        (Part::Levels, &["ADATANR", "CHARA"]),
    ].into_iter().find(|(_, all)| has(all)).map(|p| p.0)
}

/// Name and type for each heading of a table from SAP HR, nothing for others.
pub fn fields(head: &[String]) -> Vec<Option<(&'static str, Option<Type>)>> {
    let has = |h: &str| head.iter().any(|x| x.trim() == h);
    let ours = part(head).is_some() || has("BEGDA") && has("ENDDA");
    let one = |h: &String| FIELDS.iter().find(|f| ours && f.0 == h.trim()).map(|f| (f.1, f.2.then_some(Type::TEXT)));
    head.iter().map(one).collect()
}

/// Object types: letter, table, `Merkmal` and label.
const OBJECTS: [(&str, &str, &str, &str); 5] = [
    ("O", "orgeinheiten", "orgeinheit", "Organisationseinheit"),
    ("S", "planstellen", "planstelle", "Planstelle"),
    ("C", "stellen", "stelle", "Stelle"),
    ("Q", "qualifikationen", "qualifikation", "Qualifikation"),
    ("QK", "qualifikationsgruppen", "qualifikationsgruppe", "Qualifikationsgruppe"),
];

/// The rows of a file by the names of the model.
pub struct Rows<'a> {
    names: &'a [&'a str],
    rows: Vec<&'a [String]>,
}

impl<'a> Rows<'a> {
    pub fn new(names: &'a [&'a str], rows: impl Iterator<Item = &'a [String]>) -> Self {
        Rows { names, rows: rows.collect() }
    }
    fn at(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| *n == name)
    }
    /// How often each value comes.
    fn count(&self, name: &str) -> BTreeMap<&'a str, usize> {
        let mut out = BTreeMap::new();
        if let Some(i) = self.at(name) {
            self.rows.iter().for_each(|r| *out.entry(r[i].trim()).or_insert(0) += 1);
        }
        out
    }
    /// Keep the rows of one client, plan version, status and language, and say so in SQL.
    fn only_current(&mut self, languages: bool, questions: &mut Vec<String>) -> Vec<String> {
        let mut out = Vec::new();
        for (name, wanted, what) in [("mandant", "", "Mandanten"), ("planvariante", "01", "Planvarianten"), ("status", "1", "Status"), ("sprache", "D", "Sprachen")] {
            if name == "sprache" && !languages {
                continue;
            }
            let all = self.count(name);
            // Without any value there is nothing to choose from.
            let Some(most) = all.iter().filter(|(v, _)| !v.is_empty()).max_by_key(|(_, n)| **n).map(|(v, _)| *v) else { continue };
            // An export through a spreadsheet loses the zeros in front.
            let value = all.keys().copied().find(|v| !wanted.is_empty() && v.trim_start_matches('0') == wanted.trim_start_matches('0')).unwrap_or(most);
            if all.len() > 1 {
                let found: Vec<_> = all.keys().map(|v| format!("'{v}'")).collect();
                questions.push(format!("Es gibt mehrere {what}: {}. Ich nehme nur '{value}'. Stimmt das?", found.join(", ")));
            }
            out.push(format!("{name} = {}", text(value)));
            let i = self.at(name).unwrap_or_default();
            self.rows.retain(|r| r[i].trim() == value);
        }
        out
    }
    /// How a relation from objects of type `from` to those of type `to` is written here.
    /// SAP stores each one in both directions, but an extract may have only one of them.
    fn link(&self, from: &str, to: &str, art: &str) -> Option<Link> {
        let [a, b, sign, kind] = ["objekt_typ", "ziel_typ", "richtung", "art"].map(|n| self.at(n));
        let (a, b, sign, kind) = (a?, b?, sign?, kind?);
        let mut found: BTreeMap<(bool, &str, &str), usize> = BTreeMap::new();
        for r in self.rows.iter().filter(|r| r[kind].trim().trim_start_matches('0') == art.trim_start_matches('0')) {
            let types = (r[a].trim(), r[b].trim());
            for turned in [false, true] {
                if types == if turned { (to, from) } else { (from, to) } {
                    *found.entry((turned, r[sign].trim(), r[kind].trim())).or_insert(0) += 1;
                }
            }
        }
        // Between objects of one type both directions look alike: B leads down from the upper one.
        if from == to {
            found.retain(|(turned, sign, _), _| *turned == (*sign == "A"));
        }
        let ((turned, sign, art), _) = found.into_iter().max_by_key(|((turned, ..), n)| (*n, !*turned))?;
        let (first, second) = if turned { (to, from) } else { (from, to) };
        Some(Link {
            from: if turned { "ziel" } else { "objekt" },
            to: if turned { "objekt" } else { "ziel" },
            is: [("objekt_typ", first), ("richtung", sign), ("art", art), ("ziel_typ", second)].map(|(c, v)| (c, text(v))).into(),
        })
    }
}

struct Link {
    /// The columns with the two objects.
    from: &'static str,
    to: &'static str,
    is: Vec<(&'static str, String)>,
}

impl Link {
    fn on(&self, alias: &str) -> String {
        self.is.iter().map(|(c, v)| format!("{alias}.{c} = {v}")).collect::<Vec<_>>().join(" AND ")
    }
}

fn text(v: &str) -> String {
    format!("'{}'", v.replace('\'', "''"))
}

#[derive(Default)]
pub struct Model {
    pub files: Vec<(String, String)>,
    pub questions: Vec<String>,
    /// The condition for the rows of the table itself.
    pub only: Vec<String>,
}

fn new_trait(p: &Project, out: &mut Model, name: &str, label: &str, more: &str) {
    if !p.traits.contains_key(name) && !out.files.iter().any(|f| f.0 == format!("merkmale/{name}.yaml")) {
        let ty = if name.starts_with("gueltig_") { "datum" } else { "text" };
        out.files.push((format!("merkmale/{name}.yaml"), format!("merkmal: {name}\ntyp: {ty}\nbezeichnung: {label}\n{more}")));
    }
}

/// Whether each `Merkmal` is new or already there as a text.
fn usable(p: &Project, names: &[&str]) -> bool {
    names.iter().all(|n| p.traits.get(*n).is_none_or(|t| t.ty == Type::TEXT)
        && !p.tables.values().any(|t| t.kind != Kind::Raw && t.fields.iter().any(|f| f.name == *n)))
}

/// A table with the names of each type of object, instead of one for all. None if the project uses their names already.
pub fn objects(p: &Project, raw: &str, rows: &mut Rows) -> Option<Model> {
    let mut out = Model::default();
    let only = rows.only_current(true, &mut out.questions);
    let there = rows.count("objekt_typ");
    let here: Vec<_> = OBJECTS.iter().filter(|o| there.contains_key(o.0)).collect();
    if here.is_empty() || here.iter().any(|(_, table, of, _)| p.tables.contains_key(*table) || p.views.contains_key(*table) || !usable(p, &[of, &format!("{of}_name")])) {
        return None;
    }
    for (letter, table, of, label) in here {
        let lines = format!("stammdaten: {table}\ntext: {of}_name\n");
        if p.traits.contains_key(*of) {
            out.questions.push(format!("Damit Berichte Namen zu '{of}' zeigen, ergänze merkmale/{of}.yaml um diese zwei Zeilen, falls sie fehlen: {}", lines.trim_end().replace('\n', " und ")));
        }
        new_trait(p, &mut out, of, label, &lines);
        new_trait(p, &mut out, &format!("{of}_name"), &format!("Name ({label})"), "");
        out.files.push((format!("tabellen/{table}.yaml"), format!(
            "tabelle: {table}\nart: bestand\nschluessel: [{of}, gueltig_ab]\nfelder: [gueltig_bis, {of}_name]\ngilt: {{von: gueltig_ab, bis: gueltig_bis}}\naus: umrechnungen/{table}.sql\n")));
        let only: Vec<_> = std::iter::once(format!("objekt_typ = '{letter}'")).chain(only.iter().cloned()).collect();
        out.files.push((format!("umrechnungen/{table}.sql"), format!(
            "SELECT objekt AS {of}, gueltig_ab, gueltig_bis, name AS {of}_name\nFROM {raw}\nWHERE {}\n", only.join(" AND "))));
    }
    let others: Vec<_> = there.keys().filter(|t| !OBJECTS.iter().any(|o| o.0 == **t)).map(|t| format!("'{t}'")).collect();
    if !others.is_empty() {
        out.questions.push(format!("Objekte vom Typ {} bekommen noch keine Tabelle. Brauchst du sie?", others.join(", ")));
    }
    for (day, label) in [("gueltig_ab", "Gültig ab"), ("gueltig_bis", "Gültig bis")] {
        new_trait(p, &mut out, day, label, "");
    }
    Some(out)
}

/// The key of the table with the relations, besides the first day.
pub const RELATION: [&str; 6] = ["objekt_typ", "objekt", "richtung", "art", "ziel_typ", "ziel"];

/// What the relations in `table` say about who works where, and what they can and must be able to do.
pub fn relations(p: &Project, table: &str, rows: &mut Rows) -> Model {
    let mut out = Model::default();
    out.only = rows.only_current(false, &mut out.questions);
    let [Some(unit), Some(holder)] = [rows.link("O", "S", "003"), rows.link("S", "P", "008")] else {
        out.questions.push("Ich finde keine Verknüpfungen von Organisationseinheit zu Planstelle (003) und von Planstelle zu Person (008). Deshalb schlage ich keine Sicht vor. \
                            Welche Objekte sind verbunden?".into());
        return out;
    };
    let (job, tree) = (rows.link("S", "C", "007"), rows.link("O", "O", "002"));
    let needs: Vec<_> = [("S", "planstelle"), ("C", "stelle")].into_iter().filter(|(l, _)| *l == "S" || job.is_some())
        .filter_map(|(l, of)| Some((of, rows.link(l, "Q", "031")?))).collect();
    let has = rows.link("P", "Q", "032").filter(|_| !needs.is_empty());
    let traits: Vec<&str> = ["orgeinheit", "planstelle"].into_iter().chain(job.is_some().then_some("stelle")).chain(["person"]).chain(has.is_some().then_some("qualifikation")).collect();
    let share = rows.at("prozent").is_some();
    let levels = p.tables.iter().find(|(_, t)| t.kind != Kind::Raw && t.key.len() == 1 && t.key[0].0 == "zusatz" && t.fields.iter().any(|f| f.name == "stufe"))
        .map(|t| t.0.as_str()).filter(|_| rows.at("zusatz").is_some());

    let taken = ["besetzung", "abgleich", "organisation_baum"].iter().any(|n| p.views.contains_key(*n) || p.tables.contains_key(*n))
        || ["besetzungen", "qualifikationen", "luecken", "verlauf"].iter().any(|n| p.reports.contains_key(*n))
        || p.hierarchies.contains_key("organisation") || p.traits.contains_key("organisation") || p.overviews.contains_key("personal")
        || ["knoten", "eltern"].iter().any(|n| !usable(p, &[n]))
        || !usable(p, &traits);
    if taken {
        out.questions.push("Eine Sicht von der Organisationseinheit bis zur Person schlage ich nicht vor, weil das Projekt Namen dafür schon anders benutzt".into());
        return out;
    }
    let label = |of: &str| OBJECTS.iter().find(|o| o.2 == of).map_or("Person", |o| o.3);
    for of in &traits {
        new_trait(p, &mut out, of, label(of), "");
    }
    let without: Vec<_> = traits.iter().filter(|t| p.traits.get(**t).is_none_or(|t| t.master.is_none())).map(|t| label(t)).collect();
    if !without.is_empty() {
        out.questions.push(format!("Berichte zeigen nur Nummern für: {}. Die Namen stehen in HRP1000 und PA0002. Gibt es diese Dateien?", without.join(", ")));
    }

    let mut row = "orgeinheit";
    if let Some(t) = &tree {
        row = "organisation";
        new_trait(p, &mut out, "knoten", "Einheit", "");
        new_trait(p, &mut out, "eltern", "Übergeordnete Einheit", "");
        out.files.push(("tabellen/organisation_baum.yaml".into(),
            "# Jede Einheit unter der, zu der sie am Stichtag gehört\ntabelle: organisation_baum\nart: bestand\nschluessel: [knoten, gueltig_ab]\nfelder: [eltern, gueltig_bis]\n\
             gilt: {von: gueltig_ab, bis: gueltig_bis}\naus: umrechnungen/organisation_baum.sql\n".into()));
        out.files.push(("umrechnungen/organisation_baum.sql".into(), format!(
            "SELECT b.{} AS knoten, b.{} AS eltern, b.gueltig_ab, b.gueltig_bis\nFROM {table} AS b\nWHERE {}\n", t.to, t.from, t.on("b"))));
        out.files.push(("hierarchien/organisation.yaml".into(),
            "hierarchie: organisation\nmerkmal: orgeinheit\nbezeichnung: Organisation\ntabelle: organisation_baum\n".into()));
    }

    let (more, join) = job.as_ref().map_or((String::new(), String::new()), |j| (
        format!("sc.{} AS stelle, ", j.to),
        format!("LEFT JOIN {table} AS sc ON sc.{} = os.{} AND {}\n", j.from, unit.to, j.on("sc")),
    ));
    let chain = format!("os.{} AS orgeinheit, os.{} AS planstelle, {more}sp.{} AS person", unit.from, unit.to, holder.to);
    let held = format!("{table} AS sp ON sp.{} = os.{} AND {}\n{join}WHERE {}", holder.from, unit.to, holder.on("sp"), unit.on("os"));
    let places: Vec<_> = traits.iter().copied().filter(|t| *t != "qualifikation").collect();
    let percent = if share { ",\n       COALESCE(sp.prozent, 0) AS besetzung" } else { "" };
    out.files.push(("sichten/besetzung.sql".into(), format!(
        "-- Tabellen mit 'gilt' enthalten hier nur, was am Stichtag gilt. So zählt eine Kette nur, wenn alle Glieder gelten.\n\
         SELECT {chain},\n       1 AS planstellen, 1 AS personen{percent}\nFROM {table} AS os\nLEFT JOIN {held}\n")));
    let percent = if share { "  besetzung: {typ: \"dezimal(5,2)\", bezeichnung: Besetzung, einheit: \"%\"}\n" } else { "" };
    out.files.push(("sichten/besetzung.yaml".into(), format!(
        "# Eine Zeile je Planstelle und Person, auch für unbesetzte Planstellen\nsicht: besetzung\naus: sichten/besetzung.sql\nmerkmale: [{}]\nkennzahlen:\n\
         \x20 planstellen: {{typ: ganzzahl, bezeichnung: Planstellen, zusammenfassen: {{verschiedene: planstelle}}}}\n\
         \x20 personen: {{typ: ganzzahl, bezeichnung: Personen, zusammenfassen: {{verschiedene: person}}}}\n{percent}", places.join(", "))));
    let drill = |rows: &[&str]| traits.iter().copied().filter(|t| !rows.contains(t)).collect::<Vec<_>>().join(", ");
    let drill_places = places.iter().copied().filter(|t| !["planstelle", "person"].contains(t)).collect::<Vec<_>>().join(", ");
    out.files.push(("berichte/besetzungen.yaml".into(), format!(
        "bericht: besetzungen\ntitel: Besetzung der Planstellen\nsicht: besetzung\nstichtag: waehlbar\nzeilen: [{row}, planstelle, person]\naufriss: [{}]\nkennzahlen: [planstellen, personen{}]\n",
        if row == "orgeinheit" { drill_places.replace("orgeinheit, ", "").replace("orgeinheit", "") } else { drill_places }, if share { ", besetzung" } else { "" })));

    let Some(has) = has else {
        out.questions.push("Verlangte Qualifikationen (031) und vorhandene (032) finde ich nicht beide. Deshalb zeigt der Bericht nur die Besetzung".into());
        return out;
    };
    // Relations of qualifications, with their levels if there are any.
    let level = levels.map_or("0".to_string(), |_| "COALESCE(a.stufe, 0)".into());
    let find = |l: &Link, as_: &str| {
        let more = levels.map_or(String::new(), |t| format!(" LEFT JOIN {t} AS a ON a.zusatz = q.zusatz"));
        format!("SELECT q.{} AS {as_}, q.{} AS qualifikation, {level} AS stufe FROM {table} AS q{more} WHERE {}", l.from, l.to, q_on(l))
    };
    let parts: Vec<_> = needs.iter().map(|(of, l)| format!(
        "    SELECT b.planstelle, q.qualifikation, q.stufe, {} AS eigene FROM kette AS b JOIN ({}) AS q ON q.{of} = b.{of}",
        if *of == "planstelle" { "q.stufe" } else { "CAST(NULL AS BIGINT)" }, find(l, of))).collect();
    out.files.push(("sichten/abgleich.sql".into(), format!(
        "WITH kette AS (\n  SELECT {chain}\n  FROM {table} AS os\n  JOIN {}\n),\nverlangt AS (\n\
         \x20 -- Die Planstelle erbt von der Stelle. Verlangen beide dasselbe, zählt ihre eigene Stufe, auch eine niedrigere.\n\
         \x20 SELECT planstelle, qualifikation, COALESCE(MAX(eigene), MAX(stufe)) AS stufe\n  FROM (\n{}\n  ) AS alle\n  GROUP BY planstelle, qualifikation\n),\nvorhanden AS (\n\
         \x20 SELECT person, qualifikation, MAX(stufe) AS stufe FROM ({}) AS q GROUP BY person, qualifikation\n)\n\
         SELECT {}, v.qualifikation, 1 AS personen,\n       1 AS verlangt, CASE WHEN h.stufe >= v.stufe THEN 1 ELSE 0 END AS erfuellt\n\
         FROM kette AS b\nJOIN verlangt AS v ON v.planstelle = b.planstelle\nLEFT JOIN vorhanden AS h ON h.person = b.person AND h.qualifikation = v.qualifikation\n",
        held.replace('\n', "\n  "), parts.join("\n    UNION ALL\n"), find(&has, "person"), places.iter().map(|t| format!("b.{t}")).collect::<Vec<_>>().join(", "))));
    out.files.push(("sichten/abgleich.yaml".into(), format!(
        "# Eine Zeile je Planstelle, Person und verlangter Qualifikation, so wie es am Stichtag ist\nsicht: abgleich\naus: sichten/abgleich.sql\nmerkmale: [{}]\nkennzahlen:\n\
         \x20 personen: {{typ: ganzzahl, bezeichnung: Personen, zusammenfassen: {{verschiedene: person}}}}\n\
         \x20 verlangt: {{typ: ganzzahl, bezeichnung: Verlangt}}\n  erfuellt: {{typ: ganzzahl, bezeichnung: Erfüllt}}\n", traits.join(", "))));
    const FIGURES: &str = "berechnet:\n  luecken: {formel: verlangt - erfuellt, nachkommastellen: 0, bezeichnung: Lücken}\n\
                           \x20 grad: {formel: 100 * erfuellt / verlangt, nachkommastellen: 1, einheit: \"%\", bezeichnung: Erfüllungsgrad}\n";
    let mut report = |name: &str, title: &str, rows: &str, more: &str, end: &str| {
        let named: Vec<_> = rows.split(", ").collect();
        let tree = if tree.is_some() && !named.contains(&"organisation") { "organisation, " } else { "" };
        let mut text = format!("bericht: {name}\ntitel: {title}\nsicht: abgleich\nstichtag: waehlbar\n{more}zeilen: [{rows}]\naufriss: [{tree}{}]\n", drill(&named));
        let _ = write!(text, "kennzahlen: [{}verlangt, erfuellt]\n{FIGURES}{end}", if more.is_empty() { "personen, " } else { "" });
        out.files.push((format!("berichte/{name}.yaml"), text));
    };
    report("qualifikationen", "Qualifikationen nach Organisation", row, "", "zwischensummen: ja\n");
    report("luecken", "Lücken je Person", "person, qualifikation", "", "");
    report("verlauf", "Erfüllungsgrad im Verlauf", "orgeinheit", "verlauf: {schritt: monat, anzahl: 12}\n", "diagramm: {art: linien, kennzahlen: [grad]}\n");
    out.files.push(("uebersichten/personal.yaml".into(), format!(
        "uebersicht: personal\ntitel: Qualifikationen\nstichtag: waehlbar\nfilter: [{row}]\nkacheln:\n  - {{bericht: qualifikationen, als: zahl, breite: ganz}}\n\
         \x20 - {{bericht: verlauf, breite: ganz}}\n  - qualifikationen\n  - luecken\n")));
    out.questions.push(match levels {
        Some(_) => "Eine Qualifikation gilt als erfüllt, wenn die Stufe der Person mindestens so hoch ist wie die verlangte. Stimmt das, oder ist bei euch eine kleinere Zahl besser?".into(),
        None => "Eine Qualifikation gilt als erfüllt, sobald die Person sie hat, egal in welcher Stufe. Die Stufen stehen in HRPAD31. Gibt es diese Datei?".to_string(),
    });
    out
}

fn q_on(l: &Link) -> String {
    l.on("q")
}

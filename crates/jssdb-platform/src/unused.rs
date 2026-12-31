//! What a model has that nothing uses: left behind by a proposal, or by a report that is gone. And the
//! figures that no report shows yet, because the next one can begin with them.

use crate::model::{Kind, Problem, Project};
use crate::uses::{Part, Uses, What};
use std::collections::BTreeSet;

/// More would hide what else `pruefen` says.
const MOST: usize = 5;

/// Tables and views that lead to nothing that people see. Whoever describes a table, or
/// names it in the description of another, keeps it on purpose.
pub fn find(p: &Project) -> Vec<Problem> {
    // A model that is not finished yet uses little.
    if p.reports.is_empty() && p.plannings.is_empty() {
        return Vec::new();
    }
    let uses = Uses::of(p);
    let used: BTreeSet<Part> = uses.direct().filter(|(of, by, ..)| of.whole() != by.whole()).map(|(of, ..)| of.whole()).collect();
    let mut out = Vec::new();
    for (what, why) in [
        (What::Table, "liest niemand: keine Sicht, keine andere Tabelle und kein Merkmal"),
        (What::View, "nutzt kein Bericht und keine Planung"),
    ] {
        for name in p.names(what).into_iter().filter(|n| !used.contains(&Part::new(what, n))) {
            let line = match p.tables.get(name).filter(|_| what == What::Table) {
                Some(t) if !t.about.is_empty() || p.tables.values().any(|o| crate::twice::names(&o.about, name)) => continue,
                Some(t) => t.line,
                None => p.views[name].line,
            };
            out.push(Problem { file: format!("{}/{name}.yaml", what.folder()), line, message: format!(
                "'{name}' {why}. Bau den nächsten Bericht darauf auf, oder lösche es, wenn es niemand braucht") });
        }
    }
    let more = out.len().saturating_sub(MOST);
    out.truncate(MOST);
    if let (Some(last), true) = (out.last_mut(), more > 0) {
        last.message.push_str(&format!(" (Noch {more} Teile nutzt nichts)"));
    }
    out
}

/// The figures that no report or planning shows, each with a table that has it.
pub fn not_shown(p: &Project) -> Option<String> {
    if p.reports.is_empty() {
        return None;
    }
    let uses = Uses::of(p);
    let seen = |part: Part| uses.affected(&[part]).iter().any(|a| !matches!(a.part.what, What::Table | What::View | What::Trait | What::Role));
    let tables = p.tables.iter().filter(|(_, t)| t.kind != Kind::Raw);
    let all: Vec<_> = tables.flat_map(|(n, t)| t.fields.iter().map(move |f| (n, &f.name))).filter(|(t, f)| !seen(Part::column(What::Table, t, f)))
        .map(|(t, f)| format!("{f} (Tabelle {t})")).collect();
    let more = if all.len() > MOST { format!(" und {} weitere", all.len() - MOST) } else { String::new() };
    (!all.is_empty()).then(|| format!("Schon geladen, aber noch in keinem Bericht: {}{more}", all[..all.len().min(MOST)].join(", ")))
}

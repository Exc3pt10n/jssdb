//! What one person may see and do, and through which role, for the administration.
//!
//! Whether something is allowed is asked from the same `Rights` that guard every page, so this cannot say
//! something else than what holds. Here it is only found out which roles are behind it, and what stands in the way.

use super::admin::{maybe, texts};
use super::{App, Failure, Person, Web, damaged, needed, wrong};
use crate::access::{EVERYTHING, Limits, Reach, Rights, assigned};
use crate::build::load_own;
use crate::export::{measure_label, trait_label};
use crate::http::{Request, list, text};
use crate::model::{Grant, Project, Report, Role, Type};
use crate::transport::Transport;
use crate::upload;
use jssdb_storage::Database;

/// More values are only counted.
const SHOWN: usize = 12;

/// Somebody's roles that the model has, with the values that each allows, and everything needed to explain them.
struct Explained<'a> {
    p: &'a Project,
    db: &'a Database,
    user: &'a str,
    rights: Rights<'a>,
    /// The names of the roles in `rights`, in the same order.
    names: Vec<&'a str>,
}

/// Names one after the other, at most `SHOWN` of them.
fn some(all: &[String]) -> String {
    let more = if all.len() > SHOWN { format!(" und {} weitere", all.len() - SHOWN) } else { String::new() };
    format!("{}{more}", all.iter().take(SHOWN).map(String::as_str).collect::<Vec<_>>().join(", "))
}

fn role_named(names: &[&str]) -> String {
    match names {
        [one] => format!("die Rolle {one}"),
        all => format!("die Rollen {}", all.join(", ")),
    }
}

impl<'a> Explained<'a> {
    fn of(p: &'a Project, roles: &'a [String], user: &'a str, db: &'a Database) -> Explained<'a> {
        let names = roles.iter().filter(|r| p.roles.contains_key(*r)).map(String::as_str).collect();
        Explained { p, db, user, rights: Rights::of(p, roles, user, db), names }
    }

    /// Name, role and values of each role that fits. Empty for the role `alles`, which needs no explanation.
    fn roles(&self, fits: impl Fn(&Role) -> bool) -> Vec<(&'a str, &'a Role, &Limits)> {
        let Rights::Roles(all) = &self.rights else { return Vec::new() };
        self.names.iter().zip(all).filter(|(_, (r, _))| fits(r)).map(|(n, (r, l))| (*n, *r, l)).collect()
    }

    fn who(&self, fits: impl Fn(&Role) -> bool) -> Vec<&'a str> {
        self.roles(fits).into_iter().map(|r| r.0).collect()
    }

    /// The roles through which people see or change rows. What they see together is `reach`.
    fn through(&self, reach: &Reach, fits: impl Fn(&Role) -> bool) -> String {
        let of = self.who(fits);
        let kind = match reach {
            Reach::Nothing => "keine",
            Reach::All => "alle",
            // A list without values lets no row through.
            Reach::Some(roles) if roles.iter().all(|r| r.iter().any(|l| l.1.is_empty())) => "leer",
            Reach::Some(_) => "teil",
        };
        format!("{{\"zeilen\":\"{kind}\",\"durch\":{}}}", texts(of))
    }

    /// One text for each of the `werte` of a role: what it allows today.
    fn limits(&self, r: &Role, limits: &Limits) -> Vec<String> {
        r.values.iter().zip(limits).map(|((name, grant), (of, values))| {
            let label = trait_label(self.p, name);
            let (names, from) = match grant {
                Grant::These(names) => (names.iter().map(|n| n.0.clone()).collect(), String::new()),
                Grant::Table((table, _)) => match assigned(self.p, table, of, self.user, self.db) {
                    Ok(names) if names.is_empty() => return format!("{label}: nichts, weil in '{table}' heute nichts für '{}' steht", self.user),
                    Ok(names) => (names, format!(", aus '{table}'")),
                    Err(e) => return format!("{label}: nichts, weil sich '{table}' nicht lesen lässt: {e}"),
                },
            };
            let is_tree = self.p.hierarchies.contains_key(name);
            if values.is_empty() {
                let why = if is_tree { "das gibt es in der Hierarchie heute nicht, oder darunter steht kein Wert" } else { "das ist kein gültiger Wert" };
                return format!("{label}: nichts. Erlaubt wäre {}, aber {why}", some(&names));
            }
            if is_tree {
                let below = if values.len() == 1 { "1 Wert".into() } else { format!("{} Werte", values.len()) };
                return format!("{label}: {} ({below}){from}", some(&names));
            }
            let field = self.p.traits.get(of).map_or(Type::TEXT, |t| t.ty).field(of, true);
            format!("{label}: {}{from}", some(&values.iter().map(|v| field.show(v)).collect::<Vec<_>>()))
        }).collect()
    }

    /// The figures of a report that somebody does not see, each with the reason.
    fn hidden(&self, name: &str, report: &Report) -> Vec<String> {
        let gone = self.rights.hidden(self.p, report, name);
        let all = report.measures.iter().map(|m| &m.0).chain(report.computed.iter().map(|c| &c.name));
        // A planning can stand beside a figure that the report does not show itself.
        let plans = report.plans.iter().filter_map(|(plan, _, _)| self.p.plannings.get(plan)).map(|plan| &plan.measure.0);
        let mut names: Vec<&String> = Vec::new();
        for n in all.chain(plans).filter(|n| gone.contains(n)) {
            if !names.contains(&n) {
                names.push(n);
            }
        }
        names.into_iter().map(|m| {
            let here = self.roles(|r| r.reports.has(name));
            let (hides, shows): (Vec<_>, Vec<_>) = here.iter().partition(|(_, r, _)| {
                let names: Vec<&str> = r.hidden.iter().map(|h| h.0.as_str()).collect();
                report.parted(self.p, &names).1.contains(m)
            });
            let directly: Vec<&str> = hides.iter().filter(|(_, r, _)| r.hidden.iter().any(|h| h.0 == *m)).map(|r| r.0).collect();
            let why = if directly.is_empty() {
                format!("wird aus Verborgenem berechnet. Das verbirgt {}", role_named(&hides.iter().map(|r| r.0).collect::<Vec<_>>()))
            } else {
                format!("verborgen durch {}", role_named(&directly))
            };
            let but = match shows.iter().map(|r| r.0).collect::<Vec<_>>() {
                other if other.is_empty() => String::new(),
                other => format!(". Woanders ist sie erlaubt ({}), aber nicht für alle diese Zeilen", other.join(", ")),
            };
            format!("{}: {why}{but}", measure_label(self.p, &report.view.0, &report.computed, m))
        }).collect()
    }

    /// Why a role with `alle` leaves something out, or that no role allows it.
    fn nobody_allows(&self, what: &str, name: &str) -> String {
        let out = self.roles(|_| true).into_iter().find_map(|(role, r, _)| {
            let (_, _, lacks, _) = r.left_out.iter().find(|l| l.0 == what && l.1 == name)?;
            Some(format!("Die Rolle {role} ist auf Werte von {} begrenzt. Die gibt es hier nicht, deshalb lässt sie das aus", trait_label(self.p, lacks)))
        });
        out.unwrap_or_else(|| "Keine Rolle erlaubt es".into())
    }

    fn reports(&self) -> (Vec<String>, Vec<String>) {
        let (mut seen, mut refused) = (Vec::new(), Vec::new());
        for (name, report) in &self.p.reports {
            let reach = self.rights.report(self.p, name);
            if reach != Reach::Nothing {
                seen.push(format!("{{\"name\":{},\"titel\":{},\"sehen\":{},\"verborgen\":{}}}", text(name), text(&report.title),
                    self.through(&reach, |r| r.reports.has(name)), texts(self.hidden(name, report))));
                continue;
            }
            let why = match self.who(|r| r.reports.has(name)) {
                none if none.is_empty() => self.nobody_allows("berichte", name),
                // Each with its own reason, because not every role that allows the report hides something.
                _ => format!("Alle Kennzahlen darin sind verborgen. {}", self.hidden(name, report).join(". ")),
            };
            refused.push(texts(["Bericht", &report.title, name, &why]));
        }
        (seen, refused)
    }

    fn plannings(&self) -> (Vec<String>, Vec<String>) {
        let (mut seen, mut refused) = (Vec::new(), Vec::new());
        for (name, plan) in &self.p.plannings {
            let (reach, change) = (self.rights.planning(self.p, name), self.rights.change(self.p, name));
            if reach == Reach::Nothing {
                let granted = |r: &Role| r.plannings.has(name) || r.views.has(name);
                let why = match self.who(granted) {
                    _ if plan.off => "Sie ist im Modell abgeschaltet, für alle".into(),
                    none if none.is_empty() => self.nobody_allows("planungen", name),
                    some => format!("Ihre Kennzahl {} ist verborgen, durch {}", measure_label(self.p, &plan.view.0, &[], &plan.measure.0), role_named(&some)),
                };
                refused.push(texts(["Planung", &plan.title, name, &why]));
                continue;
            }
            let mut more = Vec::new();
            if change == Reach::All {
                more.push("Ist-Werte übernehmen".to_string());
                more.extend(plan.approval.map(|_| "einreichen".into()));
            }
            let mut whole = |what: &str, may: bool, right: &dyn Fn(&Role) -> bool| {
                let of = self.who(|r| right(r) && (r.plannings.has(name) || r.views.has(name)));
                match (may, of.is_empty()) {
                    (true, _) => more.push(format!("{what}, durch {}", role_named(&of))),
                    (false, false) => more.push(format!("nicht {what}: Das erlaubt zwar {}, es geht aber nur mit Blick auf alle Zeilen", role_named(&of))),
                    (false, true) => {}
                }
            };
            if plan.approval.is_some() {
                whole("freigeben", self.rights.approve(self.p, name), &|r| r.approve);
            }
            whole("sperren", self.rights.lock(self.p, name), &|r| r.lock);
            seen.push(format!("{{\"name\":{},\"titel\":{},\"sehen\":{},\"aendern\":{},\"mehr\":{}}}", text(name), text(&plan.title),
                self.through(&reach, |r| self.p.role_sees(r, name)), self.through(&change, |r| self.p.role_changes(r, name)), texts(more)));
        }
        (seen, refused)
    }

    /// What else there is to do: what it is, whether they may, and through what or why not.
    fn others(&self, releases: bool) -> Vec<String> {
        let line = |what: &str, may: bool, why: String| list([text(what), may.to_string(), text(&why)]);
        let none = || "Keine Rolle erlaubt es".to_string();
        let through = |of: Vec<&str>| format!("Durch {}", role_named(&of));
        let is_limited = !self.who(|r| !r.values.is_empty() || !r.hidden.is_empty()).is_empty();
        let load = match self.rights.load() {
            false => none(),
            // They contain what was wrong with single rows.
            true if is_limited => format!("{}. In den Meldungen der Läufe können auch Werte stehen, die Berichte dieser Person nicht zeigen", through(self.who(|r| r.load))),
            true => through(self.who(|r| r.load)),
        };
        let mut out = vec![line("Daten laden und Meldungen der Läufe lesen", self.rights.load(), load)];
        let files: Vec<String> = self.p.tables.iter().filter(|(n, t)| upload::takes(t) && self.rights.upload(n)).map(|(n, _)| {
            format!("{n} (durch {})", role_named(&self.who(|r| r.uploads.has(n))))
        }).collect();
        out.push(line("Dateien hochladen", !files.is_empty(), if files.is_empty() { none() } else { format!("Für {}", files.join(", ")) }));
        let test_data = self.rights.test_data();
        out.push(line("Testdaten holen", test_data, if test_data { through(self.who(|r| r.test_data)) } else { none() }));
        if releases {
            out.push(line("Stände freigeben", true, "Steht auf dem Server als Freigeber, nicht in einer Rolle".into()));
        }
        out
    }

    /// Pages with tiles, of which people see those whose report they see.
    fn overviews(&self) -> Vec<String> {
        self.p.overviews.iter().map(|(n, o)| {
            let seen = o.tiles.iter().filter(|t| self.rights.report(self.p, &t.report.0) != Reach::Nothing).count();
            list([text(n), text(&o.title), text(&seen.to_string()), text(&o.tiles.len().to_string())])
        }).collect()
    }
}

impl Web {
    /// What the person called `name` may see and do, and why.
    pub(super) fn explain_rights(&self, r: &Request) -> Result<String, Failure> {
        let name = needed(r, "name")?;
        let users = self.users.read().map_err(wrong)?.unwrap_or_default();
        let gone = || wrong(format!("den Nutzer '{name}' gibt es nicht"));
        let (roles, groups) = match users.get(name) {
            Some(u) => (u.roles.clone(), None),
            None => {
                let company = self.company().map_err(wrong)?.ok_or_else(gone)?;
                let known = company.people().map_err(wrong)?.remove(name).ok_or_else(gone)?;
                (known.roles, Some(company.groups))
            }
        };
        let (p, db) = {
            let app: &App = &self.app();
            (app.project.clone(), app.store.database().clone())
        };
        load_own(&db).map_err(|e| ("500 Internal Server Error", damaged(&e)))?;
        let releases = Transport::of(&self.root).may_release(name);
        let x = Explained::of(&p, &roles, name, &db);
        // Several groups can give the same role, and which of them somebody is in is known only to the company.
        let from = |role: &String| groups.iter().flatten().filter(|(_, all)| all.contains(role)).map(|(g, _)| g.clone()).collect::<Vec<_>>();
        let role = |n: &String| {
            let found = x.roles(|_| true).into_iter().find(|r| r.0 == n);
            let (rows, hidden) = found.map_or((Vec::new(), None), |(_, r, limits)| {
                let hidden = r.hidden.iter().map(|h| h.0.clone()).collect::<Vec<_>>();
                (x.limits(r, limits), (!hidden.is_empty()).then(|| hidden.join(", ")))
            });
            format!("{{\"name\":{},\"fehlt\":{},\"gruppen\":{},\"zeilen\":{},\"verborgen\":{}}}", text(n), n != EVERYTHING && !p.roles.contains_key(n), texts(from(n)), texts(rows), maybe(hidden))
        };
        let all = matches!(x.rights, Rights::Everything);
        let shared = format!("\"name\":{},\"firma\":{},\"rollen\":{},\"alles\":{all},\"gibt_frei\":{releases}", text(name), groups.is_some(), list(roles.iter().map(role)));
        if all {
            // The same question as before each change, asked for this person.
            let person = Person { name: name.into(), roles: roles.clone(), token: String::new(), company: groups.is_some() };
            let but = self.may_not_manage(&person).map(|_| match person.company {
                true => "Auch Modelle ausliefern erlaubt die Rolle. Mit dem Firmenkonto ändert die Person aber keine Nutzer, Quellen, Nachrichten und Updates und löscht keine Daten einer Person. Das kann nur, wer ein eigenes Passwort von JSSDB hat",
                false if releases => "Nutzer verwalten geht hier aber nicht, weil die Person auf diesem Server Stände freigeben darf",
                false => "Nutzer verwalten geht hier gerade nicht, weil sich nicht lesen lässt, wer Stände freigeben darf",
            }.to_string());
            let off = p.plannings.values().filter(|plan| plan.off).map(|plan| &plan.title);
            return Ok(format!("{{{shared},\"aber\":{},\"abgeschaltet\":{}}}", maybe(but), texts(off)));
        }
        let ((reports, no_reports), (plannings, no_plannings)) = (x.reports(), x.plannings());
        Ok(format!("{{{shared},\"uebersichten\":{},\"berichte\":{},\"planungen\":{},\"sonst\":{},\"nicht\":{}}}", list(x.overviews()), list(reports), list(plannings),
            list(x.others(releases)), list(no_reports.into_iter().chain(no_plannings))))
    }
}

//! Forecasts of plannings, from files to planned values.

use jssdb_persist::Store;
use jssdb_platform::{Actual, Foreseen, Outlook, Project, Reach, Refused, Rights, Wanted, actual, apply_outlook, lock, query};
use jssdb_types::Value;
use jssdb_types::time::parse_date;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

const YEAR: [i64; 12] = [80, 70, 90, 100, 110, 120, 100, 90, 110, 120, 140, 190];

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Folder {
    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn app(&self, command: &str, more: &[&str]) -> Result<String, String> {
        let mut out = Vec::new();
        let args: Vec<String> = [command, self.0.to_str().unwrap()].iter().chain(more).map(|a| a.to_string()).collect();
        jssdb_platform::run(&args, &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    /// Orders by day. `products` are sold in both regions, `days` of each month have some.
    fn new(products: &[(&str, i64)], months: std::ops::Range<i64>, days: impl Fn(i64) -> Vec<i64>) -> Folder {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("jssdb-forecast-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&dir);
        let f = Folder(dir);
        f.orders(products, months, days, &[]);
        for (n, more) in [("produkt", "typ: text"), ("region", "typ: text"), ("nr", "typ: ganzzahl"), ("tag", "typ: datum"), ("monat", "zeit: {aus: tag, teil: monat}")] {
            f.write(&format!("merkmale/{n}.yaml"), &format!("merkmal: {n}\n{more}\n"));
        }
        f.write("tabellen/v_roh.yaml", "tabelle: v_roh\nart: rohdaten\ndatei: daten/v.csv\nfelder: {nr: ganzzahl, produkt: text, region: text, tag: datum, menge: ganzzahl}\n");
        f.write("tabellen/v.yaml", "tabelle: v\nart: bestand\nschluessel: [nr]\nfelder: [produkt, region, tag]\nkennzahlen: {menge: ganzzahl}\naus: umrechnungen/v.sql\n");
        f.write("umrechnungen/v.sql", "SELECT nr, produkt, region, tag, menge FROM v_roh");
        f.write("sichten/s.yaml", "sicht: s\nvereint: [v]\n");
        f.plan("prognose: ja");
        f.write("rollen/nord.yaml", "rolle: nord\nplanungen: [plan]\nwerte: {region: [Nord]}\n");
        f
    }

    fn orders(&self, products: &[(&str, i64)], months: std::ops::Range<i64>, days: impl Fn(i64) -> Vec<i64>, odd: &[(&str, i64, i64)]) {
        let (mut text, mut nr) = (String::from("nr,produkt,region,tag,menge\n"), 0);
        for month in months {
            for (product, size) in products {
                for (region, part) in [("Nord", 3), ("West", 1)] {
                    let times = odd.iter().find(|o| (o.0, o.1) == (*product, month)).map_or(1, |o| o.2);
                    let growth = 100 + 10 * month.div_euclid(12);
                    // Some noise that is the same everywhere.
                    let noise = 980 + (month * 7919 + size * 31) % 41;
                    let of_month = YEAR[usize::try_from(month.rem_euclid(12)).unwrap()] * size * part * growth * noise / 100_000 * times;
                    let days = days(month);
                    for d in &days {
                        nr += 1;
                        let (y, m) = (2023 + month.div_euclid(12), month.rem_euclid(12) + 1);
                        text.push_str(&format!("{nr},{product},{region},{y}-{m:02}-{d:02},{}\n", of_month / i64::try_from(days.len()).unwrap()));
                    }
                }
            }
        }
        self.write("daten/v.csv", &text);
    }

    fn plan(&self, more: &str) {
        self.write("planungen/plan.yaml", &format!("planung: plan\nbasis: s\nmerkmale: [produkt, region, monat]\nkennzahl: menge\nversionen: [plan]\n{more}\n"));
    }

    fn opened(&self) -> Opened {
        let p = Project::read(&self.0).unwrap().0;
        let store = Store::open(self.0.join("datenbank")).unwrap();
        let actual = actual(&p, "plan", store.database()).unwrap();
        Opened { p, store, actual }
    }
}

struct Opened {
    p: Project,
    store: Store,
    actual: Actual,
}

impl Opened {
    fn look(&self, until: Option<&str>, reach: &Reach, day: &str) -> Result<Outlook, String> {
        Foreseen { p: &self.p, name: "plan", actual: &self.actual, db: self.store.database() }.outlook(until, reach, parse_date(day).unwrap())
    }
    fn take(&mut self, o: &Outlook, how: (Wanted, bool), change: &Reach) -> Result<String, Refused> {
        apply_outlook(&self.p, ("plan", "plan"), o, how, &self.actual, change, "x", &mut self.store).map(|d| d.message)
    }
    /// What is planned, by the columns of `by`.
    fn planned(&self, by: &str) -> Vec<String> {
        let r = query(&format!("SELECT {by}, SUM(differenz) AS summe FROM plan_journal GROUP BY {by} ORDER BY {by}"), self.store.database()).unwrap();
        r.rows.iter().map(|r| r.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(" ")).collect()
    }
}

fn whole_months(_: i64) -> Vec<i64> {
    vec![1, 11, 28]
}

#[test]
fn a_month_that_has_just_begun_or_was_not_delivered_whole_does_not_count() {
    // The data begin in the middle of January 2023 and end on 9 December 2026.
    let f = Folder::new(&[("A", 1000)], 0..48, |m| match m {
        0 => vec![20, 28],
        47 => vec![1, 9],
        _ => vec![1, 11, 28],
    });
    f.app("ausfuehren", &[]).unwrap();
    let t = f.opened();
    let o = t.look(None, &Reach::All, "2027-01-20").unwrap();
    assert_eq!(o.note, "202612 hat nur Werte bis 2026-12-09 und zählt deshalb nicht mit.");
    assert_eq!((o.targets.len(), o.series.len(), o.without), (12, 2, 0));
    // The first one is December again, whole this time.
    assert!((700_000..800_000).contains(&o.series[0].values[0]), "{:?}", o.series[0].values);
    // The same on any day, and while December lasts.
    assert_eq!(o.print(), t.look(None, &Reach::All, "2030-05-05").unwrap().print());
    let now = t.look(None, &Reach::All, "2026-12-10").unwrap();
    assert_eq!((now.note.as_str(), now.print()), ("202612 läuft noch und zählt deshalb nicht mit.", o.print()));
    // Who knows better says so.
    let o = t.look(Some("202612"), &Reach::All, "2027-01-20").unwrap();
    assert_eq!((o.note.as_str(), o.last), ("", now.last + 1));
    assert!(t.look(Some("202701"), &Reach::All, "2027-01-20").err().unwrap().contains("Möglich ist 202301 bis 202612"));
}

#[test]
fn the_last_day_counts_even_if_only_the_month_goes_on() {
    // As `vorschlag` does it: the query of the table makes a month of the day.
    let f = Folder::new(&[("A", 1000)], 0..36, |m| if m == 35 { vec![1, 9] } else { vec![1, 11, 28] });
    f.write("merkmale/monat.yaml", "merkmal: monat\ntyp: ganzzahl\nerlaubt: monate\n");
    f.write("tabellen/v.yaml", "tabelle: v\nart: bestand\nschluessel: [nr]\nfelder: [produkt, region, monat]\nkennzahlen: {menge: ganzzahl}\naus: umrechnungen/v.sql\n");
    f.write("umrechnungen/v.sql", "SELECT nr, produkt, region, EXTRACT(YEAR FROM tag) * 100 + EXTRACT(MONTH FROM tag) AS monat, menge FROM v_roh");
    f.app("ausfuehren", &[]).unwrap();
    assert_eq!(f.opened().look(None, &Reach::All, "2027-01-20").unwrap().note, "202512 hat nur Werte bis 2025-12-09 und zählt deshalb nicht mit.");
}

#[test]
fn holidays_at_the_end_of_december_are_no_gap() {
    let f = Folder::new(&[("A", 1000)], 0..48, |m| if m % 12 == 11 { vec![1, 11, 20] } else { vec![1, 11, 28] });
    f.app("ausfuehren", &[]).unwrap();
    assert_eq!(f.opened().look(None, &Reach::All, "2027-01-20").unwrap().note, "");
}

#[test]
fn a_forecast_beats_last_year_and_becomes_a_plan() {
    let f = Folder::new(&[("A", 1000), ("B", 50)], 0..48, whole_months);
    f.plan("prognose: ja\nplanen: {von: 202609, bis: 202712}");
    f.app("ausfuehren", &[]).unwrap();
    let mut t = f.opened();
    let o = t.look(None, &Reach::All, "2027-01-02").unwrap();
    for s in &o.series {
        let test = s.forecast.test.unwrap();
        assert!(test.error < test.last_year * 0.7, "{test:?}");
    }
    // 2027 is the fifth year, with 140 % of the first one.
    let expected = YEAR.iter().sum::<i64>() * 1000 * 3 * 14 / 10;
    let sum: i64 = o.series[0].values.iter().sum();
    assert!((sum - expected).abs() < expected / 20, "{sum} {expected}");
    assert_eq!(t.take(&o, (Wanted::Middle, false), &Reach::All).unwrap(), "Prognose übernommen, geänderte Werte: 48.");
    assert_eq!(t.planned("produkt").len(), 2);
    assert_eq!(t.planned("monat").first().unwrap().split(' ').next(), Some("202701"));
    // The lower end is lower everywhere, and what is over becomes what it was.
    let middle = o.series[0].values.clone();
    t.take(&o, (Wanted::Low, true), &Reach::All).unwrap();
    assert_eq!(t.planned("monat").len(), 16);
    let low = t.planned("produkt, region, monat").into_iter().find(|l| l.starts_with("A Nord 202701")).unwrap();
    assert!(low.rsplit(' ').next().unwrap().parse::<i64>().unwrap() < middle[0]);
    let was = t.actual.sums.iter().find(|(k, _)| k.0 == [Value::Utf8("A".into()), Value::Utf8("Nord".into()), Value::Int64(202_612)]).unwrap().1;
    assert!(t.planned("produkt, region, monat").contains(&format!("A Nord 202612 {was}")));
}

#[test]
fn series_of_some_merkmale_are_split_by_last_year() {
    let f = Folder::new(&[("A", 1000), ("B", 50)], 0..36, whole_months);
    f.plan("prognose: {je: [produkt]}");
    f.app("ausfuehren", &[]).unwrap();
    let mut t = f.opened();
    let o = t.look(None, &Reach::All, "2026-01-02").unwrap();
    assert_eq!(o.series.iter().map(|s| s.key.clone()).collect::<Vec<_>>(), [[Value::Utf8("A".into())], [Value::Utf8("B".into())]]);
    t.take(&o, (Wanted::Middle, false), &Reach::All).unwrap();
    // To the last piece, three quarters of it in the north.
    let sum: i64 = o.series[0].values.iter().sum();
    assert_eq!(t.planned("produkt")[0], format!("A {sum}"));
    let north: i64 = t.planned("produkt, region")[0].rsplit(' ').next().unwrap().parse().unwrap();
    assert!((north * 4 - sum * 3).abs() < sum / 100, "{north} {sum}");
}

#[test]
fn a_forecast_keeps_to_rights_and_locks() {
    let f = Folder::new(&[("A", 1000)], 0..36, whole_months);
    f.plan("prognose: {je: [produkt]}");
    f.app("ausfuehren", &[]).unwrap();
    let mut t = f.opened();
    let roles = ["nord".to_string()];
    let reach = Rights::of(&t.p, &roles, "", t.store.database()).planning(&t.p, "plan");
    let (all, own) = (t.look(None, &Reach::All, "2026-01-02").unwrap(), t.look(None, &reach, "2026-01-02").unwrap());
    // Nothing of the west is in what somebody of the north sees.
    let ratio = all.series[0].values[0] * 100 / own.series[0].values[0];
    assert!((130..=137).contains(&ratio), "{ratio}");
    let plan = t.p.plannings["plan"].clone();
    lock("plan", &plan, "plan", Some(&Value::Int64(202_601)), true, "x", &mut t.store).unwrap();
    // Somebody who sees all but changes only the north.
    let done = t.take(&all, (Wanted::Middle, false), &reach).unwrap();
    assert_eq!(done, "Prognose übernommen, geänderte Werte: 11. Gesperrt und deshalb geblieben: 1. Werte außerhalb deiner Rechte sind geblieben.");
    assert!(t.planned("region").iter().all(|r| r.starts_with("Nord")));
}

#[test]
fn a_short_history_says_how_far_its_test_reaches() {
    for (months, note) in [(18, "Bei 4 von 4 Reihen reicht der Test wegen der kurzen Geschichte nur bis zu 6 von 12 Zeiträumen voraus."), (30, "")] {
        let f = Folder::new(&[("A", 1000), ("B", 10)], 0..months, whole_months);
        f.app("ausfuehren", &[]).unwrap();
        let o = f.opened().look(None, &Reach::All, "2026-01-02").unwrap();
        assert!(o.note.starts_with(note) && o.note.is_empty() == note.is_empty(), "{}", o.note);
    }
}

#[test]
fn what_cannot_be_foreseen_says_why() {
    let f = Folder::new(&[("A", 1000)], 0..36, whole_months);
    for (more, message) in [
        ("prognose: {je: [product]}", "'product' steht nicht in den Zeilen dieser Planung, meinst du 'produkt'?"),
        ("prognose: vielleicht", "Erlaubt sind: ja, nein"),
        ("prognose: {fuer: [produkt]}", "unbekannte Angabe 'fuer'"),
    ] {
        f.plan(more);
        let e = f.app("pruefen", &[]).unwrap_err();
        assert!(e.contains(message), "{message}: {e}");
    }
    f.write("planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [monat, produkt]\nkennzahl: menge\nversionen: [plan]\nprognose: ja\n");
    assert!(f.app("pruefen", &[]).unwrap_err().contains("'prognose' braucht Monate oder Quartale als letztes Merkmal"));
    f.plan("prognose: nein");
    f.app("ausfuehren", &[]).unwrap();
    assert!(f.app("prognose", &["plan"]).unwrap_err().contains("'prognose: ja'"));
    for (open, message) in [("{von: 202501, bis: 202512}", "für alles, was sich planen lässt, gibt es schon Ist-Werte bis 202512"), ("{von: 203001, bis: 203012}", "Weiter als 3 Jahre voraus")] {
        f.plan(&format!("prognose: ja\nplanen: {open}"));
        let e = f.opened().look(None, &Reach::All, "2026-01-02").err().unwrap();
        assert!(e.contains(message), "{e}");
    }
}

#[test]
fn outliers_are_listed_and_a_run_mentions_new_ones_once() {
    let f = Folder::new(&[("A", 1000), ("B", 50)], 0..47, whole_months);
    let first = f.app("ausfuehren", &[]).unwrap();
    assert!(!first.contains("auffällig"), "{first}");
    // The last one is November 2026, which has passed or lasts at the time of this test. Only one that has passed counts.
    f.orders(&[("A", 1000), ("B", 50)], 0..47, whole_months, &[("B", 40, 3), ("B", 46, 4)]);
    let second = f.app("ausfuehren", &[]).unwrap();
    assert!(second.contains("Planung 'plan': 2 auffällige Werte in 202611. Welche, steht dort unter Prognose"), "{second}");
    let text = f.app("prognose", &["plan"]).unwrap();
    assert!(text.contains("Auffällige Werte in den letzten zwei Jahren: 4"), "{text}");
    let strange: Vec<_> = text.lines().skip_while(|l| !l.contains("üblich wären etwa")).skip(1).collect();
    assert!(strange[0].starts_with("B | Nord | 202611 | ") && strange[2].starts_with("B | Nord | 202605 | "), "{text}");
    // More data, but nothing new that stands out.
    f.orders(&[("A", 1000), ("B", 50), ("C", 7)], 0..47, whole_months, &[("B", 40, 3), ("B", 46, 4)]);
    let third = f.app("ausfuehren", &[]).unwrap();
    assert!(!third.contains("auffällig"), "{third}");
}

#[test]
fn a_planning_that_is_turned_off_is_not_foreseen() {
    let f = Folder::new(&[("B", 50)], 0..47, whole_months);
    f.app("ausfuehren", &[]).unwrap();
    f.plan("prognose: ja\naktiv: nein");
    f.orders(&[("B", 50)], 0..47, whole_months, &[("B", 46, 4)]);
    let run = f.app("ausfuehren", &[]).unwrap();
    assert!(!run.contains("auffällig"), "{run}");
    let p = Project::read(&f.0).unwrap().0;
    let store = Store::open(f.0.join("datenbank")).unwrap();
    assert_eq!(Rights::of(&p, &["nord".into()], "", store.database()).planning(&p, "plan"), Reach::Nothing);
}

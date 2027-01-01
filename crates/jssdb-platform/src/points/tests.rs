use super::*;
use jssdb_storage::Table;
use jssdb_types::{DataType, Field, Value as V};

/// A project and a place for its backups, removed at the end.
struct Place(PathBuf);
impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Place {
    fn new(name: &str) -> Place {
        let dir = std::env::temp_dir().join(format!("jssdb-points-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("p/daten")).unwrap();
        Place(dir)
    }
    fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        fs::write(self.0.join(path), content).unwrap();
    }
    fn store(&self) -> Store {
        Store::open(self.0.join("p").join(DATABASE)).unwrap()
    }
    fn target(&self) -> Target {
        Target::new(&self.0.join("p"), &self.0.join("s"))
    }
    fn series(&self) -> PathBuf {
        self.0.join("s/p-laufend")
    }
    /// The files of pieces, the largest last.
    fn pieces(&self) -> Vec<(u64, PathBuf)> {
        let folders = entries(&self.series().join(PIECES)).unwrap().unwrap();
        let mut all: Vec<_> = folders.iter().flat_map(|f| entries(f).unwrap().unwrap()).map(|p| (fs::metadata(&p).unwrap().len(), p)).collect();
        all.sort();
        all
    }
    #[cfg(unix)]
    fn pieces_or_links(&self) -> usize {
        let folders = entries(&self.series().join(PIECES)).unwrap().unwrap();
        folders.iter().map(|f| entries(f).unwrap().unwrap().len()).sum()
    }
}

fn rows(from: i64, n: i64) -> Table {
    let fields = vec![Field::new("a", DataType::Int64, false), Field::new("b", DataType::Utf8, false)];
    // Hardly compressible, so that the files are large.
    let number = |i: i64| (i.wrapping_mul(0x9E37_79B9_7F4A_7C15_u64 as i64)) ^ (i << 7);
    Table::from_rows(fields, &(from..from + n).map(|i| vec![V::Int64(number(i)), V::Utf8(format!("{:x}", number(i + 5)))]).collect::<Vec<_>>()).unwrap()
}

fn save(t: &mut Target, s: &mut Store) -> Result<Saved, String> {
    t.save(&mut |has| s.snapshot(has).map_err(|e| e.to_string()))
}

fn count(dir: &Path, table: &str) -> usize {
    Store::read(dir.join(DATABASE)).unwrap().table(table).unwrap().rows()
}

#[test]
fn the_same_places_are_found_again_behind_a_change() {
    let mut x = 1_u64;
    let mut noise = |n: usize| -> Vec<u8> {
        (0..n).map(|_| {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (x >> 56) as u8
        }).collect()
    };
    let cut = |bytes: &[u8], step: usize| {
        let (mut c, mut out) = (Cutter::new(), Vec::new());
        let put = &mut |p: &[u8]| {
            out.push(p.to_vec());
            Ok(())
        };
        bytes.chunks(step).for_each(|b| c.add(b, put).unwrap());
        c.end(put).unwrap();
        out
    };
    let bytes = noise(40 << 20);
    let pieces = cut(&bytes, 1 << 20);
    assert!((20..50).contains(&pieces.len()) && pieces.concat() == bytes, "{}", pieces.len());
    assert!(pieces[..pieces.len() - 1].iter().all(|p| (MIN..=MAX).contains(&p.len())));
    // It does not matter in which portions the bytes arrive.
    assert!(cut(&bytes, 300_007) == pieces);
    // Some more bytes in the middle: two or three pieces are new.
    let mut changed = bytes[..20_000_000].to_vec();
    changed.extend(noise(1000));
    changed.extend(&bytes[20_000_000..]);
    let old: HashSet<_> = pieces.iter().collect();
    let fresh = cut(&changed, 1 << 20).iter().filter(|p| !old.contains(p)).count();
    assert!((1..=3).contains(&fresh), "{fresh}");
    // Equal bytes offer no place to cut.
    assert_eq!(cut(&vec![0; 9 << 20], 1 << 20).iter().map(Vec::len).collect::<Vec<_>>(), [MAX, MAX, 1 << 20]);
    assert!(cut(&[], 1).is_empty());
}

#[test]
fn every_point_comes_back_as_it_was() {
    let f = Place::new("back");
    f.write("p/daten/a.csv", "x");
    f.write("p/leer.yaml", "");
    fs::create_dir_all(f.0.join("p/zugang")).unwrap();
    f.write("p/zugang/quellen.yaml", "passwort: geheim");
    f.write("p/zugang/nutzer.yaml", "anna");
    let (mut s, mut t) = (f.store(), f.target());
    s.create_table("gross", rows(0, 400_000)).unwrap();
    s.create_table("klein", rows(0, 10)).unwrap();
    let first = save(&mut t, &mut s).unwrap();
    assert!(first.bytes > 5 << 20 && first.problem.is_none(), "{first:?}");
    // Nothing has changed.
    assert!(save(&mut t, &mut s).unwrap().point.is_none());

    s.append("klein", &rows(10, 5)).unwrap();
    f.write("p/daten/b.csv", "yy");
    let second = save(&mut t, &mut s).unwrap();
    assert!(second.bytes < 20_000, "{second:?}");

    // The large table gets a new file, which mostly has the pieces of the old one.
    s.append("gross", &rows(900_000, 100)).unwrap();
    s.checkpoint().unwrap();
    fs::remove_file(f.0.join("p/daten/a.csv")).unwrap();
    // Another start of the program knows what is there.
    let mut t = f.target();
    let third = save(&mut t, &mut s).unwrap();
    assert!(third.bytes > 0 && third.bytes < first.bytes / 2, "{third:?}");

    let all = points(&f.series()).unwrap();
    assert_eq!(all.iter().map(|p| Some(&p.1)).collect::<Vec<_>>(), [&first, &second, &third].map(|s| s.point.as_ref()));
    assert_eq!(list(&f.series()).unwrap().len(), 3);
    let expected = [(400_000, 10, "ab"), (400_000, 15, "abb"), (400_100, 15, "b")];
    for (i, (gross, klein, files)) in expected.into_iter().enumerate() {
        let to = f.0.join(format!("neu{i}"));
        create_private_dir(&to).unwrap();
        // One microsecond before the next one it is still the present state.
        let moment = all.get(i + 1).map(|(t, _)| t - 1);
        restore(&f.series(), moment, &to).unwrap();
        assert_eq!((count(&to, "gross"), count(&to, "klein")), (gross, klein));
        let has = |n: &str| to.join("daten").join(n).exists();
        assert_eq!((has("a.csv"), has("b.csv")), (files.contains('a'), files.matches('b').count() != 1 || files == "b"));
        assert!(to.join("leer.yaml").exists() && to.join("zugang/nutzer.yaml").exists() && !to.join("zugang/quellen.yaml").exists());
    }
    let refused = restore(&f.series(), Some(all[0].0 - 1), &f.0.join("x")).unwrap_err();
    assert!(refused.contains("der erste Stand ist vom"), "{refused}");
}

/// Changes between two points, while the last one is being written and files disappear.
#[test]
fn a_point_is_one_moment_although_people_go_on() {
    let f = Place::new("moment");
    let (mut s, mut t) = (f.store(), f.target());
    for n in 0..230 {
        s.create_table(&format!("t{n}"), rows(n, 3)).unwrap();
    }
    let mut round = 0;
    t.save(&mut |has| {
        round += 1;
        let snapshot = s.snapshot(has).unwrap();
        // All tables are replaced, but only 200 of them were open.
        for n in 0..230 {
            if round < 3 {
                s.replace_table(&format!("t{n}"), rows(n, 3 + round)).unwrap();
            }
        }
        Ok(snapshot)
    }).unwrap();
    assert_eq!(round, 3);
    create_private_dir(&f.0.join("neu")).unwrap();
    restore(&f.series(), None, &f.0.join("neu")).unwrap();
    assert!((0..230).all(|n| count(&f.0.join("neu"), &format!("t{n}")) == 5));
}

#[test]
fn damage_is_found_and_mended() {
    let f = Place::new("damage");
    let (mut s, mut t) = (f.store(), f.target());
    s.create_table("gross", rows(0, 300_000)).unwrap();
    f.write("p/daten/a.csv", vec![7; 100]);
    save(&mut t, &mut s).unwrap();
    let (size, victim) = f.pieces().pop().unwrap();
    assert!(size > 1 << 18);
    let mut bytes = fs::read(&victim).unwrap();
    bytes[1000] ^= 1;
    fs::write(&victim, &bytes).unwrap();

    create_private_dir(&f.0.join("neu")).unwrap();
    let refused = restore(&f.series(), None, &f.0.join("neu")).unwrap_err();
    assert!(refused.contains("ist beschädigt") && refused.contains("--zeitpunkt"), "{refused}");
    // Every piece has its turn within a day.
    let mut pieces = Pieces::of(&f.series());
    assert_eq!((0..ROUNDS).map(|r| pieces.look_after(r).unwrap()).sum::<usize>(), 1);
    assert!(!victim.exists());
    // A point that is not whole is not taken for the last one, although nothing has changed.
    t.last = None;
    assert!(save(&mut t, &mut s).unwrap().point.is_some());
    assert!(victim.exists());
    restore(&f.series(), None, &f.0.join("neu")).unwrap();

    // A list of points that is damaged is set aside, and that is said once.
    let (_, last) = points(&f.series()).unwrap().pop().unwrap();
    fs::write(&last, "x").unwrap();
    assert_eq!(list(&f.series()).unwrap().last().unwrap().1, None);
    let mut t = f.target();
    let saved = save(&mut t, &mut s).unwrap();
    assert!(saved.problem.unwrap().contains("ist beschädigt") && !last.exists());
    assert!(save(&mut t, &mut s).unwrap().problem.is_none());

    // Damage in the project itself gets into no point.
    let before = points(&f.series()).unwrap();
    let dir = f.0.join("p").join(DATABASE);
    s.create_table("neu", rows(5, 200_000)).unwrap();
    let newest = entries(&dir).unwrap().unwrap().into_iter().filter(|p| p.extension().is_some_and(|e| e == "dat")).max_by_key(|p| fs::metadata(p).unwrap().modified().unwrap()).unwrap();
    let mut bytes = fs::read(&newest).unwrap();
    bytes[500_000] ^= 1;
    fs::write(&newest, &bytes).unwrap();
    assert!(save(&mut t, &mut s).unwrap_err().contains("die Datenbank ist beschädigt"));
    assert_eq!(points(&f.series()).unwrap(), before);
}

#[test]
fn what_nobody_needs_goes() {
    let f = Place::new("tidy");
    let (mut s, mut t) = (f.store(), f.target());
    s.create_table("t", rows(0, 100_000)).unwrap();
    save(&mut t, &mut s).unwrap();
    s.replace_table("t", rows(200_000, 100_000)).unwrap();
    save(&mut t, &mut s).unwrap();
    f.write("s/p-laufend/fremd.txt", "x");
    let (all, pieces) = (points(&f.series()).unwrap(), f.pieces().len());
    // Three weeks ago. Its pieces are needed no more once the other one is two weeks old.
    let old = f.series().join(POINTS).join("2020-01-01-000000.stand");
    fs::rename(&all[0].1, &old).unwrap();
    let older = f.series().join(POINTS).join("2020-01-02-000000.stand");
    fs::copy(&old, &older).unwrap();
    // A piece that was not finished.
    let (_, piece) = f.pieces().remove(0);
    fs::write(format!("{}{NEW}", piece.display()), "x").unwrap();
    let mut t = f.target();
    assert!(save(&mut t, &mut s).unwrap().point.is_none());
    // The second one was the present state until a moment ago.
    assert!(!old.exists() && older.exists() && f.pieces().len() == pieces);
    fs::remove_file(&older).unwrap();
    t.swept = 0;
    save(&mut t, &mut s).unwrap();
    assert!(f.pieces().len() < pieces);
    create_private_dir(&f.0.join("neu")).unwrap();
    restore(&f.series(), None, &f.0.join("neu")).unwrap();
}

#[test]
fn old_points_thin_out() {
    let at = |text: &str| moment(text).unwrap();
    let all: Vec<_> = ["2027-01-01 08:00:00", "2027-01-20 08:00:00", "2027-01-20 23:50:00", "2027-01-21 09:00:00", "2027-01-29 10:00:00", "2027-01-29 11:59:00",
        "2027-01-29 12:01:00", "2027-01-29 12:02:00", "2027-01-31 11:00:00"].iter().map(|t| (at(t), PathBuf::from(t))).collect();
    let gone: Vec<_> = superfluous(&all, at("2027-01-31 12:00:00")).iter().map(|p| p.to_str().unwrap()).collect();
    // The first one was the present state until the 20th. The one of 11:59 was superseded less than 48 hours ago.
    assert_eq!(gone, ["2027-01-20 08:00:00", "2027-01-29 10:00:00"]);
    let gone: Vec<_> = superfluous(&all, at("2027-02-20 12:00:00")).iter().map(|p| p.to_str().unwrap()).collect();
    assert_eq!(gone.len(), 8);
    assert!(superfluous(&all, at("2029-02-20 12:00:00")).len() == 8);
    assert_eq!(moment("31.01.2027 10:15").unwrap(), at("2027-01-31 10:15:59"));
    assert!(moment("gestern").is_err());
}

#[test]
fn a_far_folder_must_really_be_far() {
    let f = Place::new("far");
    let mut s = f.store();
    let mut far = |into: &Path| save(&mut Target::far(&f.0.join("p"), into, None), &mut s);
    assert!(far(&f.0.join("nirgends")).unwrap_err().contains("ist nicht erreichbar"));
    fs::create_dir(f.0.join("s")).unwrap();
    assert!(far(&f.0.join("s")).unwrap_err().contains("liegt auf einer Platte dieses Rechners"));
    assert!(entries(&f.0.join("s")).unwrap().unwrap().is_empty());
}

#[test]
fn projects_of_the_same_name_do_not_mix() {
    let f = Place::new("names");
    let mut s = f.store();
    fs::create_dir_all(f.0.join("q/p")).unwrap();
    save(&mut f.target(), &mut s).unwrap();
    let mut other = Store::open(f.0.join("q/p").join(DATABASE)).unwrap();
    other.create_table("andere", rows(0, 3)).unwrap();
    let saved = save(&mut Target::new(&f.0.join("q/p"), &f.0.join("s")), &mut other).unwrap();
    assert!(saved.point.unwrap().starts_with(f.0.join("s/p-laufend-2")));
    assert_eq!(list(&f.series()).unwrap().len(), 1);
    // Two programs at once would delete what the other one needs.
    let _lock = lock(&f.series()).unwrap();
    assert!(save(&mut f.target(), &mut s).unwrap_err().contains("ein anderes Programm"));
}

/// A project with a large file, its target, and the list of the pieces of that file.
fn large(name: &str) -> (Place, Store, Target, PathBuf) {
    let f = Place::new(name);
    let (mut s, mut t) = (f.store(), f.target());
    let bytes: Vec<u8> = (0..2_500_000_u32).flat_map(|i| i.wrapping_mul(0x9E37_79B9).rotate_left(i % 31).wrapping_mul(i | 1).to_le_bytes()).collect();
    f.write("p/daten/gross.bin", bytes);
    std::thread::sleep(std::time::Duration::from_secs(3));
    save(&mut t, &mut s).unwrap();
    let (_, last) = t.last.as_ref().unwrap();
    let list = last.items.iter().find_map(|i| if let Content::List(p) = &i.content { Some(*p) } else { None }).unwrap();
    let list = Pieces::of(&f.series()).path(&list.sum);
    (f, s, t, list)
}

fn comes_back(f: &Place) {
    let to = f.0.join("neu");
    create_private_dir(&to).unwrap();
    restore(&f.series(), None, &to).unwrap();
    assert!(fs::read(to.join("daten/gross.bin")).unwrap() == fs::read(f.0.join("p/daten/gross.bin")).unwrap());
    fs::remove_dir_all(&to).unwrap();
}

/// A drive that gives an error is no reason to delete what it holds.
#[cfg(unix)]
#[test]
fn what_cannot_be_read_costs_nothing_else() {
    let (f, mut s, mut t, list) = large("unreadable");
    let (kept, pieces) = (fs::read(&list).unwrap(), f.pieces().len());
    // A link to itself is there and gives an error.
    let spoil = |path: &Path| {
        fs::remove_file(path).unwrap();
        std::os::unix::fs::symlink(path, path).unwrap();
    };
    spoil(&list);
    let needs = Pieces::of(&f.series()).examine(&f.series()).unwrap();
    assert!(needs.is_partial && needs.broken.is_empty());
    t.swept = 0;
    // The project still has the file, so the list is written anew.
    assert!(save(&mut t, &mut s).unwrap().problem.unwrap().contains("nicht lesen"));
    assert!(fs::read(&list).unwrap() == kept && f.pieces().len() >= pieces);
    assert!(save(&mut t, &mut s).unwrap().problem.is_none());
    comes_back(&f);

    // Found while reading everything again. It is told as long as it lasts, and mended too.
    spoil(&list);
    let mut all = Pieces::of(&f.series());
    assert_eq!((0..ROUNDS).map(|r| all.look_after(r).unwrap()).sum::<usize>(), 0);
    assert_eq!(all.bad.len(), 1);
    (t.bad, t.last) = (all.bad, None);
    assert!(save(&mut t, &mut s).unwrap().problem.is_some());
    assert!(save(&mut t, &mut s).unwrap().problem.is_none());
    comes_back(&f);

    // Without the file only older points need it. They stay, and nothing is swept away.
    spoil(&list);
    fs::remove_file(f.0.join("p/daten/gross.bin")).unwrap();
    t.swept = 0;
    let (points_before, pieces) = (points(&f.series()).unwrap().len(), f.pieces_or_links());
    for _ in 0..2 {
        assert!(save(&mut t, &mut s).unwrap().problem.is_some());
    }
    assert!(points(&f.series()).unwrap().len() > points_before && f.pieces_or_links() >= pieces);
}

#[test]
fn pieces_that_vanish_are_noticed() {
    let (f, mut s, mut t, list) = large("vanish");
    let largest = f.pieces().pop().unwrap().1;
    for gone in [&list, &largest] {
        fs::remove_file(gone).unwrap();
        t.swept = 0;
        assert!(save(&mut t, &mut s).unwrap().problem.unwrap().contains("fehlten Teile"));
        assert!(gone.exists() && save(&mut t, &mut s).unwrap().problem.is_none());
        comes_back(&f);
    }
    // What the project does not have any more is lost, and then no point pretends to have it.
    fs::remove_file(&largest).unwrap();
    fs::remove_file(f.0.join("p/daten/gross.bin")).unwrap();
    t.swept = 0;
    assert!(save(&mut t, &mut s).unwrap().problem.is_some());
    let left = points(&f.series()).unwrap();
    assert_eq!(left.len(), 1);
    create_private_dir(&f.0.join("neu")).unwrap();
    restore(&f.series(), None, &f.0.join("neu")).unwrap();
}

#[test]
fn without_any_point_nothing_is_swept_away() {
    let (f, mut s, mut t, _) = large("away");
    let (folder, away, pieces) = (f.series().join(POINTS), f.series().join("weg"), f.pieces().len());
    fs::rename(&folder, &away).unwrap();
    t.swept = 0;
    assert!(save(&mut t, &mut s).is_err());
    assert!(f.pieces().len() >= pieces);
    fs::rename(&away, &folder).unwrap();
    save(&mut t, &mut s).unwrap();
    comes_back(&f);
}

#[test]
fn a_wrong_clock_costs_few_points() {
    let f = Place::new("clock");
    let (mut s, mut t) = (f.store(), f.target());
    save(&mut t, &mut s).unwrap();
    let folder = f.series().join(POINTS);
    let (_, one) = points(&f.series()).unwrap().remove(0);
    for i in 10..60 {
        fs::copy(&one, folder.join(format!("2020-01-01-0000{i}.stand"))).unwrap();
    }
    save(&mut t, &mut s).unwrap();
    assert_eq!(points(&f.series()).unwrap().len(), 51 - FORGET);
}

/// Names that Windows does not have are fine elsewhere.
#[cfg(unix)]
#[test]
fn unusual_names_are_saved() {
    let f = Place::new("names");
    let (mut s, mut t) = (f.store(), f.target());
    f.write("p/daten/Stand 10:15 a\\b.csv", "x");
    save(&mut t, &mut s).unwrap();
    create_private_dir(&f.0.join("neu")).unwrap();
    restore(&f.series(), None, &f.0.join("neu")).unwrap();
    assert_eq!(fs::read(f.0.join("neu/daten/Stand 10:15 a\\b.csv")).unwrap(), b"x");
}

#[test]
fn secrets_of_this_computer_stay_here() {
    let f = Place::new("secrets");
    let (mut s, mut t) = (f.store(), f.target());
    create_private_dir(&f.0.join("p/zugang")).unwrap();
    let secrets = [crate::connect::FILE, crate::company::SECRET, crate::notify::FILE, crate::notify::TOLD, crate::tries::KEY, crate::transport::KEY];
    secrets.iter().for_each(|name| f.write(&format!("p/zugang/{name}"), "x"));
    // As it is for a moment while a new one takes its place.
    secrets.iter().for_each(|name| f.write(&format!("p/zugang/{}", Path::new(name).with_extension("neu").display()), "x"));
    f.write("p/zugang/nutzer.yaml", "x");
    save(&mut t, &mut s).unwrap();
    let (_, last) = t.last.as_ref().unwrap();
    assert_eq!(last.items.iter().filter(|i| i.path.starts_with("zugang/")).map(|i| &i.path[..]).collect::<Vec<_>>(), ["zugang/nutzer.yaml"]);
    let full = crate::backup::back_up(&f.0.join("p"), s.database(), &f.0.join("taeglich")).unwrap();
    assert_eq!(entries(&full.join("zugang")).unwrap().unwrap(), [full.join("zugang/nutzer.yaml")]);
}

#[test]
fn two_servers_do_not_share_a_folder() {
    let p = Place::new("two");
    let mut store = p.store();
    // The same project on two computers looks the same from the folder that both use.
    let (mut old, mut new) = (p.target(), p.target());
    for (i, is_new) in [false, true, true].into_iter().enumerate() {
        p.write("p/modell.yaml", i.to_string());
        assert!(save(if is_new { &mut new } else { &mut old }, &mut store).unwrap().point.is_some());
    }
    p.write("p/modell.yaml", "old");
    for _ in 0..2 {
        assert!(save(&mut old, &mut store).unwrap_err().contains("anderen Rechner"));
    }
    assert!(save(&mut new, &mut store).unwrap().point.is_some());
}

/// The folder may lie where others can write.
#[test]
fn no_path_leads_out_of_the_project() {
    for bad in ["../x", "/etc/passwd", "a/../../x", "", "."].iter().chain(if cfg!(windows) { &["C:/x", "a\\..\\x"][..] } else { &[] }) {
        assert!(!stays_inside(bad), "{bad}");
    }
    assert!(stays_inside("daten/ä b.csv") && stays_inside(".alt/vollstaendig"));
    let line = |path: &str| format!("{}\n{}\n", json!({"zeit": 1, "ordner": ["daten"]}), json!({"datei": path, "groesse": 0, "kennung": "", "teile": []}));
    assert!(Point::parse(&line("a")).is_some() && Point::parse(&line("../a")).is_none());
}

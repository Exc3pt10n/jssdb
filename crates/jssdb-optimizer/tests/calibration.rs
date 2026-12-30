//! Calibration recovers a known cost function and refuses to learn from noise. The
//! telemetry loader survives arbitrary bytes.

use jssdb_optimizer::*;

const HERE: &str = "build 1; cpu A";
const V: BackendId = BackendId::Vectorized { threads: 4 };

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 ^ (self.0 >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd) >> 11
    }
    fn unit(&mut self) -> f64 { self.next() as f64 / (1u64 << 53) as f64 }
}

fn use_of(table: &str, column: u32, share: f64) -> ColumnUse {
    ColumnUse {
        table: table.into(), column, filtered: true, grouped: false, joined: true, dictionary: false,
        selectivity: 0.25, read_fraction: 1.0, share,
    }
}

/// `queries` queries with random features, eight runs each on 1 to 8 threads.
fn records(r: &mut Rng, queries: u64, time: &mut dyn FnMut(&mut Rng, &PlanFeatures, f64) -> f64) -> Vec<Record> {
    let mut out = Vec::new();
    for q in 0..queries {
        let mut size = |max: f64| if r.unit() < 0.3 { 0.0 } else { max.powf(0.5 + 0.5 * r.unit()) };
        let features = PlanFeatures {
            rows_scanned: size(1e7) + 1.0, bytes_scanned: size(1e8), selectivity: 0.5, operators: 3.0,
            expression_rows: size(1e8), aggregate_rows: size(1e7), grouped_rows: size(1e7), groups: size(1e5), build_rows: size(1e6),
            probe_rows: size(1e7), join_output_rows: size(1e7), sort_work: size(1e7),
            output_rows: size(1e5), output_bytes: 0.0,
        };
        for run in 0..8 {
            let threads = [1, 2, 4, 8][run % 4];
            let execute_ns = time(r, &features, f64::from(threads)) as u64;
            out.push(Record {
                fingerprint: q * 977, backend: BackendId::Vectorized { threads }, features,
                estimated_rows: 5.5, actual_rows: 7, compile_ns: 0, execute_ns,
                uses: vec![use_of("t %:\u{e9}\n", 3, 0.5), use_of("u", 0, 0.5)], dropped_uses: 1,
            });
        }
    }
    out
}

/// Execution time by coefficients in the order of `CostModel::coefficients`.
fn truth(f: &PlanFeatures, t: f64) -> f64 {
    3e4 + 1e4 * t + (0.1 * f.bytes_scanned + 0.7 * f.rows_scanned + 0.4 * f.expression_rows
        + 3.0 * f.aggregate_rows + 2.0 * f.grouped_rows + 6.0 * f.probe_rows + 9.0 * f.join_output_rows) / t
        + 80.0 * f.groups + 25.0 * f.build_rows + 12.0 * f.sort_work + 150.0 * f.output_rows
}

#[test]
fn recovers_known_coefficients() {
    let want = [3e4, 1e4, 0.1, 0.7, 0.4, 3.0, 2.0, 80.0, 25.0, 6.0, 9.0, 12.0, 150.0];
    for noise in [0.0, 0.1] {
        let mut r = Rng(3);
        // One run in fifty takes ten times as long.
        let mut time = |r: &mut Rng, f: &PlanFeatures, t: f64| {
            let outlier = if noise > 0.0 && r.unit() < 0.02 { 10.0 } else { 1.0 };
            truth(f, t) * (1.0 + noise * (r.unit() - 0.5)) * outlier
        };
        let data = records(&mut r, 400, &mut time);
        let old = CostModel::placeholder();
        let report = calibrate(&old, &data, &CalibrationConfig::default());
        let model = report.model.expect("a good fit");
        assert_eq!(model.version(), 1);
        assert!(model.is_calibrated(BackendKind::Vectorized) && !model.is_calibrated(BackendKind::Gpu));
        let fit = report.fits[&BackendKind::Vectorized].as_ref().unwrap();
        assert_eq!(fit.unobserved, ["byte transferred"]);
        for ((name, got), want) in model.coefficients(BackendKind::Vectorized).into_iter().zip(want) {
            let tolerance = if noise == 0.0 { 0.01 } else { 0.25 };
            assert!((got / want - 1.0).abs() < tolerance, "{name}: {got}, expected {want}, noise {noise}");
        }
        // Fitting the same data again brings nothing new.
        let again = calibrate(&model, &data, &CalibrationConfig::default());
        assert!(again.model.is_none(), "{:?}", again.fits);
        let mut store = ModelStore::default();
        store.install(model.clone());
        assert_eq!(store.current(), &model);
        assert!(store.rollback() && !store.rollback());
        assert_eq!(store.current(), &old);
    }
}

#[test]
fn rejects_garbage_and_too_little_data() {
    let mut r = Rng(9);
    let mut random = |r: &mut Rng, _: &PlanFeatures, _: f64| 10f64.powf(3.0 + 7.0 * r.unit());
    let data = records(&mut r, 100, &mut random);
    let kind = BackendKind::Vectorized;
    let report = calibrate(&CostModel::placeholder(), &data, &CalibrationConfig::default());
    assert!(report.model.is_none());
    assert!(matches!(report.fits[&kind], Err(Rejection::PoorFit { .. })), "{:?}", report.fits);
    let few = calibrate(&CostModel::placeholder(), &data[..40], &CalibrationConfig::default());
    assert!(matches!(few.fits[&kind], Err(Rejection::TooFewRecords { records: 40, queries: 5 })));
    // Extreme but well-formed values neither panic nor yield unusable numbers.
    let mut extreme = data.clone();
    for (i, x) in extreme.iter_mut().enumerate() {
        x.execute_ns = [0, 1, 1_000_000_000_000_000_000][i % 3];
        x.features = PlanFeatures::from_array([[0.0, 1e18, 1e-300][i % 3]; PlanFeatures::COUNT]);
    }
    let lax = CalibrationConfig { max_median_error: f64::INFINITY, max_p90_error: f64::INFINITY, ..Default::default() };
    if let Some(m) = calibrate(&CostModel::placeholder(), &extreme, &lax).model {
        assert!(m.coefficients(kind).iter().all(|(_, c)| c.is_finite() && *c >= 0.0));
    }
}

#[test]
fn log_round_trips_and_is_bounded() {
    let mut r = Rng(1);
    let data = records(&mut r, 5, &mut |_, f, t| truth(f, t));
    let mut log = TelemetryLog::new(30);
    data.iter().cloned().for_each(|d| log.push(d));
    assert_eq!((log.len(), log.seen()), (30, 40));
    assert!(log.records().eq(&data[10..]));
    let (loaded, report) = TelemetryLog::load(log.save(HERE).as_bytes(), 10, HERE).unwrap().unwrap();
    assert_eq!(report, LoadReport { accepted: 30, rejected: 0 });
    assert!(loaded.records().eq(&data[30..]));
}

#[test]
fn loader_rejects_bad_fields() {
    let mut r = Rng(1);
    let mut log = TelemetryLog::new(9);
    log.push(records(&mut r, 1, &mut |_, f, t| truth(f, t)).remove(0));
    let good = log.save(HERE);
    let line = good.lines().nth(2).unwrap();
    let words: Vec<&str> = line.split(' ').collect();
    let accepted = |line: &str| {
        let text = format!("jssdb-telemetry 2\n{HERE}\n{line}\n");
        TelemetryLog::load(text.as_bytes(), 9, HERE).unwrap().unwrap().1.accepted == 1
    };
    assert!(accepted(line));
    let bad = [
        (0, "12"), (1, "v0"), (1, "v9999"), (1, "x"), (1, "g1"), (1, "\u{e9}"), (2, "NaN"), (2, "-1"), (2, "inf"),
        (3, "-1"), (4, "99999999999999999999"), (6, "4294967296"), (7, "1e19"), (9, "1.5"),
        (words.len() - 1, "u:0:1:1:1:0.9"), (words.len() - 1, "u:0:1:1:1:2"), (words.len() - 1, "u:0:16:1:1:0"),
        (words.len() - 1, "u%f:0:1:1:1:0"), (words.len() - 1, "u%ff:0:1:1:1:0"), (words.len() - 1, "u:0:1:1:1"),
        (words.len() - 1, "u:0:1:1:1:0:0"), (words.len() - 1, ""),
    ];
    for (i, with) in bad {
        let mut w = words.clone();
        w[i] = with;
        assert!(!accepted(&w.join(" ")), "word {i} = {with:?}");
    }
    assert!(!accepted(&words[..12].join(" ")));
    let many = format!("{line}{}", " u:0:1:1:1:0".repeat(MAX_USES));
    assert!(!accepted(&many));
    let long = format!("{line} {}:0:1:1:1:0", "a".repeat(MAX_LINE_BYTES));
    assert!(!accepted(&long));
    assert!(TelemetryLog::load(b"", 9, HERE).is_err() && TelemetryLog::load(b"jssdb-telemetry 3\n", 9, HERE).is_err());
}

#[test]
fn times_from_elsewhere_are_not_used() {
    let mut r = Rng(1);
    let mut log = TelemetryLog::new(9);
    records(&mut r, 1, &mut |_, f, t| truth(f, t)).into_iter().for_each(|d| log.push(d));
    let text = log.save(HERE);
    for other in ["build 2; cpu A", "build 1; cpu B", ""] {
        assert!(TelemetryLog::load(text.as_bytes(), 9, other).unwrap().is_none());
    }
    // Files of the first version do not say where they are from.
    let old = text.replacen(&format!("2\n{HERE}\n"), "1\n", 1);
    assert!(old.starts_with("jssdb-telemetry 1\n"));
    assert!(TelemetryLog::load(old.as_bytes(), 9, HERE).unwrap().is_none());
}

/// Mutated logs load without panic, and whatever is accepted can be used.
#[test]
fn loader_fuzz() {
    let mut r = Rng(77);
    let mut log = TelemetryLog::new(100);
    records(&mut r, 3, &mut |_, f, t| truth(f, t)).into_iter().for_each(|d| log.push(d));
    let good = log.save(HERE).into_bytes();
    let start = "jssdb-telemetry 2\n".len() + HERE.len() + 1;
    let (mut accepted, mut rejected) = (0, 0);
    for _ in 0..20_000 {
        let mut b = good.clone();
        for _ in 0..1 + r.next() % 12 {
            let at = start + r.next() as usize % (b.len() - start);
            match r.next() % 4 {
                0 => b[at] = r.next() as u8,
                1 => _ = b.remove(at),
                2 => b.insert(at, b" 0159.e-:%\nvjg"[r.next() as usize % 14]),
                _ => b.truncate(at.max(b.len() / 2)),
            }
        }
        let Ok(Some((l, report))) = TelemetryLog::load(&b, 16, HERE) else { continue };
        accepted += report.accepted;
        rejected += report.rejected;
        assert!(l.len() <= 16);
        let saved = l.save(HERE);
        assert_eq!(TelemetryLog::load(saved.as_bytes(), 16, HERE).unwrap().unwrap().0.save(HERE), saved);
        for x in l.records() {
            let p = CostModel::placeholder().predict(&x.features, x.backend, true);
            assert!(p.execute.is_finite() && p.execute >= 0.0);
        }
    }
    assert!(accepted > 1000 && rejected > 1000, "{accepted} accepted, {rejected} rejected");
}

#[test]
fn predictions_scale_with_work_and_compilation() {
    let m = CostModel::placeholder();
    let f = PlanFeatures { rows_scanned: 1e6, bytes_scanned: 8e6, operators: 2.0, ..Default::default() };
    let more = PlanFeatures { rows_scanned: 2e6, ..f };
    assert!(m.predict(&more, V, false).execute > m.predict(&f, V, false).execute);
    assert!(m.predict(&f, BackendId::Jit { threads: 4 }, true).one_time > 0.0);
    assert_eq!(m.predict(&f, BackendId::Gpu, false).one_time, 0.0);
}

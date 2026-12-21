//! Qualification of [Index] victim order and accounting against an
//! independent brute-force reference model of the documented semantics:
//! ordinary entries before working entries, oldest access first then name,
//! never pinned or keep entries, readahead only takes entries idle for at
//! least [PREFETCH_PROTECT] (future access times are never idle), demand takes
//! anything evictable.
//!
//! Only items that exist unchanged at the previous release are used (the
//! private fields protection, the methods insert/pin/unpin/forget/reserve/
//! release/used/kept/contains/victim/evict_one), so the file compiles
//! verbatim against both versions.
use super::*;
use std::collections::BTreeMap;
use std::time::UNIX_EPOCH;

fn base() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

/// Small deterministic generator (splitmix64); no external crates.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Access time in [0, 130) s around [now_of] = base + 100 s: past, exactly
/// at the 30 s readahead boundary, one millisecond either side, equal ties
/// (few distinct values) and the future.
fn time(rng: &mut Rng) -> SystemTime {
    let secs = match rng.below(8) {
        0 => 70,                 // idle exactly PREFETCH_PROTECT
        1 => 100,                // idle zero
        2 => 100 + rng.below(30), // now or future
        _ => rng.below(130),
    };
    let ms = [0, 0, 0, 1][rng.below(4) as usize];
    let t = base() + Duration::from_secs(secs);
    match rng.below(6) {
        0 if secs > 0 => t - Duration::from_millis(ms),
        _ => t + Duration::from_millis(ms),
    }
}

fn now_of() -> SystemTime {
    base() + Duration::from_secs(100)
}

fn mode_of(rng: &mut Rng) -> Admission {
    if rng.below(2) == 0 {
        Admission::Demand
    } else {
        Admission::Prefetch
    }
}

fn prot_of(rng: &mut Rng) -> Option<Protection> {
    match rng.below(4) {
        0 => Some(Protection::Keep),
        1 | 2 => Some(Protection::Working),
        _ => None,
    }
}

struct MEntry {
    size: u64,
    accessed: SystemTime,
    pins: u32,
    prot: Option<Protection>,
}

/// Brute force reference: every query scans all entries.
#[derive(Default)]
struct Model {
    prot: HashMap<String, Protection>,
    entries: BTreeMap<String, MEntry>,
    reserved: u64,
}

impl Model {
    fn insert(&mut self, name: &str, size: u64, accessed: SystemTime) {
        let pins = self.entries.remove(name).map_or(0, |e| e.pins);
        let prot = self.prot.get(name).copied();
        self.entries.insert(
            name.to_string(),
            MEntry {
                size,
                accessed,
                pins,
                prot,
            },
        );
    }
    fn pin(&mut self, name: &str) -> bool {
        self.entries.get_mut(name).map(|e| e.pins += 1).is_some()
    }
    fn unpin(&mut self, name: &str, accessed: Option<SystemTime>) {
        if let Some(e) = self.entries.get_mut(name) {
            e.pins = e.pins.saturating_sub(1);
            if let Some(t) = accessed {
                e.accessed = e.accessed.max(t);
            }
        }
    }
    fn forget(&mut self, name: &str) -> Option<u64> {
        self.entries.remove(name).map(|e| e.size)
    }
    fn used(&self) -> u64 {
        self.entries.values().map(|e| e.size).sum::<u64>() + self.reserved
    }
    fn kept(&self) -> u64 {
        self.entries
            .values()
            .filter(|e| e.prot == Some(Protection::Keep))
            .map(|e| e.size)
            .sum()
    }
    fn victim(&self, mode: Admission, now: SystemTime) -> Option<String> {
        for working in [false, true] {
            let best = self
                .entries
                .iter()
                .filter(|(_, e)| {
                    e.pins == 0
                        && match e.prot {
                            None => !working,
                            Some(Protection::Working) => working,
                            Some(Protection::Keep) => false,
                        }
                })
                .filter(|(_, e)| {
                    mode == Admission::Demand
                        || now
                            .duration_since(e.accessed)
                            .is_ok_and(|idle| idle >= PREFETCH_PROTECT)
                })
                .min_by(|a, b| (a.1.accessed, a.0).cmp(&(b.1.accessed, b.0)));
            if let Some((name, _)) = best {
                return Some(name.clone());
            }
        }
        None
    }
}

fn index_victim(index: &Index, mode: Admission, now: SystemTime) -> Option<String> {
    index.victim(mode, now).map(|n| n.to_string())
}

fn assert_same(index: &Index, model: &Model, pool: &[String], ctx: &str) {
    assert_eq!(index.used(), model.used(), "used {ctx}");
    assert_eq!(index.kept(), model.kept(), "kept {ctx}");
    for name in pool {
        assert_eq!(
            index.contains(name),
            model.entries.contains_key(name),
            "contains {name} {ctx}"
        );
    }
    for mode in [Admission::Demand, Admission::Prefetch] {
        assert_eq!(
            index_victim(index, mode, now_of()),
            model.victim(mode, now_of()),
            "victim {mode:?} {ctx}"
        );
    }
}

const SEEDS: u64 = 48;
const OPS: usize = 600;
const POOL: u64 = 14;

#[test]
fn qualification_victim_order_and_accounting_match_reference_model() {
    let root = tempfile::tempdir().unwrap();
    let pool: Vec<String> = (0..POOL).map(|i| format!("n{i:02}")).collect();
    for seed in 0..SEEDS {
        let mut rng = Rng(0xC0FF_EE00 ^ seed.wrapping_mul(0x1234_5678_9ABC_DEF1));
        let mut index = Index::default();
        let mut model = Model::default();
        for step in 0..OPS {
            let name = pool[rng.below(POOL) as usize].clone();
            let ctx = format!("seed {seed} step {step} name {name}");
            match rng.below(11) {
                0 | 1 | 2 => {
                    let (size, t) = (rng.below(65), time(&mut rng));
                    index.insert(name.clone(), size, t);
                    model.insert(&name, size, t);
                }
                3 | 4 => assert_eq!(index.pin(&name), model.pin(&name), "pin {ctx}"),
                5 | 6 => {
                    let t = (rng.below(3) != 0).then(|| time(&mut rng));
                    index.unpin(&name, t);
                    model.unpin(&name, t);
                }
                7 => assert_eq!(index.forget(&name), model.forget(&name), "forget {ctx}"),
                8 => {
                    // Protection applies to the next publication only.
                    match prot_of(&mut rng) {
                        Some(p) => {
                            index.protection.insert(name.clone(), p);
                            model.prot.insert(name.clone(), p);
                        }
                        None => {
                            index.protection.remove(&name);
                            model.prot.remove(&name);
                        }
                    }
                }
                9 => {
                    let b = rng.below(100);
                    if rng.below(2) == 0 {
                        index.reserve(b);
                        model.reserved += b;
                    } else {
                        index.release(b);
                        model.reserved = model.reserved.saturating_sub(b);
                    }
                }
                _ => {
                    let mode = mode_of(&mut rng);
                    let want = model.victim(mode, now_of());
                    let got = index.evict_one(root.path(), mode, now_of()).unwrap();
                    match (want, got) {
                        (None, None) => {}
                        (Some(name), Some((path, size))) => {
                            assert_eq!(path, root.path().join(&name), "evict path {ctx}");
                            assert_eq!(Some(size), model.forget(&name), "evict size {ctx}");
                        }
                        (w, g) => panic!("evict mismatch {ctx}: model {w:?} index {:?}", g.map(|g| g.0)),
                    }
                }
            }
            assert_same(&index, &model, &pool, &ctx);
        }
        // Full retirement: identical sequence, then only pinned/keep remain.
        for phase in 0..2 {
            loop {
                let ctx = format!("seed {seed} drain {phase}");
                let want = model.victim(Admission::Demand, now_of());
                let got = index
                    .evict_one(root.path(), Admission::Demand, now_of())
                    .unwrap();
                match (want, got) {
                    (None, None) => break,
                    (Some(name), Some((path, size))) => {
                        assert_eq!(path, root.path().join(&name), "{ctx}");
                        assert_eq!(Some(size), model.forget(&name), "{ctx}");
                    }
                    _ => panic!("drain mismatch {ctx}"),
                }
                assert_same(&index, &model, &pool, &ctx);
            }
            for name in &pool {
                // Release every simulated reader before trying to drain again.
                // Always exercise the original four releases as well, including
                // saturating unpins. Check equivalence after *each* release.
                let readers = model.entries.get(name).map_or(0, |entry| entry.pins);
                for _ in 0..readers.max(4) {
                    index.unpin(name, None);
                    model.unpin(name, None);
                    assert_same(&index, &model, &pool, "release during drain");
                }
            }
            assert!(model.entries.values().all(|entry| entry.pins == 0));
            assert_same(&index, &model, &pool, "after unpin");
        }
        // Only keep entries (and none pinned) may be left.
        assert_eq!(index.used(), model.kept() + model.reserved);
    }
}

#[test]
fn qualification_documented_edge_cases() {
    let now = now_of();
    let mut index = Index::default();
    index.protection.insert("w".into(), Protection::Working);
    index.insert("b".into(), 1, base());
    index.insert("a".into(), 1, base()); // equal time: name decides
    index.insert("w".into(), 1, base() - Duration::from_secs(5));
    index.insert("f".into(), 1, base() + Duration::from_secs(500)); // future ordinary
    assert_eq!(index_victim(&index, Admission::Demand, now).as_deref(), Some("a"));
    index.forget("a");
    index.forget("b");
    // Future ordinary entry still precedes older working entry on demand,
    // but readahead cannot take it (never idle) and falls through to working.
    assert_eq!(index_victim(&index, Admission::Demand, now).as_deref(), Some("f"));
    assert_eq!(index_victim(&index, Admission::Prefetch, now).as_deref(), Some("w"));
    // Replacement keeps pins and re-links under the new access time.
    assert!(index.pin("w"));
    index.insert("w".into(), 3, base());
    assert_eq!(index.used(), 4);
    index.forget("f");
    assert!(index_victim(&index, Admission::Demand, now).is_none());
    index.unpin("w", Some(base() - Duration::from_secs(9))); // never moves back
    assert_eq!(index_victim(&index, Admission::Demand, now).as_deref(), Some("w"));
    index.unpin("w", None); // saturating
    assert_eq!(index_victim(&index, Admission::Demand, now).as_deref(), Some("w"));
}

// ---------------------------------------------------------------------------
// Release comparison microbench. Run on both versions with
//   cargo test --release <filter> -- --ignored --nocapture
// and compare the QUAL_BENCH lines; the order/count assertion must hold on both.

const BENCH_N: u64 = 4096;
const BENCH_K: u64 = 2048;
const BENCH_REPS: usize = 3;
const _: () = assert!(BENCH_N <= 8192 && BENCH_K <= 4096 && BENCH_REPS <= 5);

enum Op {
    Insert(String, u64, SystemTime),
    Pin(String),
    Unpin(String, Option<SystemTime>),
    Evict(Admission),
}

fn script() -> (HashMap<String, Protection>, Vec<(String, u64, SystemTime)>, Vec<Op>) {
    let mut rng = Rng(0x5EED_0233);
    let name = |i: u64| format!("{i:05}");
    let mut prot = HashMap::new();
    let mut setup = Vec::new();
    for i in 0..BENCH_N {
        match rng.below(8) {
            0 => drop(prot.insert(name(i), Protection::Keep)),
            1 | 2 => drop(prot.insert(name(i), Protection::Working)),
            _ => {}
        }
        // Many equal timestamps: coarse 1 s steps over 200 s, some future.
        let t = base() + Duration::from_secs(rng.below(200));
        setup.push((name(i), 1 + rng.below(4096), t));
    }
    let mut ops = Vec::new();
    for i in 0..BENCH_K {
        ops.push(Op::Evict(if i % 3 == 0 { Admission::Prefetch } else { Admission::Demand }));
        if i % 4 == 0 {
            let t = base() + Duration::from_secs(100 + i);
            ops.push(Op::Insert(name(rng.below(BENCH_N)), 1 + rng.below(4096), t));
        }
        if i % 8 == 0 {
            ops.push(Op::Pin(name(rng.below(BENCH_N))));
        }
        if i % 8 == 4 {
            let t = base() + Duration::from_secs(rng.below(300));
            ops.push(Op::Unpin(name(rng.below(BENCH_N)), Some(t)));
        }
    }
    (prot, setup, ops)
}

fn run_index(
    prot: &HashMap<String, Protection>,
    setup: &[(String, u64, SystemTime)],
    ops: &[Op],
) -> (Vec<Option<String>>, u64, u64, u128) {
    let mut index = Index::default();
    index.protection = prot.clone();
    for (n, s, t) in setup {
        index.insert(n.clone(), *s, *t);
    }
    let mut out = Vec::with_capacity(ops.len());
    let start = std::time::Instant::now();
    for op in ops {
        match op {
            Op::Insert(n, s, t) => index.insert(n.clone(), *s, *t),
            Op::Pin(n) => {
                std::hint::black_box(index.pin(n));
            }
            Op::Unpin(n, t) => index.unpin(n, *t),
            Op::Evict(mode) => {
                let v = index.victim(*mode, now_of()).map(|n| n.to_string());
                if let Some(n) = &v {
                    index.forget(n);
                }
                out.push(v);
            }
        }
    }
    let ns = start.elapsed().as_nanos();
    (out, index.used(), index.kept(), ns)
}

fn run_model(
    prot: &HashMap<String, Protection>,
    setup: &[(String, u64, SystemTime)],
    ops: &[Op],
) -> (Vec<Option<String>>, u64, u64, u128) {
    let mut model = Model::default();
    model.prot = prot.clone();
    for (n, s, t) in setup {
        model.insert(n, *s, *t);
    }
    let mut out = Vec::with_capacity(ops.len());
    let start = std::time::Instant::now();
    for op in ops {
        match op {
            Op::Insert(n, s, t) => model.insert(n, *s, *t),
            Op::Pin(n) => {
                std::hint::black_box(model.pin(n));
            }
            Op::Unpin(n, t) => model.unpin(n, *t),
            Op::Evict(mode) => {
                let v = model.victim(*mode, now_of());
                if let Some(n) = &v {
                    model.forget(n);
                }
                out.push(v);
            }
        }
    }
    let ns = start.elapsed().as_nanos();
    (out, model.used(), model.kept(), ns)
}

#[test]
#[ignore = "release comparison microbench; run with --release -- --ignored --nocapture"]
fn qualification_bench_victim_retirement_loop() {
    let (prot, setup, ops) = script();
    let (mut best_index, mut best_model) = (u128::MAX, u128::MAX);
    let mut retired = 0usize;
    for _ in 0..BENCH_REPS {
        let (iv, iu, ik, ins) = run_index(&prot, &setup, &ops);
        let (mv, mu, mk, mns) = run_model(&prot, &setup, &ops);
        assert_eq!(iv, mv, "victim order differs from reference model");
        assert_eq!((iu, ik), (mu, mk), "accounting differs from reference model");
        retired = iv.iter().filter(|v| v.is_some()).count();
        assert!(retired > 0 && iv.len() == BENCH_K as usize);
        best_index = best_index.min(ins);
        best_model = best_model.min(mns);
    }
    eprintln!(
        "QUAL_BENCH n={BENCH_N} k={BENCH_K} ops={} retired={retired} index_ns_total={best_index} index_ns_per_evict={} model_ns_total={best_model} model_over_index={:.2}",
        ops.len(),
        best_index / BENCH_K as u128,
        best_model as f64 / best_index.max(1) as f64,
    );
}

//! Qualification (pre-v3 2.33) of the physical peak gate on the production
//! `Rebalancer`: full copy vs minimal transfer, no over-constraint, mandatory
//! departures (and a later unit's mandatory headroom) before optional moves,
//! and deterministic outcomes. Every expectation is derived in the test from
//! the fixture; the physical fit is recomputed here from shard sizes, with
//! metadata bounded on both sides, and each fixture is asserted decisive so the
//! exact metadata size can never flip a verdict.
use super::*;

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;
/// Generous upper bound of one metadata object of a 6-shard test unit
/// (`unit` checks the documented bound stays below it).
const META_HI: u64 = 4 * MIB;

/// Crypto bound of one stored shard: payload + 32-byte header + a 16-byte
/// tag per 64 KiB chunk (cross-checked against `exact::stored_bound`).
fn stored(size: u64) -> u64 {
    size + 32 + size.div_ceil(64 * 1024) * 16
}

fn quota(name: &str, free: u64, total: u64) -> TargetBudget {
    TargetBudget {
        remote: format!("{name}:"),
        backing: name.into(),
        capacity_domain: name.into(),
        failure_domain: Some(name.into()),
        declared: true,
        total,
        free,
        shard_cap: None,
    }
}

/// Two independent accounts; only explicit shard caps limit placement.
fn pool() -> PoolDefinition {
    PoolDefinition {
        remotes: ["a", "b"].iter().map(|r| format!("{r}:")).collect(),
        placement: Placement::FreeRatioUnbounded,
        data_shards: 4,
        parity_shards: 2,
        ..Default::default()
    }
}

/// RS 4+2 unit of 1 GiB shards, shard `i` on `remotes[i]` ("old" = removed).
fn unit(id: &str, remotes: [&str; 6]) -> Manifest {
    let m = Manifest {
        version: 2,
        archive_id: id.into(),
        original_name: format!("{id}.bin"),
        original_size: 4 * GIB,
        shard_size: GIB,
        created_unix: 0,
        content_root_blake3: String::new(),
        shared: None,
        coding: Some(Coding {
            algorithm: RS_ALGORITHM.into(),
            data_shards: 4,
            parity_shards: 2,
            stripe_size: 0,
        }),
        shards: remotes
            .iter()
            .enumerate()
            .map(|(i, r)| Shard {
                index: i as u32,
                offset: 0,
                size: GIB,
                remote: format!("{r}:"),
                object: format!("{r}:{id}/{i}"),
                blake3: String::new(),
                kind: if i < 4 { ShardKind::Data } else { ShardKind::Parity },
                group: 0,
                slot: i as u16,
            })
            .collect(),
    };
    // Documented metadata bound (exact::freeze_loaded): 8*json + n*4096 + 1 MiB.
    let json = serde_json::to_vec(&m).unwrap().len() as u64;
    assert!(8 * json + 6 * 4096 + MIB <= META_HI, "META_HI too small for {id}: {json}");
    m
}

fn to_b(shards: impl IntoIterator<Item = u32>) -> Moves {
    shards.into_iter().map(|i| (i, "b:".to_owned())).collect()
}

fn bytes(a: u64, b: u64) -> BTreeMap<String, u64> {
    BTreeMap::from([("a".to_owned(), a), ("b".to_owned(), b)])
}

#[derive(Debug, PartialEq)]
struct Run {
    out: Vec<(Moves, Vec<String>)>,
    summary: Vec<String>,
    budgets: BTreeMap<String, u64>,
    ledger: Option<BTreeMap<String, i128>>,
}

/// One staged batch on a fresh production rebalancer, run twice: the gate
/// outcome (moves, reasons, notes, logical and physical ledgers) must be
/// identical for identical input.
fn run(quotas: &[TargetBudget], gate: bool, units: &[BatchUnit<'_>], full_copy: bool) -> Run {
    let go = || {
        let rb = Rebalancer::new(&pool(), quotas, &|_| None).unwrap();
        let rb = if gate { rb.with_peak_gate() } else { rb };
        let out = rb.plan_batch(units, full_copy);
        let budgets = rb.budgets.lock().unwrap().clone();
        let ledger = rb.peak.as_ref().map(|p| p.lock().unwrap().free.clone());
        Run { out, summary: rb.summary(), budgets, ledger }
    };
    let first = go();
    assert_eq!(first, go(), "gate outcome must be deterministic");
    first
}

fn deferral(reasons: &[String]) -> Option<&str> {
    reasons.iter().map(String::as_str).find(|r| r.starts_with("rebalance deferred: "))
}

fn short(reason: &str, domain: &str) -> bool {
    reason.contains(&format!("of {domain} (short by "))
        || reason.contains(&format!(", {domain} (short by "))
}

fn peak_note(summary: &[String]) -> Option<&str> {
    summary.iter().map(|l| l.trim_start()).find(|l| l.starts_with(PEAK_DEFERRED_NOTE))
}

/// Physical bytes the gate charged to `domain` (seeded with `initial`).
fn charged(run: &Run, initial: u64, domain: &str) -> i128 {
    i128::from(initial) - run.ledger.as_ref().expect("gate on")[domain]
}

fn within(x: i128, lo: u64, hi: u64) -> bool {
    x >= i128::from(lo) && x <= i128::from(hi)
}

#[test]
fn qual_fit_model_matches_the_crypto_bound() {
    // 1 GiB = 16384 chunks of 64 KiB: 32 + 16384*16 = 262176 bytes overhead.
    assert_eq!(stored(GIB), GIB + 262_176);
    assert_eq!(stored(GIB), super::super::exact::stored_bound(GIB).unwrap());
}

#[test]
fn qual_full_copy_needs_the_kept_shards_on_the_source_and_minimal_does_not() {
    // `a` holds the whole unit; `b` is empty but capped at 2 shards, so the
    // logical balance is exactly shards 0,1 -> b (a 0.4 -> 0.6, b 1.0 -> 0.8;
    // a third shard breaks the cap). Peak bytes, originals kept: a full copy
    // rewrites the 4 kept shards on a (4*stored + meta), minimal transfer
    // writes only metadata there; b needs 2*stored + meta of 10 GiB.
    // 4 GiB free on a is short only for full copy; +64 MiB makes it fit.
    let m = unit("u", ["a"; 6]);
    let none = BTreeSet::new();
    let units = [BatchUnit { manifest: &m, forced: &none, relocating: false }];
    let s = stored(GIB);
    assert!(2 * s + META_HI <= 10 * GIB, "b always fits");
    for a_free in [4 * GIB, 4 * GIB + 64 * MIB] {
        for full_copy in [true, false] {
            let a_payload = if full_copy { 4 * s } else { 0 };
            let a_fits = a_payload + META_HI <= a_free;
            assert!(a_fits || a_payload > a_free, "fixture must be decisive");
            let mut quotas = [quota("a", a_free, 10 * GIB), quota("b", 10 * GIB, 10 * GIB)];
            quotas[1].shard_cap = Some(2);
            let mut marker = Vec::new();
            for gate in [false, true] {
                let r = run(&quotas, gate, &units, full_copy);
                let (moves, reasons) = &r.out[0];
                marker.push(moves.len());
                if !gate || a_fits {
                    assert_eq!(moves, &to_b([0, 1]), "gate={gate} full={full_copy} a_free={a_free}");
                    assert!(deferral(reasons).is_none(), "{reasons:?}");
                    assert!(peak_note(&r.summary).is_none(), "{:?}", r.summary);
                    assert_eq!(r.budgets, bytes(a_free + 2 * GIB, 8 * GIB));
                    if gate {
                        assert!(within(charged(&r, a_free, "a"), a_payload, a_payload + META_HI));
                        assert!(within(charged(&r, 10 * GIB, "b"), 2 * s, 2 * s + META_HI));
                    }
                } else {
                    assert!(moves.is_empty(), "{moves:?}");
                    let reason = deferral(reasons).expect("deferral is reported");
                    assert!(reason.starts_with("rebalance deferred: 2 optional shard move(s)"), "{reason}");
                    assert!(short(reason, "a") && !short(reason, "b"), "{reason}");
                    assert!(reasons.iter().all(|r| !r.contains("more free space")), "{reasons:?}");
                    // Deferred moves consume neither logical nor physical budget.
                    assert_eq!(r.budgets, bytes(a_free, 10 * GIB));
                    assert_eq!((charged(&r, a_free, "a"), charged(&r, 10 * GIB, "b")), (0, 0));
                    let note = peak_note(&r.summary).expect("summary note");
                    assert!(note.starts_with(&format!("{PEAK_DEFERRED_NOTE} for 1 unit(s) (2 shard move(s))")), "{note}");
                    assert!(note.contains("--minimal-transfer"), "{note}");
                    assert!(note.ends_with(&format!("{PEAK_DEFERRED_DOMAINS}a")), "{note}");
                }
            }
            println!("QUAL233 src-boundary a_free_mib={} full={} fit={} moves(gate off/on)={}/{}",
                a_free / MIB, u8::from(full_copy), u8::from(a_fits), marker[0], marker[1]);
        }
    }
}

#[test]
fn qual_optional_moves_leave_room_for_a_later_units_mandatory_full_copy() {
    // a: 1/10 GiB free, b: 8/10. `mover` (all on a) is relocated anyway;
    // `leaver` lost shard 0 ("old") and keeps 5 shards on b. Logical: the
    // departure 0 -> b (b 8 -> 7), then mover balances a -> b while b stays
    // at least as free: exactly shards 0,1,2 (a 1 -> 4, b 7 -> 4).
    // Peak on b: the leaver's full copy writes 1 + 5 kept shards there in any
    // order, so the mover's 3 optional shards need 9*stored > 8 GiB and must
    // be deferred although the mover alone (3*stored + meta) would fit.
    // Minimal transfer: 1 + 3 shards fit. a is short only from the mover's
    // own mandatory rewrite, which the moves reduce: never a reason to defer.
    let mover = unit("mover", ["a"; 6]);
    let leaver = unit("leaver", ["old", "b", "b", "b", "b", "b"]);
    let none = BTreeSet::new();
    let lost = BTreeSet::from([0]);
    let mv = BatchUnit { manifest: &mover, forced: &none, relocating: true };
    let lv = BatchUnit { manifest: &leaver, forced: &lost, relocating: true };
    let quotas = [quota("a", GIB, 10 * GIB), quota("b", 8 * GIB, 10 * GIB)];
    let s = stored(GIB);
    assert!(3 * s + META_HI <= 8 * GIB, "a per-unit check alone would admit the moves");
    for full_copy in [true, false] {
        let mandatory_b = if full_copy { 6 * s } else { s };
        let fits = mandatory_b + 3 * s + 2 * META_HI <= 8 * GIB;
        assert!(fits || mandatory_b + 3 * s > 8 * GIB, "fixture must be decisive");
        let mut marker = Vec::new();
        for gate in [false, true] {
            let fwd = run(&quotas, gate, &[mv, lv], full_copy);
            let rev = run(&quotas, gate, &[lv, mv], full_copy);
            assert_eq!((&fwd.out[0], &fwd.out[1]), (&rev.out[1], &rev.out[0]), "input order");
            assert_eq!((&fwd.budgets, &fwd.ledger), (&rev.budgets, &rev.ledger), "input order");
            let ((m_moves, m_reasons), (l_moves, l_reasons)) = (&fwd.out[0], &fwd.out[1]);
            marker.push(m_moves.len());
            assert_eq!(l_moves, &to_b([0]), "the mandatory departure is always planned");
            assert!(l_reasons.iter().all(|r| !r.contains("blocked") && !r.contains("deferred")), "{l_reasons:?}");
            if !gate || fits {
                assert_eq!(m_moves, &to_b([0, 1, 2]), "gate={gate} full={full_copy}");
                assert!(deferral(m_reasons).is_none(), "{m_reasons:?}");
                assert_eq!(fwd.budgets, bytes(4 * GIB, 4 * GIB));
            } else {
                assert!(m_moves.is_empty(), "{m_moves:?}");
                let reason = deferral(m_reasons).expect("deferral is reported");
                assert!(reason.starts_with("rebalance deferred: 3 optional shard move(s)"), "{reason}");
                assert!(short(reason, "b") && !short(reason, "a"), "{reason}");
                assert_eq!(fwd.budgets, bytes(GIB, 7 * GIB), "departure charged, optional not");
                // Mandatory full copies are charged even where they overdraw a.
                assert!(within(charged(&fwd, 8 * GIB, "b"), 6 * s, 6 * s + 2 * META_HI));
                assert!(within(charged(&fwd, GIB, "a"), 6 * s, 6 * s + 2 * META_HI));
                let note = peak_note(&fwd.summary).expect("summary note");
                assert!(note.starts_with(&format!("{PEAK_DEFERRED_NOTE} for 1 unit(s) (3 shard move(s))")), "{note}");
                assert!(note.ends_with(&format!("{PEAK_DEFERRED_DOMAINS}b")), "{note}");
            }
        }
        println!("QUAL233 later-mandatory full={} fit={} mover_moves(gate off/on)={}/{}",
            u8::from(full_copy), u8::from(fits), marker[0], marker[1]);
    }
}

#[test]
fn qual_moves_that_relieve_a_source_short_from_mandatory_work_are_kept() {
    // a: 1/10 GiB free, b: 80/100. A full copy of the relocated `mover` kept
    // on a would need 6*stored there (cannot fit); moving all 6 shards to b
    // leaves only metadata on a. Logical: leaver 0 -> b (0.80 -> 0.79), then
    // all 6 mover shards pass the ratio rule (last: a 0.6 -> 0.7, b 0.74 ->
    // 0.73). Peak b: 6 + 6 shards << 80 GiB. The gate may only check domains
    // the optional moves add bytes to, so nothing is deferred.
    let mover = unit("mover", ["a"; 6]);
    let leaver = unit("leaver", ["old", "b", "b", "b", "b", "b"]);
    let none = BTreeSet::new();
    let lost = BTreeSet::from([0]);
    let units = [
        BatchUnit { manifest: &mover, forced: &none, relocating: true },
        BatchUnit { manifest: &leaver, forced: &lost, relocating: true },
    ];
    let quotas = [quota("a", GIB, 10 * GIB), quota("b", 80 * GIB, 100 * GIB)];
    let s = stored(GIB);
    assert!(6 * s > GIB, "without the moves a is short");
    assert!(2 * META_HI <= GIB && 12 * s + 2 * META_HI <= 80 * GIB, "with the moves all fits");
    let mut marker = Vec::new();
    for gate in [false, true] {
        let r = run(&quotas, gate, &units, true);
        marker.push(r.out[0].0.len());
        assert_eq!(r.out[0].0, to_b(0..6), "gate={gate}");
        assert_eq!(r.out[1].0, to_b([0]));
        assert!(r.out.iter().all(|(_, why)| deferral(why).is_none()), "{:?}", r.out);
        assert!(peak_note(&r.summary).is_none(), "{:?}", r.summary);
        assert_eq!(r.budgets, bytes(7 * GIB, 73 * GIB));
        if gate {
            assert!(within(charged(&r, GIB, "a"), 0, 2 * META_HI));
            assert!(within(charged(&r, 80 * GIB, "b"), 12 * s, 12 * s + 2 * META_HI));
        }
    }
    println!("QUAL233 relieve-source full=1 mover_moves(gate off/on)={}/{}", marker[0], marker[1]);
}

#[test]
fn qual_departures_are_never_deferred_and_precede_optional_balance() {
    // Disk replacement: a 2/10 GiB, b fresh 10/10; `kept` (all on a) is
    // untouched, `departing` sits on removed "old". Logical: all 6 departures
    // land on b (b 1.0 .. 0.5 > a 0.2 each time), then `kept` balances
    // exactly one shard (a 0.2 -> 0.3, b 0.4 -> 0.3). Peak: 6*stored on b
    // first. A full copy of `kept` also rewrites its 5 remaining shards on a:
    // 5*stored > 2 GiB -> deferred; minimal: 7 shards on b, metadata on a fit.
    let kept = unit("kept", ["a"; 6]);
    let departing = unit("departing", ["old"; 6]);
    let none = BTreeSet::new();
    let all: BTreeSet<u32> = (0..6).collect();
    let units = [
        BatchUnit { manifest: &kept, forced: &none, relocating: false },
        BatchUnit { manifest: &departing, forced: &all, relocating: true },
    ];
    let quotas = [quota("a", 2 * GIB, 10 * GIB), quota("b", 10 * GIB, 10 * GIB)];
    let s = stored(GIB);
    assert!(7 * s + 2 * META_HI <= 10 * GIB, "b fits in both modes");
    for full_copy in [true, false] {
        let a_payload = if full_copy { 5 * s } else { 0 };
        let a_fits = a_payload + 2 * META_HI <= 2 * GIB;
        assert!(a_fits || a_payload > 2 * GIB, "fixture must be decisive");
        let mut marker = Vec::new();
        for gate in [false, true] {
            let r = run(&quotas, gate, &units, full_copy);
            let ((k_moves, k_reasons), (d_moves, d_reasons)) = (&r.out[0], &r.out[1]);
            marker.push(k_moves.len());
            assert_eq!(d_moves, &to_b(0..6), "every mandatory departure is planned");
            assert!(d_reasons.iter().all(|r| !r.contains("blocked") && !r.contains("deferred")), "{d_reasons:?}");
            assert!(r.summary.iter().any(|l| l.contains("6 mandatory departure(s)")), "{:?}", r.summary);
            if !gate || a_fits {
                assert_eq!(k_moves, &to_b([0]), "gate={gate} full={full_copy}");
                assert!(deferral(k_reasons).is_none(), "{k_reasons:?}");
                assert_eq!(r.budgets, bytes(3 * GIB, 3 * GIB));
            } else {
                assert!(k_moves.is_empty(), "{k_moves:?}");
                let reason = deferral(k_reasons).expect("deferral is reported");
                assert!(reason.starts_with("rebalance deferred: 1 optional shard move(s)"), "{reason}");
                assert!(short(reason, "a") && !short(reason, "b"), "{reason}");
                assert_eq!(r.budgets, bytes(2 * GIB, 4 * GIB));
                assert!(within(charged(&r, 10 * GIB, "b"), 6 * s, 6 * s + META_HI));
                assert!(within(charged(&r, 2 * GIB, "a"), 0, META_HI));
                let note = peak_note(&r.summary).expect("summary note");
                assert!(note.starts_with(&format!("{PEAK_DEFERRED_NOTE} for 1 unit(s) (1 shard move(s))")), "{note}");
                assert!(note.ends_with(&format!("{PEAK_DEFERRED_DOMAINS}a")), "{note}");
            }
        }
        println!("QUAL233 departures-first full={} fit={} kept_moves(gate off/on)={}/{}",
            u8::from(full_copy), u8::from(a_fits), marker[0], marker[1]);
    }
}

#[test]
fn qual_gated_plan_equals_a_single_relocating_full_copy_batch() {
    // plan() treats a unit with forced shards as a written full copy, which
    // is what a one-unit relocating full-copy batch is; the batch reserves and
    // releases the unit's own mandatory bytes before its check, so both agree.
    // a 2/10 GiB, b 10/10, shard 5 on removed "old": departure 5 -> b (b 9),
    // then 0,1,2 -> b (a 2 -> 5, b 9 -> 6; a 4th reverses the gap). Peak b:
    // 4*stored + meta of 10 GiB; a only loses bytes (5 -> 2 kept shards), so
    // a being short from mandatory work must not defer anything.
    let m = unit("one", ["a", "a", "a", "a", "a", "old"]);
    let forced = BTreeSet::from([5]);
    let quotas = [quota("a", 2 * GIB, 10 * GIB), quota("b", 10 * GIB, 10 * GIB)];
    assert!(4 * stored(GIB) + META_HI <= 10 * GIB);
    let single = Rebalancer::new(&pool(), &quotas, &|_| None).unwrap()
        .with_peak_gate().plan(&m, &forced);
    let batch = run(&quotas, true,
        &[BatchUnit { manifest: &m, forced: &forced, relocating: true }], true);
    assert_eq!(batch.out, vec![single.clone()]);
    assert_eq!(single.0, to_b([0, 1, 2, 5]));
    assert!(deferral(&single.1).is_none(), "{:?}", single.1);
}

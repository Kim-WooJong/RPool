//! Pure fixtures only: no user config, rclone, uploads or price files.
use super::*;
use crate::storage::admin::budget::TargetBudget;
use serde_json::json;

fn sample() -> (BudgetSnapshot, Vec<PhysicalSpec>, Value) {
    let names = ["a", "b", "c"];
    let targets = names
        .iter()
        .map(|name| TargetBudget {
            remote: format!("{name}:"),
            backing: name.to_string(),
            capacity_domain: name.to_string(),
            failure_domain: Some(name.to_string()),
            declared: true,
            total: 1 << 30,
            free: 1 << 29,
            shard_cap: None,
        })
        .collect();
    let specs = vec![
        PhysicalSpec {
            group: 0,
            size: 1 << 20
        };
        3
    ];
    let rates: Vec<_> = names
        .iter()
        .map(|name| {
            json!({
                "remote": format!("{name}:"), "storage_micros_per_gib_month": 0,
                "egress_micros_per_gib": 0, "lookup_micros_per_1000": 0
            })
        })
        .collect();
    let prices = json!({
        "workload": {"months": 1, "full_reads": 1, "extra_lookups_per_data_shard": 0},
        "rates": rates
    });
    (
        BudgetSnapshot {
            targets,
            ..Default::default()
        },
        specs,
        prices,
    )
}

fn compare(snapshot: &BudgetSnapshot, specs: &[PhysicalSpec], input: &Value) -> Result<Value> {
    let prices: Prices = serde_json::from_value(input.clone())?;
    let remotes: Vec<_> = snapshot.targets.iter().map(|t| t.remote.clone()).collect();
    let result = compare::plans(
        snapshot,
        specs,
        Placement::FreeRatio,
        1,
        &prices.workload,
        prices.ordered(&remotes)?,
    )?;
    Ok(serde_json::to_value(result)?)
}

#[test]
fn compare_only_real_slot_ties_and_leave_input_unchanged() {
    let (mut snapshot, specs, mut prices) = sample();
    let tied = compare(&snapshot, &specs, &prices).unwrap();
    assert_eq!(tied["best"], 0);
    assert_eq!(tied["options"].as_array().unwrap().len(), 4);
    prices["rates"][0]["egress_micros_per_gib"] = json!(1);
    prices["rates"].as_array_mut().unwrap().reverse();
    let result = compare(&snapshot, &specs, &prices).unwrap();
    assert_eq!(result["options"][2]["swap"], json!([1, 3]));
    assert_eq!(result["best"], 2); // high egress a: now holds parity instead
    assert_eq!(result["slots"][2]["data_objects"], 0);
    assert_eq!(result["slots"][2]["stored_bytes"], 1_048_864);
    assert_eq!(snapshot.targets[0].remote, "a:");
    snapshot.targets[0].free += 1;
    let protected = compare(&snapshot, &specs, &prices).unwrap();
    assert_eq!(protected["best"], 0);
    assert_eq!(protected["options"].as_array().unwrap().len(), 2);
    snapshot.targets[1].shard_cap = Some(1);
    assert_eq!(
        compare(&snapshot, &specs, &prices).unwrap()["options"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn rejects_shared_quota_exhaustion_and_declared_outage_concentration() {
    let (mut snapshot, specs, prices) = sample();
    snapshot.targets[0].failure_domain = None;
    assert!(compare(&snapshot, &specs, &prices).is_err());
    snapshot.targets[0].failure_domain = Some("b".into());
    assert!(compare(&snapshot, &specs, &prices).is_err());
    snapshot.targets[0].failure_domain = Some("a".into());
    snapshot.targets[0].capacity_domain = "b".into();
    // Two plaintext shards fit, their encrypted objects do not. Shared min counts once.
    snapshot.targets[0].free = 2 << 20;
    assert!(compare(&snapshot, &specs, &prices)
        .unwrap_err()
        .to_string()
        .contains("shared quota"));
    snapshot.targets[0].free = 1 << 29;
    assert_eq!(
        compare(&snapshot, &specs, &prices).unwrap()["options"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn rejects_missing_duplicate_or_overflowing_prices_even_before_a_recommendation() {
    let (snapshot, specs, mut prices) = sample();
    prices["rates"][2]["remote"] = json!("a:");
    assert!(compare(&snapshot, &specs, &prices).is_err());
    prices["rates"][2]["remote"] = json!("x:");
    assert!(compare(&snapshot, &specs, &prices).is_err());
    prices["rates"][2]["remote"] = json!("c:");
    prices["rates"][2]
        .as_object_mut()
        .unwrap()
        .remove("lookup_micros_per_1000");
    assert!(compare(&snapshot, &specs, &prices).is_err());
    // c: has no data in the baseline; the first exchange putting data there must abort the whole report.
    prices["rates"][2]["lookup_micros_per_1000"] = json!(u64::MAX);
    prices["workload"]["full_reads"] = json!(u64::MAX);
    assert!(compare(&snapshot, &specs, &prices)
        .unwrap_err()
        .to_string()
        .contains("overflow"));
}

#[test]
fn no_rounding_before_comparison_and_no_parity_gets() {
    let (snapshot, specs, mut prices) = sample();
    prices["workload"] = json!({"months":2,"full_reads":3,"extra_lookups_per_data_shard":4});
    prices["rates"][0]["storage_micros_per_gib_month"] = json!(1);
    prices["rates"][0]["lookup_micros_per_1000"] = json!(1);
    let report = compare(&snapshot, &specs, &prices).unwrap();
    let storage = 1_048_864u128 * 2 * 1000;
    let gets = 7u128 * (1 << 30);
    assert_eq!(
        report["options"][0]["numerator"],
        (storage + gets).to_string()
    );
    assert_eq!(report["options"][2]["numerator"], storage.to_string());
    assert_eq!(report["options"][0]["micros_ceil"], "1");
    assert_eq!(report["options"][2]["micros_ceil"], "1");
    assert_eq!(report["best"], 2);
}

#[test]
fn put_shape_uses_the_reduced_shard_and_checks_limits_before_allocation() {
    let mut args = Args {
        remotes: Vec::new(),
        prices: PathBuf::new(),
        source_bytes: 131_073,
        shard_mib: 1,
        data_shards: 2,
        parity_shards: 1,
        placement: Policy::FreeRatio,
    };
    let (shard, specs) = shape(&args).unwrap();
    assert_eq!(shard, 131_072);
    assert_eq!(
        specs.iter().map(|s| s.size).collect::<Vec<_>>(),
        vec![131_072, 1, 131_072]
    );
    args.source_bytes = u64::MAX;
    assert!(shape(&args).is_err());
    args.data_shards = usize::MAX;
    assert!(shape(&args).is_err());
}

#[test]
fn resilient_results_are_reproducible_by_the_original_allocator() {
    let (snapshot, specs, raw) = sample();
    let prices: Prices = serde_json::from_value(raw).unwrap();
    let remotes: Vec<_> = snapshot.targets.iter().map(|t| t.remote.clone()).collect();
    let report = compare::plans(
        &snapshot,
        &specs,
        Placement::Resilient,
        1,
        &prices.workload,
        prices.ordered(&remotes).unwrap(),
    )
    .unwrap();
    let assign = |s: &BudgetSnapshot| {
        crate::placement::assign_with_budget(s, &specs, Placement::Resilient, Some(1)).unwrap()
    };
    let baseline = assign(&snapshot);
    let mut expected = vec![None];
    for a in 0..3 {
        for b in a + 1..3 {
            let mut candidate = snapshot.clone();
            candidate.targets.swap(a, b);
            if assign(&candidate) == baseline {
                expected.push(Some([a + 1, b + 1]));
            }
        }
    }
    assert_eq!(
        report.options.iter().map(|o| o.swap).collect::<Vec<_>>(),
        expected
    );
}

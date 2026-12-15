use super::*;

/// Synthetic validated-layout snapshot: K=2, M=1, ten-byte parity, or
/// uncoded (all legacy group/slot fields zero) when parity is empty.
fn snapshot(data: &[(&str, u64, Probe)], parity: &[(&str, Probe)]) -> Vec<(Shard, Probe)> {
    let mut offset = 0;
    data.iter()
        .cloned()
        .chain(parity.iter().map(|(name, p)| (*name, 10, p.clone())))
        .enumerate()
        .map(|(index, (remote, size, probe))| {
            let (kind, group, slot) = if parity.is_empty() {
                (ShardKind::Data, 0, 0)
            } else if index < data.len() {
                (ShardKind::Data, index / 2, index % 2)
            } else {
                (ShardKind::Parity, index - data.len(), 2)
            };
            let shard = Shard {
                index: index as u32,
                offset: if kind == ShardKind::Data { offset } else { 0 },
                size,
                remote: remote.into(),
                object: crate::utils::remote_join(remote, &format!("part{index}")),
                blake3: String::new(),
                kind,
                group: group as u32,
                slot: slot as u16,
            };
            offset += size;
            (shard, probe)
        })
        .collect()
}

fn coding() -> Coding {
    Coding {
        algorithm: RS_ALGORITHM.into(),
        data_shards: 2,
        parity_shards: 1,
        stripe_size: 1,
    }
}

#[test]
fn paths_share_an_alias_and_only_explicit_groups_combine_aliases() {
    let probes = snapshot(
        &[
            ("disk1:a", 10, Probe::Ok),
            ("cloud:", 10, Probe::Ok),
            ("disk1:b", 3, Probe::Ok),
        ],
        &[("disk2:p", Probe::Ok), ("disk1:p", Probe::Ok)],
    );
    let default = Grouping::resolve(&probes, None);
    assert!(matches!(default, Grouping::NotDeclared));
    let base = analyze(&probes, Some(&coding()), &default);
    assert_eq!(base.scenarios.len(), 3);
    assert_eq!((base.groups, base.failures, base.parity_bytes), (2, 0, 20));
    let disk1 = &base.scenarios[&Target::Alias("disk1")];
    assert_eq!((disk1.loss.shards, disk1.loss.data, disk1.loss.parity), (3, 13, 10));
    assert_eq!((disk1.new_failures, disk1.exposed, disk1.unavailable), (1, 3, 3));
    assert_eq!(base.scenarios[&Target::Alias("disk2")].new_failures, 0);

    let input = r#"[{"id":"nas","aliases":["disk1","disk2"]},{"id":"cloud","aliases":["cloud"]}]"#;
    let declared = Grouping::resolve(&probes, Some(OsStr::new(input)));
    let grouped = analyze(&probes, Some(&coding()), &declared);
    assert_eq!(grouped.scenarios.len(), 5);
    let nas = &grouped.scenarios[&Target::Group("nas")];
    assert_eq!((nas.new_failures, nas.exposed, nas.unavailable), (2, 23, 13));
    assert_eq!((nas.loss.shards, nas.loss.parity), (4, 20));
    assert_eq!(grouped.scenarios[&Target::Alias("disk1")].new_failures, 1);
}

#[test]
fn short_group_virtual_zero_and_each_non_ok_kind() {
    for bad in [
        Probe::Missing,
        Probe::BadSize { found: 2, expected: 3 },
        Probe::Corrupt { found: "bad".into(), expected: "good".into() },
        Probe::Error("provider timeout".into()),
    ] {
        let probes = snapshot(&[("data:", 3, bad)], &[("parity:", Probe::Ok)]);
        let report = analyze(&probes, Some(&coding()), &Grouping::NotDeclared);
        // One physical parity plus one virtual zero still recovers the file.
        assert_eq!((report.failures, report.unavailable), (0, 0));
        let offline = &report.scenarios[&Target::Alias("data")];
        assert_eq!((offline.loss.shards, offline.new_failures), (0, 0));
        let parity = &report.scenarios[&Target::Alias("parity")];
        assert_eq!((parity.loss.data, parity.loss.parity), (0, 10));
        assert_eq!((parity.new_failures, parity.unavailable), (1, 3));
    }
}

#[test]
fn an_already_failed_group_can_lose_more_data_without_failing_twice() {
    let probes = snapshot(
        &[("offline:", 10, Probe::Missing), ("live:", 7, Probe::Ok)],
        &[("offline:", Probe::Error("timeout".into()))],
    );
    let report = analyze(&probes, Some(&coding()), &Grouping::NotDeclared);
    assert_eq!((report.failures, report.exposed, report.unavailable), (1, 17, 10));
    assert_eq!(report.parity_bytes, 10);
    let live = &report.scenarios[&Target::Alias("live")];
    assert_eq!((live.new_failures, live.exposed, live.unavailable), (0, 0, 7));
    assert_eq!(report.scenarios[&Target::Alias("offline")].loss.shards, 0);
}

#[test]
fn uncoded_data_never_shares_a_recovery_budget_or_exposure() {
    let probes = snapshot(
        &[
            ("disk:a", 10, Probe::Ok),
            ("disk:b", 8, Probe::Ok),
            ("other:", 2, Probe::Missing),
        ],
        &[],
    );
    let report = analyze(&probes, None, &Grouping::NotDeclared);
    assert_eq!((report.groups, report.failures, report.parity_bytes), (3, 1, 0));
    assert_eq!((report.exposed, report.unavailable), (2, 2));
    let disk = &report.scenarios[&Target::Alias("disk")];
    assert_eq!((disk.new_failures, disk.exposed, disk.unavailable), (2, 18, 18));
    assert_eq!(analyze(&[], None, &Grouping::NotDeclared).groups, 0);
    assert_eq!(analyze(&[], Some(&coding()), &Grouping::NotDeclared).groups, 0);
}

#[test]
fn invalid_declarations_never_produce_partial_or_inferred_domain_rows() {
    let mut probes = snapshot(&[("a:x", 1, Probe::Ok), ("b:y", 2, Probe::Ok)], &[]);
    for raw in [
        "not JSON",
        "[]",
        r#"[{"id":"nas","aliases":["a"]}]"#,
        r#"[{"id":"nas","aliases":["a","b","typo"]}]"#,
        r#"[{"id":"nas","aliases":["a:x","b"]}]"#,
        r#"[{"id":"nas","aliases":["a","a","b"]}]"#,
        r#"[{"id":"nas","aliases":["a"]},{"id":"nas","aliases":["b"]}]"#,
        r#"[{"id":"one","aliases":["a"]},{"id":"two","aliases":["a","b"]}]"#,
        r#"[{"id":"bad/id","aliases":["a","b"]}]"#,
        r#"[{"id":"nas","aliases":["a","b"],"other":true}]"#,
        r#"[{"id":"nas","id":"dup","aliases":["a","b"]}]"#,
    ] {
        let grouping = Grouping::resolve(&probes, Some(OsStr::new(raw)));
        assert!(matches!(grouping, Grouping::InvalidDeclaration), "{raw}");
        assert_eq!(analyze(&probes, None, &grouping).scenarios.len(), 2);
    }
    probes[0].0.object = "unexpected:part0".into();
    let grouping = Grouping::resolve(&probes, None);
    assert!(matches!(grouping, Grouping::UnresolvedAlias));
    let report = analyze(&probes, None, &grouping);
    assert_eq!(report.groups, 2);
    assert!(report.scenarios.is_empty());
}

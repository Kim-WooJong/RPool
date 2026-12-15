use super::*;
use crate::mount::shard_cache::index::Admission;
use crate::mount::shared_model::{Event, PackSlice};
use crate::mount::virtual_tests::content;

fn add(state: &mut Namespace, bytes: &[u8], parents: Vec<String>) -> String {
    let event = Event {
        version: 1,
        worker: "pc".into(),
        device: "pc".into(),
        path: "work/file".into(),
        content: Some(content(bytes)),
        parents,
        moved: None,
    };
    event.validate().unwrap();
    let id = event.id().unwrap();
    state.events.insert(id.clone(), event);
    id
}

fn name(bytes: &[u8]) -> String {
    entry_name(&content(bytes).manifest.shards[0])
}

#[test]
fn most_specific_component_wins_including_explicit_auto() {
    let temp = tempfile::tempdir().unwrap();
    assert_eq!(Rules::load(temp.path()).unwrap().resolve("x"), Mode::Auto);
    fs::write(
        temp.path().join("cache-policy.json"),
        r#"{"version":1,"rules":[
            {"path":"work/sub/file","mode":"auto"},
            {"path":"work/sub","mode":"working"},
            {"path":"work","mode":"keep"},
            {"path":"work/media","mode":"online"}]}"#,
    )
    .unwrap();
    let rules = Rules::load(temp.path()).unwrap();
    assert_eq!(rules.resolve("work/sub/file"), Mode::Auto);
    assert_eq!(rules.resolve("work/sub/film"), Mode::Working);
    assert_eq!(rules.resolve("work/media/clip"), Mode::Online);
    assert_eq!(rules.resolve("work/other"), Mode::Keep);
    assert_eq!(rules.resolve("work2/sub"), Mode::Auto);
    assert_eq!(rules.resolve("Work/sub"), Mode::Auto);
}

#[test]
fn malformed_policy_stops_before_trim() {
    let temp = tempfile::tempdir().unwrap();
    let state = Namespace::create("pc").unwrap();
    let dir = temp.path().join("clean-cache");
    fs::create_dir(&dir).unwrap();
    let file = dir.join(name(b"data"));
    fs::write(&file, b"data").unwrap();
    let policy = temp.path().join("cache-policy.json");
    for invalid in [
        "{",
        r#"{"version":2,"rules":[]}"#,
        r#"{"version":1,"rules":[],"extra":true}"#,
        r#"{"version":1,"rules":[{"path":"a","mode":"pin"}]}"#,
        r#"{"version":1,"rules":[{"path":"a","mode":"online"},{"path":"a","mode":"keep"}]}"#,
    ] {
        fs::write(&policy, invalid).unwrap();
        assert!(ShardCache::for_workspace(temp.path(), 0, &state).is_err());
    }
    for path in ["", "/abs", "a/../b", "a//b", "./a", "C:/a", "a\\b", "a/"] {
        let doc = serde_json::json!({"version":1,"rules":[{"path":path,"mode":"keep"}]});
        fs::write(&policy, doc.to_string()).unwrap();
        assert!(Rules::load(temp.path()).is_err(), "{path}");
    }
    File::create(&policy)
        .unwrap()
        .set_len(MAX_BYTES + 1)
        .unwrap();
    assert!(Rules::load(temp.path()).is_err());
    #[cfg(unix)]
    {
        fs::remove_file(&policy).unwrap();
        fs::write(temp.path().join("target"), r#"{"version":1,"rules":[]}"#).unwrap();
        std::os::unix::fs::symlink("target", &policy).unwrap();
        assert!(Rules::load(temp.path()).is_err());
    }
    assert_eq!(fs::read(file).unwrap(), b"data");
}

#[test]
fn keep_precedes_startup_trim_and_rebinds_only_on_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("clean-cache");
    fs::create_dir(&dir).unwrap();
    let policy = temp.path().join("cache-policy.json");
    fs::write(
        &policy,
        r#"{"version":1,"rules":[{"path":"work","mode":"keep"}]}"#,
    )
    .unwrap();
    let mut state = Namespace::create("pc").unwrap();
    state.version = 6;
    let original = add(&mut state, b"aaaa", vec![]);
    let old = dir.join(name(b"aaaa"));
    let new = dir.join(name(b"bbbb"));
    fs::write(&old, b"aaaa").unwrap();
    fs::write(dir.join("foreign"), b"untouched").unwrap();
    let cache = ShardCache::for_workspace(temp.path(), 4, &state).unwrap();
    add(&mut state, b"bbbb", vec![original]);
    let error = cache.inner.reserve(1, Admission::Demand).err().unwrap();
    assert!(error.to_string().contains("keep bytes"));
    assert_eq!(cache.cleanup().unwrap(), 0);
    drop(cache);
    fs::write(&new, b"bbbb").unwrap();
    let cache = ShardCache::for_workspace(temp.path(), 0, &state).unwrap();
    assert_eq!(cache.startup_removed_bytes, 4);
    assert!(!old.exists());
    assert_eq!(fs::read(&new).unwrap(), b"bbbb");
    assert_eq!(cache.inner.state().index.kept(), 4);
    drop(cache);
    fs::remove_file(policy).unwrap();
    let cache = ShardCache::for_workspace(temp.path(), 0, &state).unwrap();
    assert_eq!(cache.startup_removed_bytes, 4);
    assert!(!new.exists());
    assert_eq!(fs::read(dir.join("foreign")).unwrap(), b"untouched");
}

#[test]
fn pending_overlay_excludes_hidden_cloud_revision() {
    let mut state = Namespace::create("pc").unwrap();
    state.version = 6;
    let parent = add(&mut state, b"aaaa", vec![]);
    let rules = Rules([("work".into(), Mode::Keep)].into());
    assert_eq!(rules.plan(&state).unwrap().protection.len(), 1);
    let id = "a".repeat(64);
    state.pending.push(crate::mount::namespace::Intent {
        id: id.clone(),
        path: "work/file".into(),
        event_path: "work/file".into(),
        parents: vec![parent],
        spool: None,
        size: 0,
        hash: String::new(),
        depends_on: None,
    });
    assert!(rules.plan(&state).unwrap().protection.is_empty());
    state.pending[0].spool = Some(id);
    assert!(rules.plan(&state).unwrap().protection.is_empty());
}

#[test]
fn conflict_rules_follow_display_alias_not_original_event_path() {
    let mut state = Namespace::create("pc").unwrap();
    state.version = 6;
    let first = add(&mut state, b"aaaa", vec![]);
    add(&mut state, b"bbbb", vec![]);
    let visible = state.projected().unwrap();
    let (alias, _) = visible.iter().find(|(_, r)| r.event_id == first).unwrap();
    assert_ne!(alias, "work/file");
    let plan = Rules([(alias.clone(), Mode::Keep)].into())
        .plan(&state)
        .unwrap();
    assert_eq!(plan.protection.len(), 1);
    assert!(plan.protection.contains_key(&name(b"aaaa")));
}

#[test]
fn shared_pack_merges_by_entry_and_bounds_retention_to_member() {
    let mut member = content(b"aaaa");
    let mut second = content(b"bbbb").manifest.shards.remove(0);
    second.offset = 4;
    second.index = 1;
    member.manifest.shards.push(second);
    member.manifest.original_size = 8;
    member.manifest.content_root_blake3 = crate::manifest::content_root_v1(&member.manifest.shards);
    member.pack = Some(PackSlice { offset: 0 });
    member.size = 2;
    let mut plan = Plan::default();
    plan.include(Mode::Keep, &member);
    member.pack = Some(PackSlice { offset: 2 });
    plan.include(Mode::Working, &member);
    member.pack = Some(PackSlice { offset: 4 });
    plan.include(Mode::Online, &member);
    assert_eq!(plan.protection.len(), 1);
    assert!(plan.protection[&name(b"aaaa")] == Protection::Keep);
    assert_eq!(
        plan.ahead[&prefetch::stream_key(&member.manifest)],
        Ahead::Off
    );
    member.pack = Some(PackSlice { offset: 3 });
    plan.include(Mode::Working, &member);
    assert!(plan.protection[&name(b"aaaa")] == Protection::Keep);
    assert!(plan.protection[&name(b"bbbb")] == Protection::Working);
}

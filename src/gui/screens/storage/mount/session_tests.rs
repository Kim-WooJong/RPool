//! Several sessions at once: switching, conflicts, unmounting and closing.
use super::form::MountForm;
use super::session::{MountSession, SessionSpec};
use super::sessions::{free_drive_letter, Conflict};
use crate::gui::settings::GuiSettings;
use crate::gui::state::GuiState;

fn spec(pool: &str, workspace: &str, mountpoint: &str) -> SessionSpec {
    SessionSpec {
        pool: pool.into(),
        workspace: workspace.into(),
        mountpoint: mountpoint.into(),
        frontend: Some(crate::cli::Frontend::Dav),
        reads: Vec::new(),
    }
}

/// Selects `pool` with these settings and marks its session running.
fn mount(
    form: &mut MountForm,
    settings: &mut GuiSettings,
    pool: &str,
    workspace: &str,
    mountpoint: &str,
    control: Option<tempfile::TempDir>,
) {
    form.select_pool(pool.into(), settings);
    form.workspace = workspace.into();
    form.mountpoint = mountpoint.into();
    form.session = MountSession::fake_running(spec(pool, workspace, mountpoint), control);
}

fn running_pools(form: &MountForm) -> Vec<String> {
    form.mounted_sessions()
        .into_iter()
        .map(|s| s.pool)
        .collect()
}

/// The Drive page with "family" mounted and shown, and "work" mounted in
/// the background (layout fixture).
pub(crate) fn with_two_sessions(state: &mut GuiState) {
    let (form, settings) = (&mut state.mount, &mut state.settings);
    mount(form, settings, "work", "/rpool/work", "/mnt/work", None);
    mount(
        form,
        settings,
        "family",
        "/rpool/family",
        "/mnt/family",
        None,
    );
}

#[test]
fn two_pools_run_side_by_side_and_selection_never_stops_them() {
    let mut settings = GuiSettings::default();
    let mut form = MountForm::from_settings(&settings);
    mount(&mut form, &mut settings, "A", "/ws/A", "/mnt/A", None);
    mount(&mut form, &mut settings, "B", "/ws/B", "/mnt/B", None);
    assert_eq!(running_pools(&form), ["A", "B"]);
    for pool in ["A", "C", "B", "A"] {
        form.select_pool(pool.into(), &mut settings);
        assert_eq!(running_pools(&form), ["A", "B"], "after selecting {pool}");
        assert!(form
            .mounted_sessions()
            .iter()
            .all(|s| !s.stopping && s.mounted));
    }
    // The shown pool's form and session belong together again.
    assert_eq!(form.pool, "A");
    assert_eq!(form.workspace, "/ws/A");
    assert!(form.is_running());
    let shown: Vec<_> = form
        .mounted_sessions()
        .into_iter()
        .filter(|s| s.selected)
        .collect();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].pool, "A");
    assert_eq!(shown[0].mountpoint, "/mnt/A");
    assert_eq!(shown[0].frontend, "WebDAV");
    assert!(form.any_running());
}

#[test]
fn same_pool_workspace_or_mountpoint_is_refused_before_starting() {
    let mut settings = GuiSettings::default();
    let mut form = MountForm::from_settings(&settings);
    let root = tempfile::tempdir().unwrap();
    let ws = |name: &str| root.path().join(name).display().to_string();
    mount(&mut form, &mut settings, "A", &ws("A"), "/mnt/A", None);
    // The running selected pool cannot start a second time.
    assert_eq!(form.conflict(0), Some(Conflict::Pool("A".into())));

    form.select_pool("B".into(), &mut settings);
    form.workspace = ws("A");
    form.mountpoint = "/mnt/B".into();
    assert_eq!(form.conflict(0), Some(Conflict::Workspace("A".into())));
    assert_eq!(form.conflict(1), Some(Conflict::Workspace("A".into())));
    // A workspace inside the running one would share its files too.
    form.workspace = ws("A/inner");
    assert_eq!(form.conflict(1), Some(Conflict::Workspace("A".into())));
    let error = form.start_action("rclone", 0).unwrap_err();
    assert_eq!(error, Conflict::Workspace("A".into()).message());
    assert!(!form.is_running());

    form.workspace = ws("B");
    form.mountpoint = "/mnt/A/".into();
    assert!(matches!(form.conflict(0), Some(Conflict::Mountpoint(pool, None)) if pool == "A"));
    // Sync and maintenance mount nothing, so only the workspace matters.
    assert_eq!(form.conflict(1), None);
    form.mountpoint = "/mnt/B".into();
    assert_eq!(form.conflict(0), None);

    // The recovery source is read, so it must not be a running workspace.
    form.recovery_source = ws("A");
    assert_eq!(
        form.conflict(super::form::RECOVERY),
        Some(Conflict::Workspace("A".into()))
    );
}

#[test]
fn a_taken_drive_letter_offers_a_free_one() {
    let mut settings = GuiSettings::default();
    let mut form = MountForm::from_settings(&settings);
    mount(&mut form, &mut settings, "A", "/ws/A", "R:", None);
    form.select_pool("B".into(), &mut settings);
    form.workspace = "/ws/B".into();
    form.mountpoint = "r:\\".into();
    let conflict = form.conflict(0);
    assert!(matches!(&conflict, Some(Conflict::Mountpoint(pool, _)) if pool == "A"));
    if cfg!(not(windows)) {
        // Real Windows drives may occupy letters; elsewhere none do.
        assert_eq!(
            conflict,
            Some(Conflict::Mountpoint("A".into(), Some("S:".into())))
        );
        form.avoid_taken_drive_letter();
        assert_eq!(form.mountpoint, "S:");
        assert_eq!(form.conflict(0), None);
        assert_eq!(
            free_drive_letter(&["R:".into(), "s:/".into()]),
            Some("T:".into())
        );
        let mut all: Vec<String> = ('D'..='Z').map(|l| format!("{l}:")).collect();
        all.pop();
        assert_eq!(free_drive_letter(&all), Some("Z:".into()));
        all.push("Z:".into());
        assert_eq!(free_drive_letter(&all), None);
    }
}

#[test]
fn unmounting_one_pool_leaves_the_other_running() {
    let mut settings = GuiSettings::default();
    let mut form = MountForm::from_settings(&settings);
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (stop_a, stop_b) = (a.path().join("stop"), b.path().join("stop"));
    mount(&mut form, &mut settings, "A", "/ws/A", "/mnt/A", Some(a));
    mount(&mut form, &mut settings, "B", "/ws/B", "/mnt/B", Some(b));
    let a_id = form
        .mounted_sessions()
        .iter()
        .find(|s| s.pool == "A")
        .unwrap()
        .id;
    form.stop_session(a_id).unwrap();
    assert!(stop_a.exists() && !stop_b.exists());
    let stopping: Vec<_> = form
        .mounted_sessions()
        .into_iter()
        .map(|s| (s.pool, s.stopping))
        .collect();
    assert_eq!(stopping, [("A".into(), true), ("B".into(), false)]);

    // A's process exits in the background; B keeps running and stays shown.
    form.background
        .get_mut(&a_id)
        .unwrap()
        .runner
        .fake_finish(true);
    form.poll();
    assert_eq!(running_pools(&form), ["B"]);
    assert_eq!(form.finished_background()[0].0, a_id);
    assert_eq!(form.finished_background()[0].1.pool, "A");
    assert!(form.is_running());
    // Showing A again presents its result; its stopped session is then dropped.
    form.select_pool("A".into(), &mut settings);
    assert!(!form.is_running() && form.session.notice.is_some());
    assert!(form.finished_background().is_empty());
    form.select_pool("B".into(), &mut settings);
    assert!(form.finished_background().is_empty());
    assert_eq!(running_pools(&form), ["B"]);
}

#[test]
fn additional_same_pool_sessions_stop_by_run_and_keep_default_profile() {
    let root = tempfile::tempdir().unwrap();
    let a = tempfile::tempdir_in(root.path()).unwrap();
    let b = tempfile::tempdir_in(root.path()).unwrap();
    let (stop_a, stop_b) = (a.path().join("stop"), b.path().join("stop"));
    let wa = root.path().join("workspace-a").display().to_string();
    let wb = root.path().join("workspace-b").display().to_string();
    let mut settings = GuiSettings::default();
    let mut form = MountForm::from_settings(&settings);
    mount(&mut form, &mut settings, "A", &wa, "R:", Some(a));
    let a_id = form.session.id;
    form.session.notice = Some("primary notice".into());
    form.add_mount_draft(&mut settings);
    assert!(form.additional && form.workspace.is_empty() && !form.is_running());
    assert_eq!(settings.mount_profiles["A"].workspace, wa);
    form.workspace = wa.clone();
    form.mountpoint = "S:".into();
    assert_eq!(form.conflict(0), Some(Conflict::Workspace("A".into())));
    form.workspace = wb.clone();
    form.mountpoint = "r:/".into();
    assert!(matches!(form.conflict(0), Some(Conflict::Mountpoint(_, _))));
    form.mountpoint = "S:".into();
    assert_eq!(form.conflict(0), None);
    assert_eq!(form.conflict(6), Some(Conflict::Pool("A".into())));
    assert_eq!(form.conflict_for(0, true), Some(Conflict::Pool("A".into())));
    form.save_mount_settings(&mut settings).unwrap();
    assert_eq!(settings.mount_profiles["A"].workspace, wa);
    form.session = MountSession::fake_running(spec("A", &wb, "S:"), Some(b));
    let b_id = form.session.id;
    assert_ne!(a_id, b_id);
    assert_eq!(form.mounted_sessions().len(), 2);
    form.select_session(a_id, &mut settings);
    assert_eq!(form.workspace, wa);
    assert_eq!(form.session.notice.as_deref(), Some("primary notice"));
    form.stop_session(b_id).unwrap();
    assert!(stop_b.exists() && !stop_a.exists());
    assert_eq!(form.session.id, a_id);
    form.background
        .get_mut(&b_id)
        .unwrap()
        .runner
        .fake_finish(true);
    form.poll();
    form.select_session(b_id, &mut settings);
    assert_eq!(form.workspace, wb);
    assert!(form.additional);
    form.select_session(a_id, &mut settings);
    form.add_mount_draft(&mut settings);
    let restarted = tempfile::tempdir_in(root.path()).unwrap();
    let restarted_stop = restarted.path().join("stop");
    form.session = MountSession::fake_running(spec("A", &wb, "S:"), Some(restarted));
    assert!(form.stop_session(b_id).is_err());
    assert!(!restarted_stop.exists() && !stop_a.exists());
    assert_eq!(settings.mount_profiles["A"].workspace, wa);
}

#[test]
fn auto_dav_fallback_uses_the_observed_frontend_but_never_an_unrelated_child() {
    use crate::cli::Frontend;
    use crate::gui::screens::monitoring::{sample, MonitoringState};
    let now = 1_750_000_000;
    let root = tempfile::tempdir().unwrap();
    let control = tempfile::tempdir_in(root.path()).unwrap();
    let key = crate::monitor::model::control_key(&control.path().join("stop"));
    let workspace = root.path().join("a").join("..").join("b");
    let mut form = MountForm::default();
    let mut launch = spec("family", workspace.to_str().unwrap(), "R:");
    launch.frontend = Some(Frontend::Fuse);
    form.session = MountSession::fake_running(launch, Some(control));
    form.session.runner.fake_child_started(4242);
    let id = form.session.id;
    let mut entry = sample::entry("a1", "family", "R:", "dav");
    entry.workspace = std::path::absolute(&workspace)
        .unwrap()
        .display()
        .to_string();
    let mut monitoring = MonitoringState::default();
    monitoring.reconcile(vec![entry]);
    let mut status = sample::family_status(now);
    status.publication.as_mut().unwrap().control_key = Some(key);
    monitoring.mounts[0].record(Some(status));
    form.session.profile = Some(crate::gui::settings::MountProfile {
        frontend: Frontend::Auto,
        native_read_only: false,
        ..Default::default()
    });
    assert_eq!(
        form.delivery(id, &monitoring, now).unwrap().frontend,
        "WebDAV"
    );
    form.session.profile.as_mut().unwrap().native_read_only = true;
    assert!(form.delivery(id, &monitoring, now).is_none());
    form.session.profile.as_mut().unwrap().native_read_only = false;
    form.session.profile.as_mut().unwrap().frontend = Frontend::Fuse;
    assert!(form.delivery(id, &monitoring, now).is_none());
    form.session.profile.as_mut().unwrap().frontend = Frontend::Auto;
    monitoring.mounts[0].entry.mountpoint = "S:".into();
    assert!(form.delivery(id, &monitoring, now).is_none());
    monitoring.mounts[0].entry.mountpoint = "R:".into();
    monitoring.mounts[0].entry.workspace.push_str("-other");
    assert!(form.delivery(id, &monitoring, now).is_none());
}

#[test]
fn delivery_is_bound_to_the_exact_run_and_cannot_redirect_a_stop() {
    use super::status_bar::unmount_hint;
    use crate::gui::screens::monitoring::{sample, MonitoringState};
    use crate::monitor::model::control_key;
    let now = 1_750_000_000;
    let root = tempfile::tempdir().unwrap();
    let a = tempfile::tempdir_in(root.path()).unwrap();
    let b = tempfile::tempdir_in(root.path()).unwrap();
    let stop_a = a.path().join("stop");
    let stop_b = b.path().join("stop");
    let wa = root.path().join("one").display().to_string();
    let wb = root.path().join("two").display().to_string();
    let mut form = MountForm::default();
    form.session = MountSession::fake_running(spec("family", &wa, "R:"), Some(a));
    let a_id = form.session.id;
    let mut other = MountSession::fake_running(spec("family", &wb, "S:"), Some(b));
    other.runner.fake_child_started(4243);
    let b_id = other.id;
    form.background.insert(b_id, other);
    let mut one = sample::entry("a1", "family", "r:/", "dav");
    one.workspace = wa;
    let mut two = sample::entry("b2", "family", "S:", "dav");
    two.workspace = wb;
    two.pid = 4243;
    let mut monitoring = MonitoringState::default();
    monitoring.reconcile(vec![two.clone(), one.clone()]);
    let mut first = sample::family_status(now);
    first.queue = Default::default();
    first.publication.as_mut().unwrap().control_key = Some(control_key(&stop_a));
    let mut second = sample::family_status(now);
    let p = second.publication.as_mut().unwrap();
    p.mount_id = two.id.clone();
    p.control_key = Some(control_key(&stop_b));
    p.unpublished = Default::default();
    monitoring.mounts[0].record(Some(second.clone()));
    monitoring.mounts[1].record(Some(first.clone()));
    assert!(form.delivery(a_id, &monitoring, now).is_none()); // not started
    form.session.runner.fake_child_started(4242);
    let view_a = form.delivery(a_id, &monitoring, now).unwrap();
    let view_b = form.delivery(b_id, &monitoring, now).unwrap();
    assert_eq!(view_a.queue, "Transfer queue: 0 (0 B)");
    assert!(view_a.publication.contains("file changes 3"));
    assert!(view_b.queue.contains("37 "));
    assert!(view_b.publication.contains("file changes 0"));
    assert_eq!((view_a.waiting, view_b.waiting), (Some(true), Some(true)));
    assert!(unmount_hint(Some(&view_a)).contains("Keep this workspace"));
    assert!(unmount_hint(None).contains("Keep this workspace"));
    second.queue = Default::default();
    monitoring.mounts[0].record(Some(second.clone()));
    let zero = form.delivery(b_id, &monitoring, now).unwrap();
    assert_eq!(zero.waiting, Some(false));
    assert!(unmount_hint(Some(&zero)).contains("does not wait"));
    assert!(form.delivery(a_id, &monitoring, now + 11).is_none());
    assert!(form.delivery(a_id, &monitoring, now - 1).is_none());
    monitoring.mounts[1].record(Some(second)); // different registry run
    assert!(form.delivery(a_id, &monitoring, now).is_none());
    let mut reused = first.clone();
    reused.publication.as_mut().unwrap().control_key = Some(control_key(&stop_b));
    monitoring.mounts[1].record(Some(reused)); // reused PID, even the same target
    assert!(form.delivery(a_id, &monitoring, now).is_none());
    let mut legacy = first.clone();
    legacy.publication = None;
    monitoring.mounts[1].record(Some(legacy));
    assert!(form.delivery(a_id, &monitoring, now).is_none());
    monitoring.mounts[1].record(Some(first));
    monitoring.mounts[1].entry.pid += 1;
    assert!(form.delivery(a_id, &monitoring, now).is_none());
    monitoring.mounts[1].entry = one.clone();
    let mut duplicate = one.clone();
    duplicate.id = "ambiguous".into();
    monitoring.reconcile(vec![two, one, duplicate]);
    assert!(form.delivery(a_id, &monitoring, now).is_none());
    assert!(!stop_a.exists() && !stop_b.exists());
    form.stop_session(b_id).unwrap();
    assert!(stop_b.exists() && !stop_a.exists());
    assert!(!form.session.stopping);
}

#[test]
fn starting_again_replaces_the_run_id_and_only_manual_extra_mounts_use_the_guard() {
    use clap::Parser;
    let work = tempfile::tempdir().unwrap();
    let workspace = work.path().display().to_string();
    let mut form = MountForm::default();
    form.pool = "A".into();
    form.workspace = workspace.clone();
    form.mountpoint = "S:".into();
    let extra_flag = "--additional-gui-mount";
    assert!(!form
        .action_args(0, work.path())
        .unwrap()
        .iter()
        .any(|arg| arg == extra_flag));
    form.additional = true;
    assert!(form
        .action_args(0, work.path())
        .unwrap()
        .iter()
        .any(|arg| arg == extra_flag));
    for action in [1, 2, 6] {
        assert!(!form
            .action_args(action, work.path())
            .unwrap()
            .iter()
            .any(|arg| arg == extra_flag));
    }
    assert!(crate::cli::Cli::try_parse_from([
        "rpool",
        "mount",
        "--pool=A",
        "--workspace",
        &workspace,
        "--mountpoint=S:",
        "--additional-gui-mount",
        "--login-mount",
    ])
    .is_err());

    let snapshot = spec("A", &workspace, "S:");
    form.session.runner.fake_running("first");
    form.session
        .started(tempfile::tempdir().unwrap(), snapshot.clone(), 0);
    let old = form.session.id;
    form.session.runner.fake_finish(true);
    form.poll();
    let next = tempfile::tempdir().unwrap();
    let next_stop = next.path().join("stop");
    form.session.runner.fake_running("second");
    form.session.started(next, snapshot, 0);
    assert_ne!(old, form.session.id);
    assert!(form.stop_session(old).is_err());
    assert!(!next_stop.exists());
    form.stop_session(form.session.id).unwrap();
    assert!(next_stop.exists());
}

#[test]
fn monitor_workspace_does_not_inherit_another_connections_worker_or_imports() {
    let root = tempfile::tempdir().unwrap();
    let primary = root.path().join("primary").display().to_string();
    let extra = root.path().join("extra").display().to_string();
    let mut settings = GuiSettings::default();
    settings.mount_profiles.insert(
        "P".into(),
        crate::gui::settings::MountProfile {
            workspace: primary.clone(),
            pc_name: "primary-worker".into(),
            manifests: vec!["primary-only.json".into()],
            mountpoint: "R:".into(),
            ..Default::default()
        },
    );
    let mut form = MountForm::from_settings(&settings);
    form.manage_pending_workspace("P".into(), extra.clone(), &mut settings);
    assert_eq!(form.workspace, extra);
    assert!(form.additional && form.pc_name.is_empty() && form.manifests.is_empty());
    assert_eq!(settings.mount_profiles["P"].pc_name, "primary-worker");
    form.manage_pending_workspace("P".into(), primary.clone(), &mut settings);
    assert_eq!(form.workspace, primary);
    assert!(!form.additional);
    assert_eq!(form.pc_name, "primary-worker");
    assert_eq!(form.manifests, ["primary-only.json"]);
}

#[test]
fn closing_requests_a_graceful_stop_of_every_session() {
    let mut settings = GuiSettings::default();
    let mut form = MountForm::from_settings(&settings);
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (dir_a, dir_b) = (a.path().to_path_buf(), b.path().to_path_buf());
    mount(&mut form, &mut settings, "A", "/ws/A", "/mnt/A", Some(a));
    mount(&mut form, &mut settings, "B", "/ws/B", "/mnt/B", Some(b));
    form.stop_all();
    assert!(form.mounted_sessions().iter().all(|s| s.stopping));
    assert!(dir_a.join("stop").exists() && dir_b.join("stop").exists());
    // Dropping (window gone) keeps both control directories for the children.
    std::fs::remove_file(dir_a.join("stop")).unwrap();
    std::fs::remove_file(dir_b.join("stop")).unwrap();
    drop(form);
    assert!(dir_a.join("stop").exists() && dir_b.join("stop").exists());
    std::fs::remove_dir_all(dir_a).unwrap();
    std::fs::remove_dir_all(dir_b).unwrap();
}

#[test]
fn a_deferred_layout_change_is_read_from_the_mount_status() {
    use crate::mount::layout_refresh::{Deferral, Layout, STATUS_FILE};
    let mut settings = GuiSettings::default();
    let mut form = MountForm::from_settings(&settings);
    let control = tempfile::tempdir().unwrap();
    let layout = |mib: u64, parity| Layout {
        shard_size: mib << 20,
        placement: crate::models::Placement::RoundRobin,
        data_shards: 2,
        parity_shards: parity,
    };
    let deferral = Deferral {
        pending: 2,
        active: layout(1, 1),
        requested: layout(2, 0),
    };
    std::fs::write(
        control.path().join(STATUS_FILE),
        serde_json::to_vec(&deferral).unwrap(),
    )
    .unwrap();
    mount(
        &mut form,
        &mut settings,
        "A",
        "/ws/A",
        "/mnt/A",
        Some(control),
    );
    form.session.capacity_read -= std::time::Duration::from_secs(2);
    form.poll();
    assert_eq!(form.session.layout_status, Some(deferral));
}

//! Top of the screen: what is mounted where, and the primary actions.
use super::form::MountForm;
use super::sessions::Conflict;
use crate::gui::i18n::{tr, trf};
use crate::gui::screens::monitoring::delivery::{self, DeliveryView};
use crate::gui::settings::GuiSettings;
use crate::gui::state::GuiState;
use crate::gui::theme;
use crate::gui::widgets::{status_badge, toolbar, StatusTone};
use eframe::egui;

pub(super) fn unmount_hint(view: Option<&DeliveryView>) -> &'static str {
    if view.and_then(|v| v.waiting) == Some(false) {
        tr("Save and close open files first. Unmount does not wait for remote publication.")
    } else {
        tr("Save and close open files first. Unmount does not wait for remote publication. Keep this workspace and restart or sync it to retry.")
    }
}

/// Saves this pool's settings, then starts `action`; errors become the notice.
pub(super) fn run(
    form: &mut MountForm,
    settings: &mut GuiSettings,
    action: impl FnOnce(&mut MountForm, &str) -> Result<(), String>,
) {
    // Shard transfers are a setting of this PC (Settings › Network).
    form.workers = settings.workers.clamp(1, 256) as u64;
    let result = form
        .save_mount_settings(settings)
        .and_then(|()| action(form, &settings.rclone));
    if let Err(error) = result {
        form.session.notice = Some(error);
    }
}

/// Why Mount is unavailable, with a free drive letter to take if one is.
fn conflict_line(ui: &mut egui::Ui, form: &mut MountForm, conflict: &Conflict) {
    ui.add_space(theme::SUBSECTION_GAP);
    ui.horizontal_wrapped(|ui| {
        let color = theme::warning_colors(ui.visuals().dark_mode).1;
        ui.colored_label(color, conflict.message());
        if let Conflict::Mountpoint(_, Some(free)) = conflict {
            if ui
                .button(trf("Use {letter}", &[("letter", free)]))
                .clicked()
            {
                form.mountpoint = free.clone();
            }
        }
    });
}

/// Active runs use immutable launch inputs. Offline tools use the current form.
pub(super) fn target(ui: &mut egui::Ui, form: &MountForm) {
    let spec = form
        .session
        .spec
        .as_ref()
        .filter(|_| form.session.is_running());
    let (pool, workspace, mountpoint) = match spec {
        Some(s) => (s.pool.as_str(), s.workspace.as_str(), s.mountpoint.as_str()),
        None => (
            form.pool.trim(),
            form.workspace.trim(),
            form.mountpoint.trim(),
        ),
    };
    ui.horizontal_wrapped(|ui| {
        ui.strong(if form.additional {
            tr("Additional connection")
        } else {
            tr("Selected connection")
        });
        ui.label(if pool.is_empty() {
            tr("No pool selected")
        } else {
            pool
        });
        if form.session.is_running() && !form.session.is_mounted() {
            ui.label(tr("sync or maintenance"));
        } else {
            ui.label(if cfg!(windows) {
                tr("Drive letter")
            } else {
                tr("Mount folder")
            });
            ui.strong(if mountpoint.is_empty() {
                tr("no mountpoint")
            } else {
                mountpoint
            });
        }
    });
    let path = if workspace.is_empty() {
        tr("No workspace selected")
    } else {
        workspace
    };
    ui.add(egui::Label::new(format!("{} · {path}", tr("Workspace"))).wrap());
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut GuiState) {
    let (form, settings) = (&mut state.mount, &mut state.settings);
    let id = form.session.id;
    let mounted = form.session.is_mounted();
    let running = form.session.is_running();
    let view = form.delivery(id, &state.monitoring, crate::utils::now_unix());
    theme::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        target(ui, form);
        ui.horizontal_wrapped(|ui| {
            if form.session.stopping {
                status_badge(ui, tr("Stopping"), StatusTone::Warning);
            } else if running {
                status_badge(ui, tr("Running"), StatusTone::Info);
            } else {
                status_badge(ui, tr("Not mounted"), StatusTone::Neutral);
                if form.session.spec.is_some() {
                    super::sessions_strip::outcome(ui, &form.session);
                }
            }
            if mounted || !running {
                if let Some(live) = &view {
                    ui.label(drive_name(&live.frontend));
                } else {
                    let frontend = if mounted {
                        form.session.spec.as_ref().and_then(|s| s.frontend)
                    } else {
                        form.spec_for(0).frontend
                    };
                    let name = frontend.map(super::sessions::frontend_label).unwrap_or(tr("Unknown"));
                    ui.label(trf("Expected: {frontend}", &[("frontend", &drive_name(name))]));
                }
                let read_only = if mounted {
                    form.session.profile.as_ref().is_some_and(|p| p.native_read_only)
                } else {
                    form.native_read_only
                };
                if read_only {
                    ui.label(tr("Read-only requested"));
                }
            }
        });
        if let Some(notice) = &form.session.notice {
            ui.add(egui::Label::new(notice).wrap());
        }
        if mounted {
            ui.separator();
            ui.strong(tr("Transfer queue · Remote publication · Incoming metadata"));
            delivery::show(ui, view.as_ref());
            if view.is_none() {
                theme::hint(ui, tr("Incoming metadata status unavailable"));
            }
            ui.separator();
            theme::hint(ui, unmount_hint(view.as_ref()));
        }
        ui.add_space(theme::SUBSECTION_GAP);
        if running {
            toolbar(ui, |ui| {
                let stop = if mounted { tr("Unmount") } else { tr("Stop") };
                if ui.add_enabled(!form.session.stopping, egui::Button::new(stop))
                    .on_hover_text(if mounted { unmount_hint(view.as_ref()) } else { stop })
                    .clicked() {
                    if let Err(error) = form.stop_session(id) {
                        form.session.notice = Some(error);
                    }
                }
                ui.spinner();
                if form.session.stopping {
                    ui.label(tr("Stopping; pending edits stay local."));
                }
            });
            if form.session.stopping {
                ui.collapsing(tr("Force stop"), |ui| {
                    theme::hint(ui, tr("Only after Unmount hangs. Can interrupt uploads; edits stay in the local cache. Restart the same workspace to recover."));
                    if ui.button(tr("Force stop")).clicked() && form.session.id == id && form.session.stopping {
                        form.session.runner.cancel();
                    }
                });
            }
        } else {
            idle_controls(ui, form, settings);
        }
    });
}

/// On macOS the WebDAV route is presented to the OS via rclone nfsmount.
fn drive_name(label: &str) -> &str {
    match label {
        "WebDAV" if cfg!(target_os = "macos") => "WebDAV / NFS",
        "FUSE" if cfg!(target_os = "macos") => "macFUSE",
        other => other,
    }
}

fn idle_controls(ui: &mut egui::Ui, form: &mut MountForm, settings: &mut GuiSettings) {
    let ready = !form.pool.trim().is_empty() && !form.workspace.trim().is_empty();
    let mount_conflict = form.conflict(0);
    let workspace_busy = form.conflict(1).is_some();
    let missing_native = form.native_read_only && !form.native_selected();
    let mac_warning = form.mac_write_warning();
    let can_mount = ready && !form.mountpoint.trim().is_empty()
        && mount_conflict.is_none() && !missing_native && mac_warning.is_none();
    if let Some(warning) = mac_warning {
        theme::hint(ui, warning);
    }
    if missing_native {
        theme::hint(ui, tr("Read-only mounting requires a native frontend."));
    }
    if !form.manifests.is_empty() {
        theme::hint(ui, tr("Adds archives made with Upload to the drive at the next Mount or Sync. Pool membership is never inferred."));
    }
    toolbar(ui, |ui| {
        if ui.button(tr("Connection settings")).clicked() {
            form.tab = crate::gui::state::DriveTab::Options;
        }
        #[cfg(target_os = "macos")]
        if crate::cli::Frontend::native_here() == Some(crate::cli::Frontend::Fuse)
            && (mac_warning.is_some() || form.frontend == crate::cli::Frontend::Dav)
        {
            let available = ready && !form.mountpoint.trim().is_empty()
                && mount_conflict.is_none() && form.manifests.is_empty();
            if ui.add_enabled(available, egui::Button::new(tr("Browse once with macFUSE (read-only)")))
                .on_hover_text(tr("Does not save settings or change login mounts. No listed archive imports."))
                .clicked()
            {
                if let Err(error) = form.browse_mac_once(settings) {
                    form.session.notice = Some(error);
                }
                return;
            }
        }
        if ui
            .add_enabled(can_mount, egui::Button::new(tr("Mount")))
            .clicked()
        {
            run(form, settings, |form, rclone| form.start(rclone, false));
        }
        if ui
            .add_enabled(ready && !workspace_busy, egui::Button::new(tr("Sync now")))
            .on_hover_text(tr(
                "Upload pending changes and fetch metadata without mounting.",
            ))
            .clicked()
        {
            run(form, settings, |form, rclone| form.start(rclone, true));
        }
        if ui
            .add_enabled(
                ready && !workspace_busy,
                egui::Button::new(tr("Check capacity")),
            )
            .on_hover_text(tr("Measure every account's quota without mounting."))
            .clicked()
        {
            run(form, settings, |form, rclone| form.start_action(rclone, 2));
        }
    });
    if let Some(conflict) = &mount_conflict {
        conflict_line(ui, form, conflict);
    }
}

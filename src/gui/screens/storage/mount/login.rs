//! Explicit Drive-page controls and one-shot dispatch on desktop login.
use crate::gui::i18n::{tr, trf};
use crate::gui::settings::MountProfile;
use crate::gui::state::GuiState;
use crate::gui::theme;
use crate::login_mount::{self, Consent};
use eframe::egui;
use std::path::Path;

/// The stored profile is still the same target and mode that the user approved.
fn matches_profile(consent: &Consent, profile: &MountProfile) -> bool {
    consent.workspace == Path::new(profile.workspace.trim())
        && consent.mountpoint == Path::new(profile.mountpoint.trim())
        && consent.read_only == profile.native_read_only
}

/// Called exactly once by the login GUI, not by ordinary application startup.
pub(crate) fn start_login_mounts(state: &mut GuiState) {
    // Read again after the grace period in case another instance withdrew consent.
    let choices = match login_mount::choices() {
        Ok(choices) => choices,
        Err(error) => {
            state
                .login_notices
                .push(trf("Login mounting: {error}", &[("error", &error)]));
            return;
        }
    };
    let settings = crate::gui::settings::load("rclone");
    for (name, consent) in &choices {
        let result = (|| {
            let profile = settings
                .mount_profiles
                .get(name)
                .filter(|profile| matches_profile(consent, profile))
                .ok_or_else(|| {
                    tr("Saved mount settings changed. Approve this pool again in Drive.").to_owned()
                })?;
            if !state.pool_definitions.contains_key(name) {
                return Err(tr("This pool no longer exists.").into());
            }
            let rclone = consent
                .rclone
                .to_str()
                .ok_or_else(|| tr("Invalid rclone executable path.").to_owned())?;
            state
                .mount
                .start_login(name, profile.clone(), settings.workers, rclone)
        })();
        if let Err(error) = result {
            state.login_notices.push(trf(
                "Login mount skipped for {pool}: {error}",
                &[("pool", name), ("error", &error)],
            ));
        }
    }
    state.login_choices = choices;
}

/// Present explicit opt-in, refresh and opt-out actions outside the locked mount inputs.
pub(super) fn show(ui: &mut egui::Ui, state: &mut GuiState) {
    let pool = state.mount.pool.clone();
    if state.mount.additional || pool.is_empty() || !state.pool_names.contains(&pool) {
        return;
    }
    let saved = state.login_choices.get(&pool).cloned();
    let profile = state.mount.profile();
    theme::card_section(
        ui,
        tr("Mount at login"),
        Some(tr(
            "Only for this PC. Starts after desktop login and does not mount anything now.",
        )),
        |_| {},
        |ui| {
            if let Some(consent) = &saved {
                ui.label(trf(
                    "Approved target: {path}",
                    &[("path", &consent.mountpoint.display())],
                ));
                if !matches_profile(consent, &profile) {
                    theme::hint(ui, tr("These settings differ from the approved target."));
                }
            }
            ui.horizontal_wrapped(|ui| {
                let enable = if saved.is_some() {
                    tr("Approve again")
                } else {
                    tr("Enable for this pool")
                };
                if ui.button(enable).clicked() {
                    if let Some(warning) = state.mount.mac_write_warning() {
                        state.login_notices = vec![warning.into()];
                        return;
                    }
                    if profile.native_read_only {
                        let frontend = profile.frontend.resolve();
                        if frontend == crate::cli::Frontend::Dav
                            || frontend.ensure_available().is_err()
                        {
                            state.login_notices = vec![tr(
                                "Read-only login mounting requires an available native frontend.",
                            )
                            .into()];
                            return;
                        }
                    }
                    let result = state
                        .mount
                        .save_mount_settings(&mut state.settings)
                        .and_then(|()| {
                            login_mount::enable(
                                &pool,
                                Path::new(profile.workspace.trim()),
                                Path::new(profile.mountpoint.trim()),
                                profile.native_read_only,
                                &state.settings.rclone,
                            )
                            .map_err(|e| format!("{e:#}"))
                        });
                    feedback(
                        state,
                        result,
                        "Login mount registered for the next desktop login.",
                    );
                } else if saved.is_some() && ui.button(tr("Disable for this pool")).clicked() {
                    let result = login_mount::disable(&pool).map_err(|e| format!("{e:#}"));
                    feedback(
                        state,
                        result,
                        "Login mount disabled. Current mounts are unchanged.",
                    );
                }
            });
        },
    );
}

/// Refresh from disk even on partial success (permission may have been withdrawn).
fn feedback(state: &mut GuiState, result: Result<(), String>, success: &'static str) {
    if let Ok(saved) = login_mount::choices() {
        state.login_choices = saved;
    }
    state.login_notices = vec![match result {
        Ok(()) => tr(success).into(),
        Err(error) => trf("Login mounting: {error}", &[("error", &error)]),
    }];
}

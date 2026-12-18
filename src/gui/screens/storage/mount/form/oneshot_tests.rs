use super::*;
use crate::cli::Frontend;
use crate::gui::settings::GuiSettings;

#[test]
fn temporary_access_never_becomes_the_saved_profile() {
    for route in ["pool", "row", "pending"] {
        for (frontend, read_only) in [
            (Frontend::Dav, false),
            (Frontend::Auto, false),
            (Frontend::Dav, true),
        ] {
            let mut settings = GuiSettings::default();
            let mut form = MountForm {
                pool: "a".into(),
                workspace: "/qa/w".into(),
                mountpoint: "/qa/m".into(),
                frontend,
                native_read_only: read_only,
                ..MountForm::default()
            };
            let original = form.profile();
            let id = form
                .with_mac_browse(2, |f| {
                    let mut spec = f.spec_for(0);
                    spec.frontend = Some(Frontend::Fuse);
                    f.session = MountSession::fake_running(spec, None);
                    f.session.profile = Some(f.profile());
                    Ok(f.session.id)
                })
                .unwrap();
            form.select_pool("b".into(), &mut settings);
            assert_eq!(settings.mount_profiles["a"], original);
            match route {
                "pool" => form.select_pool("a".into(), &mut settings),
                "row" => form.select_session(id, &mut settings),
                _ => form.manage_pending_workspace("a".into(), "/qa/w".into(), &mut settings),
            }
            assert_eq!(form.session.id, id);
            assert!(form.session.profile.as_ref().unwrap().native_read_only);
            assert_eq!(
                form.session.profile.as_ref().unwrap().frontend,
                Frontend::Fuse
            );
            assert_eq!(
                form.explorer_profile("a", &settings),
                original,
                "editable access leaked after {route}"
            );
            form.select_pool("b".into(), &mut settings);
            assert_eq!(
                settings.mount_profiles["a"], original,
                "one-shot access persisted after {route}"
            );
        }
    }
}

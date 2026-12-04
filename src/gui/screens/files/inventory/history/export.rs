//! User-requested download of an immutable revision into a chosen local folder.
use super::HistoryForm;
use crate::gui::i18n::{tr, trf};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};

#[derive(Debug)]
pub(crate) struct Running {
    pool: String,
    receiver: Receiver<Result<PathBuf, String>>,
}

pub(crate) fn start(form: &mut HistoryForm, rclone: &str, pool: &str, id: String, name: &str) {
    if form.export.is_some() {
        form.pool(pool).notice = Some((false, tr("A local copy is already being saved.").into()));
        return;
    }
    let Some(directory) = rfd::FileDialog::new()
        .set_title(tr("Choose a local folder for the copy"))
        .pick_folder()
    else {
        return;
    };
    let name = name.to_owned();
    let rclone = rclone.to_owned();
    let pool = pool.to_owned();
    let requested_pool = pool.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = crate::drive_history::export::save_to_folder(
            &rclone,
            &requested_pool,
            &id,
            &name,
            &directory,
        )
        .map_err(|error| format!("{error:#}"));
        let _ = sender.send(result);
    });
    form.export = Some(Running { pool, receiver });
}

pub(crate) fn poll(form: &mut HistoryForm) -> bool {
    let Some(running) = &form.export else {
        return false;
    };
    let result = match running.receiver.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return true,
        Err(TryRecvError::Disconnected) => {
            Err(tr("The version download stopped unexpectedly.").to_owned())
        }
    };
    let pool = running.pool.clone();
    form.export = None;
    if let Ok(path) = &result {
        form.pool(&pool).exported_path = Some(path.clone());
    }
    form.pool(&pool).notice = Some(match result {
        Ok(path) => (
            true,
            trf(
                "Saved a local version copy to {path}",
                &[("path", &path.display())],
            ),
        ),
        Err(error) => (
            false,
            trf("Could not save the version: {error}", &[("error", &error)]),
        ),
    });
    false
}

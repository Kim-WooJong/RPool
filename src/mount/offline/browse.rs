//! Standalone offline viewer. Never initialize the normal GUI, which loads
//! settings and runs provider discovery, login mounting and scheduled work.
mod screen;
mod verified;

use super::{Pin, Snapshot, Store};
use crate::gui::i18n::tr;
use anyhow::{anyhow, ensure, Result};
use eframe::egui;
use screen::{Action, Directory};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use verified::Preview;

/// Immutable receipt checked against the caller's exact ID, plus at most one
/// in-memory file window. No background job carries a workspace or executable.
struct Ready {
    /// Same pinned, validated receipt throughout the session.
    snapshot: Arc<Snapshot>,
    /// None in directory mode.
    file: Option<Preview>,
}

/// Only one outstanding operation. No stale result can replace a newer one.
enum View {
    /// No data is displayed during either kind of verification.
    Checking(JoinHandle<Result<Ready>>),
    /// Initial full verification or subsequent requested-file check succeeded.
    Ready(Ready),
    /// Fail closed; explicitly reconnect to try again.
    Failed,
}

/// Sole owner of the viewer state and of the local read worker.
struct Browser {
    /// No mutable latest alias, account settings or workspace handle.
    pin: Arc<Pin>,
    /// Directory position is retained when closing a file.
    directory: Directory,
    /// No content from a failed or pending read can be displayed.
    view: View,
    /// Always show bytes rather than detecting UTF-8 per page.
    hex: bool,
    /// Show code points even when a glyph is missing from the bundled fonts.
    ascii: bool,
    /// Stop just our own worker on ordinary window close.
    stop: Arc<AtomicBool>,
    /// Return a CLI error after a failed or interrupted check.
    complete: Arc<AtomicBool>,
}

impl Browser {
    /// Do disk I/O off the event thread. Subsequent windows recheck the store
    /// and use only the original ID-checked recipe, never a new receipt.
    fn start(&mut self, request: Option<(Arc<Snapshot>, String, u64)>) {
        self.complete.store(false, Ordering::Release);
        let pin = Arc::clone(&self.pin);
        let stop = Arc::clone(&self.stop);
        let worker = thread::Builder::new().name("offline-read".into()).spawn(move || -> Result<Ready> {
            let store = Store::open(&pin.store)?;
            if let Some((snapshot, path, page)) = request {
                let file = Preview::open(&store, &snapshot, path, page, &stop)?;
                Ok(Ready { snapshot, file: Some(file) })
            } else {
                let snapshot = Snapshot::read(&store, &pin.snapshot)?;
                verified::check_all(&store, &snapshot, &stop)?;
                Ok(Ready { snapshot: Arc::new(snapshot), file: None })
            }
        });
        self.view = worker.map_or(View::Failed, View::Checking);
    }

    /// Join only completed reads on the UI thread. No underlying path or
    /// parser error is copied to stdout, the title, or a user-facing error.
    fn poll(&mut self) {
        if !matches!(&self.view, View::Checking(job) if job.is_finished()) {
            return;
        }
        if let View::Checking(job) = std::mem::replace(&mut self.view, View::Failed) {
            if let Ok(Ok(ready)) = job.join() {
                if ready.file.is_none() {
                    self.directory = Directory::new(&ready.snapshot, String::new());
                }
                self.view = View::Ready(ready);
                self.complete.store(true, Ordering::Release);
            }
        }
    }

    /// Drop the previous file immediately on a new request or on Back.
    fn show(&mut self, ui: &mut egui::Ui) {
        use crate::gui::i18n::{self, Language};
        let mut chosen = i18n::language();
        ui.horizontal_wrapped(|ui| {
            for lang in Language::ALL {
                ui.selectable_value(&mut chosen, lang, lang.native_name());
            }
        });
        if chosen != i18n::language() {
            i18n::set_language(chosen);
            i18n::fonts::install(ui.ctx(), chosen);
        }
        ui.heading(tr("RPool offline - read only"));
        ui.label(tr("Local plaintext, not ciphertext. Names and contents are visible on screen."));
        let ready = match &mut self.view {
            View::Checking(_) => {
                ui.label(tr("Verifying local data. Close this window to cancel."));
                ui.ctx().request_repaint_after(Duration::from_millis(100));
                return;
            }
            View::Failed => {
                ui.label(tr("Offline read failed. Check the private store and snapshot ID, then reconnect."));
                return;
            }
            View::Ready(ready) => ready,
        };
        ui.monospace(self.pin.snapshot.as_str());
        ui.checkbox(&mut self.ascii, tr("Escape non-ASCII characters"));
        ui.separator();
        let action = match &mut ready.file {
            Some(file) => screen::file(ui, file, &mut self.hex, self.ascii),
            None => self.directory.show(ui, self.ascii),
        };
        match action {
            Action::Stay => return,
            Action::Enter(path) => self.directory = Directory::new(&ready.snapshot, path),
            Action::Back => ready.file = None,
            Action::Open(path, page) => {
                let snapshot = Arc::clone(&ready.snapshot);
                self.start(Some((snapshot, path, page)));
            }
        }
        ui.ctx().request_repaint();
    }
}

impl eframe::App for Browser {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| self.show(ui));
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let View::Checking(job) = std::mem::replace(&mut self.view, View::Failed) {
            let _ = job.join();
        }
    }
}

/// CLI-only desktop entry. No persistence feature, tray, viewer subprocess,
/// file chooser, URL handler, export, shell, network client, or mountpoint.
pub(super) fn launch(pin: Pin) -> Result<()> {
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 700.0])
            .with_min_inner_size([640.0, 420.0]),
        ..Default::default()
    };
    let complete = Arc::new(AtomicBool::new(false));
    let status = Arc::clone(&complete);
    eframe::run_native(
        "RPool Offline",
        options,
        Box::new(move |cc| {
            crate::gui::i18n::fonts::install(&cc.egui_ctx, crate::gui::i18n::language());
            let mut app = Browser {
                pin: Arc::new(pin),
                directory: Directory::default(),
                view: View::Failed,
                hex: false,
                ascii: false,
                stop: Arc::new(AtomicBool::new(false)),
                complete: status,
            };
            app.start(None);
            Ok(Box::new(app))
        }),
    )
    .map_err(|_| anyhow!("cannot run the RPool offline window"))?;
    ensure!(complete.load(Ordering::Acquire), "offline read failed or was cancelled");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{hex, Args, Command};
    use clap::Parser;

    #[derive(Parser)]
    struct Offline {
        #[command(flatten)]
        args: Args,
    }

    #[test]
    fn browse_is_explicit_and_has_no_network_or_destination_switch() {
        let id = "a".repeat(64);
        let mut argv = vec!["offline", "browse", "--store", "local", "--snapshot", &id];
        assert!(Offline::try_parse_from(&argv).is_err());
        argv.push("--accept-plaintext");
        let parsed = Offline::try_parse_from(&argv).unwrap();
        assert!(matches!(parsed.args.command, Command::Browse { pin, accept_plaintext: true }
            if pin.snapshot == id && hex(&pin.snapshot)));
        for extra in ["--allow-network", "--mountpoint=somewhere", "--workspace=elsewhere"] {
            argv.push(extra);
            assert!(Offline::try_parse_from(&argv).is_err());
            argv.pop();
        }
        assert!(!hex("latest"));
        assert!(!hex(&id[..63]));
    }
}

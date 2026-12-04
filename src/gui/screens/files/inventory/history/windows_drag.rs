//! Windows Explorer receives a real, privately staged immutable file, not
//! a live mount path. Only the already downloaded exact revision is offered.
use crate::drive_history::export::{prepare_shell_copy, ShellCopy};
use crate::gui::i18n::{tr, trf};
use anyhow::{ensure, Context, Result};
use eframe::egui;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::E_NOINTERFACE;
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    IDropSource, OleInitialize, OleUninitialize, CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::Shell::{
    BHID_DataObject, IDataObjectAsyncCapability, IShellItem, SHCreateItemFromParsingName,
    SHDoDragDrop,
};

const READY_FOR: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
struct Version {
    pool: String,
    path: String,
    revision: String,
}

#[derive(Default)]
pub(crate) struct WindowsDrag {
    preparing: Option<(Version, Receiver<Result<ShellCopy, String>>)>,
    ready: Option<(Version, ShellCopy, Instant)>,
    trigger: Option<egui::Pos2>,
    released: Option<egui::Pos2>,
    own_drop: Option<PathBuf>,
    notice: Option<String>,
}

impl std::fmt::Debug for WindowsDrag {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.debug_struct("WindowsDrag")
            .field("preparing", &self.preparing.is_some())
            .field("ready", &self.ready.is_some())
            .finish_non_exhaustive()
    }
}

impl WindowsDrag {
    pub(crate) fn prepare(&mut self, rclone: &str, pool: &str, path: String, revision: String) {
        if self.preparing.is_some() {
            return;
        }
        self.clear();
        let (_, name) = super::paths::split(&path);
        let (tx, rx) = std::sync::mpsc::channel();
        let version = Version {
            pool: pool.into(),
            path,
            revision,
        };
        let work = version.clone();
        let rclone = rclone.to_owned();
        match std::thread::Builder::new()
            .name("rpool-shell-copy".into())
            .spawn(move || {
                let result = prepare_shell_copy(&rclone, &work.pool, &work.revision, &name)
                    .map_err(|error| format!("{error:#}"));
                let _ = tx.send(result);
            }) {
            Ok(_) => self.preparing = Some((version, rx)),
            Err(error) => self.notice = Some(error.to_string()),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.ready = None;
        self.preparing = None;
        self.trigger = None;
        self.notice = None;
    }

    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        pool: &str,
        tree: &super::super::drive_state::DriveTree,
    ) {
        let still_visible = |v: &Version| {
            v.pool == pool
                && super::super::explorer::copy_request(tree, &v.path).is_some_and(|request| {
                    request
                        == super::super::explorer::HistoryRequest::CopyLocal {
                            path: v.path.clone(),
                            revision: v.revision.clone(),
                        }
                })
        };
        if self
            .preparing
            .as_ref()
            .is_some_and(|(v, _)| !still_visible(v))
            || self
                .ready
                .as_ref()
                .is_some_and(|(v, _, until)| !still_visible(v) || Instant::now() >= *until)
        {
            self.clear();
            self.notice = Some(
                tr("The prepared drag expired or the version changed. Prepare it again.").into(),
            );
        }
        if let Some((version, receiver)) = &self.preparing {
            match receiver.try_recv() {
                Err(TryRecvError::Empty) => {
                    ui.weak(tr("Verifying the file for Windows Explorer…"));
                    ui.ctx().request_repaint_after(Duration::from_millis(150));
                }
                done => {
                    let version = version.clone();
                    self.preparing = None;
                    match done.unwrap_or_else(|_| {
                        Err(tr("The version download stopped unexpectedly.").into())
                    }) {
                        Ok(copy) => self.ready = Some((version, copy, Instant::now() + READY_FOR)),
                        Err(error) => {
                            self.notice = Some(trf(
                                "Could not prepare Windows Explorer drag: {error}",
                                &[("error", &error)],
                            ))
                        }
                    }
                }
            }
        }
        if let Some((version, _, until)) = &self.ready {
            ui.ctx()
                .request_repaint_after(until.saturating_duration_since(Instant::now()));
            let (_, name) = super::paths::split(&version.path);
            let (start, cancel) = ui
                .horizontal_wrapped(|ui| {
                    let response = ui
                        .add(
                            egui::Label::new(format!("{}: {name}", tr("Drag to Windows Explorer")))
                                .sense(egui::Sense::drag()),
                        )
                        .on_hover_cursor(egui::CursorIcon::Grab);
                    let start = response
                        .drag_started_by(egui::PointerButton::Primary)
                        .then(|| response.interact_pointer_pos())
                        .flatten();
                    (start, ui.small_button(tr("Cancel")).clicked())
                })
                .inner;
            if cancel {
                self.clear();
            } else {
                self.trigger = start;
            }
        } else if self.preparing.is_some() && ui.small_button(tr("Cancel")).clicked() {
            self.clear();
        }
        if let Some(notice) = &self.notice {
            ui.label(notice);
        }
    }

    /// Runs at the end of the eframe UI callback on the owning STA thread,
    /// outside the egui widget/drag closures. OLE pumps the native drag loop.
    pub(crate) fn dispatch(&mut self, ctx: &egui::Context) {
        let Some(pos) = self.trigger.take() else {
            return;
        };
        let Some((_, copy, _)) = &self.ready else {
            return;
        };
        // The native handoff owns this gesture. End it in egui even if
        // Escape cancels OLE while the physical button is still held.
        self.released = Some(pos);
        ctx.stop_dragging();
        egui::DragAndDrop::clear_payload(ctx);
        if !primary_held() {
            ctx.request_repaint();
            return;
        }
        let path = copy.path();
        self.own_drop = shell_path(&path).ok();
        let result = drag_copy(&path);
        egui::DragAndDrop::clear_payload(ctx);
        match result {
            Ok(true) => {
                self.clear();
                self.notice = Some(tr("Windows accepted the file copy.").into());
            }
            Ok(false) => {}
            Err(error) => {
                self.notice = Some(trf(
                    "Could not start Windows Explorer drag: {error}",
                    &[("error", &error)],
                ))
            }
        }
        ctx.request_repaint();
    }

    /// OLE may consume the release event. Reconcile only egui's pointer,
    /// never synthesize desktop input or a second native drag.
    pub(crate) fn reconcile(&mut self, input: &mut egui::RawInput) {
        if let Some(own) = &self.own_drop {
            let same = |path: &Path| {
                shell_path(path).is_ok_and(|path| {
                    path.to_string_lossy().to_lowercase() == own.to_string_lossy().to_lowercase()
                })
            };
            input.dropped_files.retain(|file| !same(file.path()));
            input
                .hovered_files
                .retain(|file| !file.path.as_deref().is_some_and(&same));
        }
        if let Some(pos) = self.released.take() {
            input.events.insert(
                0,
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            );
        }
    }
}

fn primary_held() -> bool {
    // SAFETY: fixed Win32 key constants. Check both to support swapped buttons;
    // the actual initiating button is independently required by egui.
    unsafe {
        GetAsyncKeyState(VK_LBUTTON.0.into()) < 0 || GetAsyncKeyState(VK_RBUTTON.0.into()) < 0
    }
}

fn shell_path(path: &Path) -> Result<PathBuf> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        anyhow::bail!("not a local drive path")
    };
    let (Prefix::VerbatimDisk(letter) | Prefix::Disk(letter)) = prefix.kind() else {
        anyhow::bail!("not a local drive path");
    };
    ensure!(
        parts.next() == Some(Component::RootDir),
        "not an absolute drive path"
    );
    let mut output = PathBuf::from(format!("{}:\\", char::from(letter)));
    for part in parts {
        let Component::Normal(name) = part else {
            anyhow::bail!("invalid drag path")
        };
        output.push(name);
    }
    Ok(output)
}

struct Ole;
impl Ole {
    fn initialize() -> Result<Self> {
        // SAFETY: called on the GUI STA (or a test's own thread).
        unsafe {
            OleInitialize(None)?;
        }
        Ok(Self)
    }
}
impl Drop for Ole {
    fn drop(&mut self) {
        // SAFETY: same thread, paired with successful OleInitialize.
        unsafe { OleUninitialize() }
    }
}

fn file_data(path: &Path) -> Result<IDataObject> {
    let path = shell_path(path)?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the string is NUL terminated and alive for the call; COM is initialized.
    let item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)? };
    // SAFETY: this GUID names the documented data object handler.
    let data: IDataObject = unsafe { item.BindToHandler(None, &BHID_DataObject)? };
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..Default::default()
    };
    // SAFETY: format points to a live descriptor. No transfer is started.
    unsafe {
        data.QueryGetData(&format).ok()?;
    }
    // Don't relinquish the staged path while Explorer may still copy it.
    match data.cast::<IDataObjectAsyncCapability>() {
        Ok(mode) => unsafe {
            mode.SetAsyncMode(false)?;
            ensure!(
                !mode.GetAsyncMode()?.as_bool(),
                "Windows did not disable asynchronous file transfer"
            );
        },
        Err(error) if error.code() == E_NOINTERFACE => {}
        Err(error) => return Err(error.into()),
    }
    Ok(data)
}

fn drag_copy(path: &Path) -> Result<bool> {
    let _ole = Ole::initialize()?;
    let data = file_data(path).context("could not create a Windows file drag object")?;
    if !primary_held() {
        return Ok(false);
    }
    // SAFETY: the GUI owns the input gesture and COM lives on this same STA.
    // A null source lets the operating system supply the standard drop source.
    let effect = unsafe {
        let _ = ReleaseCapture();
        SHDoDragDrop(None, &data, None::<&IDropSource>, DROPEFFECT_COPY)?
    };
    ensure!(
        effect == DROPEFFECT_COPY || effect == DROPEFFECT_NONE,
        "Windows returned an unsupported drop effect"
    );
    Ok(effect == DROPEFFECT_COPY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_drag_uses_dos_paths_and_rejects_remote_paths() {
        assert_eq!(
            shell_path(Path::new(r"\\?\C:\Temp\문서.txt")).unwrap(),
            Path::new(r"C:\Temp\문서.txt")
        );
        assert!(shell_path(Path::new(r"\\server\share\file.txt")).is_err());
    }

    #[test]
    fn shell_drag_staged_file_offers_hdrop_without_async_transfer() {
        let _ole = Ole::initialize().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rpool-drag-fixture.txt");
        std::fs::write(&path, b"verified file").unwrap();
        let data = file_data(&path.canonicalize().unwrap()).unwrap();
        if let Ok(mode) = data.cast::<IDataObjectAsyncCapability>() {
            assert!(!unsafe { mode.GetAsyncMode().unwrap() }.as_bool());
        }
    }
}

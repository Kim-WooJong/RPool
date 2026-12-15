//! Read-only widgets. Logical keys are never parsed from displayed text.
use super::verified::{Preview, PAGE};
use super::Snapshot;
use crate::gui::i18n::tr;
use eframe::egui;
use std::collections::BTreeMap;
use std::fmt::Write;

/// Bound widget creation independently of receipt size.
const ROWS: usize = 48;

/// No filesystem action, export, link activation or shell command exists here.
pub(super) enum Action {
    /// No new request.
    Stay,
    /// Navigate only within the verified logical catalog.
    Enter(String),
    /// Exact file key and zero-based page, resolved again by the reader.
    Open(String, u64),
    /// Drop the file view, retaining directory position.
    Back,
}

/// Only immediate children are materialized. None denotes a folder, including
/// implicit parents and explicit empty folders; Some(0) is an empty file.
#[derive(Default)]
pub(super) struct Directory {
    /// Exact path with no leading or trailing separator; empty for root.
    path: String,
    /// Stable lexical ordering by raw component, not by escaped spelling.
    rows: Vec<(String, Option<u64>)>,
    /// Current zero-based listing page.
    page: u64,
}

impl Directory {
    /// Do not flatten or remap a single-file selection into the local FS.
    pub(super) fn new(snap: &Snapshot, path: String) -> Self {
        let prefix = if path.is_empty() { String::new() } else { format!("{path}/") };
        let mut children = BTreeMap::new();
        let files = snap.files.iter().map(|(key, file)| (key, Some(file.size)));
        let folders = snap.folders.keys().map(|key| (key, None));
        for (key, size) in files.chain(folders) {
            if let Some(rest) = key.strip_prefix(&prefix) {
                let (name, size) = match rest.split_once('/') {
                    Some((parent, _)) => (parent, None),
                    None => (rest, size),
                };
                children.insert(name, size);
            }
        }
        let rows = children.into_iter().map(|(name, size)| (name.to_owned(), size)).collect();
        Self { path, rows, page: 0 }
    }

    /// Navigate using only the selected row, not an editable pathname.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, ascii: bool) -> Action {
        let mut action = Action::Stay;
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(!self.path.is_empty(), egui::Button::new(tr("Up"))).clicked() {
                let parent = self.path.rsplit_once('/').map_or("", |(parent, _)| parent);
                action = Action::Enter(parent.to_owned());
            }
            self.page = pager(ui, self.page, self.rows.len().div_ceil(ROWS).max(1) as u64);
        });
        egui::ScrollArea::both().id_salt(("directory", &self.path, self.page)).show(ui, |ui| {
            literal(ui, format!("/{}", escaped(&self.path, ascii, false)));
            ui.separator();
            if self.rows.is_empty() {
                ui.label(tr("Empty folder"));
            }
            for (name, size) in self.rows.iter().skip(self.page as usize * ROWS).take(ROWS) {
                ui.horizontal(|ui| {
                    let button = if size.is_some() { tr("Open file") } else { tr("Folder") };
                    if ui.button(button).clicked() {
                        let key = if self.path.is_empty() {
                            name.clone()
                        } else {
                            format!("{}/{name}", self.path)
                        };
                        action = if size.is_some() { Action::Open(key, 0) } else { Action::Enter(key) };
                    }
                    if let Some(n) = size {
                        ui.monospace(format!("{n} B"));
                    }
                    literal(ui, escaped(name, ascii, false));
                });
            }
        });
        action
    }
}

/// Page numbers are one-based in the UI and zero-based in the reader. A page
/// also fits exactly in egui's f64 numeric control even for a u64 file size.
fn pager(ui: &mut egui::Ui, current: u64, pages: u64) -> u64 {
    let mut number = current + 1;
    if ui.add_enabled(number > 1, egui::Button::new(tr("Previous"))).clicked() {
        number -= 1;
    }
    ui.add(egui::DragValue::new(&mut number).range(1..=pages));
    ui.label(format!("/ {pages}"));
    if ui.add_enabled(number < pages, egui::Button::new(tr("Next"))).clicked() {
        number += 1;
    }
    number.clamp(1, pages) - 1
}

/// No selectable text fields, auto-links, markup, or file-type decoders.
fn literal(ui: &mut egui::Ui, value: String) {
    ui.add(egui::Label::new(egui::RichText::new(value).monospace()).selectable(false));
}

/// Distinguish literal escapes from hidden controls and bidi overrides.
fn escaped(value: &str, ascii: bool, multiline: bool) -> String {
    let mut out = String::new();
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' | '\t' if multiline => out.push(c),
            '\r' => out.push_str("\\r"),
            '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' => out.extend(c.escape_unicode()),
            _ if c.is_control() || (ascii && !c.is_ascii()) => out.extend(c.escape_unicode()),
            _ => out.push(c),
        }
    }
    out
}

/// Numeric byte offsets and exact hex bytes. No interpretation of binary data.
fn dump(bytes: &[u8], start: u64) -> String {
    let mut out = String::new();
    for (row, chunk) in bytes.chunks(16).enumerate() {
        let _ = write!(out, "{:016x}  ", start + row as u64 * 16);
        for byte in chunk {
            let _ = write!(out, " {byte:02x}");
        }
        out.push('\n');
    }
    out
}

/// UTF-8 pages include a whole character crossing the right edge, and skip
/// that same character at the next left edge. Hex pages always use raw offsets.
pub(super) fn file(ui: &mut egui::Ui, file: &mut Preview, hex: &mut bool, ascii: bool) -> Action {
    let mut action = Action::Stay;
    ui.horizontal_wrapped(|ui| {
        if ui.button(tr("Back to folder")).clicked() {
            action = Action::Back;
        }
        let page = pager(ui, file.page(), file.size.div_ceil(PAGE).max(1));
        if !file.seek(page) {
            action = Action::Open(file.path.clone(), page);
        }
        ui.checkbox(hex, tr("Hex"));
        ui.monospace(format!("{} B", file.size));
    });
    if !matches!(action, Action::Stay) {
        return action;
    }
    egui::ScrollArea::both().id_salt(("file", &file.path, file.page(), *hex)).show(ui, |ui| {
        literal(ui, format!("/{}", escaped(&file.path, ascii, false)));
        ui.separator();
        if file.size == 0 {
            ui.label(tr("Empty file"));
            return;
        }
        if !*hex {
            if let Ok(text) = std::str::from_utf8(file.data(true)) {
                ui.label(tr("UTF-8 (escaped)"));
                literal(ui, escaped(text, ascii, true));
                return;
            }
            ui.label(tr("Not UTF-8 on this page. Showing hex."));
        }
        literal(ui, dump(file.data(false), file.page() * PAGE));
    });
    Action::Stay
}

#[cfg(test)]
mod tests;

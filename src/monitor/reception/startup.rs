//! The initial pull may fail before any mount exists. Use the same private
//! per-run control directory as the other GUI status files, never net-status.
use super::Issue;
use crate::monitor::model::control_key;
use serde::{Deserialize, Serialize};
use std::path::Path;

const FILE: &str = "metadata-start-failure.json";

#[derive(Serialize, Deserialize)]
struct Notice {
    key: String,
    issue: Issue,
}

pub(crate) fn report(args: &crate::cli::MountArgs, issue: Issue) {
    let (Some(status), Some(stop)) = (&args.status_file, &args.stop_file) else {
        return;
    };
    if status.file_name() != Some(std::ffi::OsStr::new("capacity.json"))
        || status.with_file_name("stop") != *stop
    {
        return;
    }
    // Best effort only. Never replace another run's file or mask the pull error.
    if let Ok(file) = std::fs::File::create_new(status.with_file_name(FILE)) {
        let _ = serde_json::to_writer(
            file,
            &Notice {
                key: control_key(stop),
                issue,
            },
        );
    }
}

pub(crate) fn read(dir: &Path) -> Option<Issue> {
    use std::io::Read;
    let file = std::fs::File::open(dir.join(FILE)).ok()?;
    let notice: Notice = serde_json::from_reader(file.take(1024)).ok()?;
    (notice.key == control_key(&dir.join("stop"))).then_some(notice.issue)
}

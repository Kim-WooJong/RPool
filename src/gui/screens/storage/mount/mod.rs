//! The Drive page: mount status and primary actions, connection settings, a
//! capacity verdict, then tabs for options, imports and maintenance.
//! Pool-change and recovery steps live in Storage › Account changes
//! (`transitions`).
mod args;
mod backups_card;
mod cache_recovery;
mod capacity_panel;
mod conflicts;
mod drive_section;
mod form;
mod identity_summary;
mod import;
mod layout_notice;
mod login;
mod log;
mod maintenance;
mod options;
mod pending_queue_card;
mod session;
#[cfg(test)]
pub(crate) mod session_tests;
pub(crate) mod sessions;
mod sessions_strip;
mod status_bar;
#[cfg(test)]
mod tests;
pub(crate) mod transitions;
mod view;

use args::build_args;
pub(crate) use form::MountForm;
pub(crate) use login::start_login_mounts;
#[allow(unused_imports)] // For the Monitoring page.
pub(crate) use sessions::{mounted_sessions, MountedSession};
pub(crate) use view::show;

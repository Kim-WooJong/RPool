//! Evidence that the confirmed folder still exists as the same namespace
//! entry, without coupling it to incidental saves or background publication.
use super::Namespace;
use crate::mount::folders;
use crate::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) enum FolderEvidence {
    Root,
    Record { path: String, heads: Vec<String> },
    Files(Vec<(String, String)>),
}

fn descendant(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with('/'))
}

impl FolderEvidence {
    pub(crate) fn observe(state: &Namespace, folder: &str) -> Result<Self> {
        if folder.is_empty() {
            return Ok(Self::Root);
        }
        super::valid_path(folder)?;
        // An explicit record below an implicit parent proves the parent's
        // continuity too, unless one of them was removed and recreated.
        for path in std::iter::once(folder).chain(
            state
                .directories
                .iter()
                .map(String::as_str)
                .filter(|path| descendant(path, folder)),
        ) {
            if state.directories.contains(path) {
                let heads = folders::heads(&state.folder_records, path);
                if heads.iter().any(|id| state.folder_records[id].present) {
                    return Ok(Self::Record {
                        path: path.into(),
                        heads,
                    });
                }
            }
        }
        let visible = state.visible_file_paths()?;
        let files: Vec<_> = state
            .projected()?
            .iter()
            .filter(|(path, _)| {
                descendant(path, folder)
                    && visible.contains(*path)
                    && !state
                        .pending
                        .iter()
                        .any(|i| i.path == **path && i.spool.is_none())
            })
            .take(32)
            .map(|(path, revision)| (path.clone(), revision.event_id.clone()))
            .collect();
        anyhow::ensure!(
            !files.is_empty(),
            "the drive folder is not yet established; wait for it to sync and drop again"
        );
        Ok(Self::Files(files))
    }

    pub(crate) fn matches(
        &self,
        state: &Namespace,
        folder: &str,
        visible: &BTreeSet<String>,
    ) -> Result<bool> {
        if folder.is_empty() {
            return Ok(matches!(self, Self::Root));
        }
        Ok(match self {
            Self::Root => false,
            Self::Record { path, heads } => {
                (path == folder || descendant(path, folder))
                    && state.directories.contains(folder)
                    && state.directories.contains(path)
                    && heads.iter().any(|id| {
                        state
                            .folder_records
                            .get(id)
                            .is_some_and(|record| record.present)
                    })
                    && *heads == folders::heads(&state.folder_records, path)
            }
            Self::Files(anchors) => {
                let files = state.projected()?;
                anchors.len() <= 32
                    && anchors.iter().any(|(path, id)| {
                        descendant(path, folder)
                            && visible.contains(path)
                            && files.get(path).is_some_and(|file| &file.event_id == id)
                            && !state
                                .pending
                                .iter()
                                .any(|i| &i.path == path && i.spool.is_none())
                    })
            }
        })
    }
}

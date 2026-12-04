//! Local metadata only: saving a set does not change the drive or pin data.
use crate::mount::namespace::valid_path;
use crate::prelude::*;

pub(crate) const MAX_MEMBERS: usize = 128;
const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub(crate) pool: String,
    pub(crate) workspace: String,
    pub(crate) generation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    pub(crate) path: String,
    pub(crate) revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Set {
    version: u32,
    pub(crate) name: String,
    pub(crate) folder: String,
    pub(crate) binding: Binding,
    pub(crate) members: Vec<Member>,
}

pub(crate) fn hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn in_folder(path: &str, folder: &str) -> bool {
    folder.is_empty()
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub(crate) fn validate_selection(folder: &str, members: &[Member]) -> Result<()> {
    if !folder.is_empty() {
        valid_path(folder)?;
    }
    anyhow::ensure!(
        (1..=MAX_MEMBERS).contains(&members.len()),
        "select between 1 and {MAX_MEMBERS} files"
    );
    let mut seen = BTreeSet::new();
    for member in members {
        valid_path(&member.path)?;
        anyhow::ensure!(
            in_folder(&member.path, folder),
            "selected file is outside the checkpoint folder"
        );
        anyhow::ensure!(hex(&member.revision), "invalid exact revision ID");
        anyhow::ensure!(
            seen.insert(member.path.to_lowercase()),
            "select only one revision per file"
        );
    }
    Ok(())
}

impl Set {
    pub(crate) fn new(
        name: &str,
        folder: String,
        binding: Binding,
        mut members: Vec<Member>,
    ) -> Result<Self> {
        members.sort_by(|a, b| a.path.cmp(&b.path));
        let set = Self {
            version: 1,
            name: name.trim().into(),
            folder,
            binding,
            members,
        };
        set.validate()?;
        Ok(set)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        anyhow::ensure!(self.version == 1, "unsupported folder checkpoint version");
        anyhow::ensure!(
            !self.name.is_empty()
                && self.name.trim() == self.name
                && self.name.chars().count() <= 80
                && self.name.chars().all(|c| !c.is_control()),
            "enter a checkpoint name of 1–80 characters"
        );
        crate::pool::validate_pool_name(&self.binding.pool)?;
        anyhow::ensure!(
            !self.binding.workspace.is_empty()
                && self.binding.workspace.len() <= 128
                && hex(&self.binding.generation),
            "invalid checkpoint drive binding"
        );
        validate_selection(&self.folder, &self.members)
    }

    fn key(&self) -> Result<String> {
        let key = (&self.binding, &self.folder, self.name.to_lowercase());
        Ok(blake3::hash(&serde_json::to_vec(&key)?)
            .to_hex()
            .to_string())
    }
}

fn root() -> Result<PathBuf> {
    Ok(crate::config::app_config_dir()?.join("folder-checkpoints"))
}

pub(crate) fn save(set: &Set) -> Result<()> {
    save_in(&root()?, set)
}

fn save_in(root: &Path, set: &Set) -> Result<()> {
    set.validate()?;
    fs::create_dir_all(root)?;
    let dir = super::export_local::LocalRoot::open(root)?;
    let name = format!("{}.json", set.key()?);
    let data = serde_json::to_vec(set)?;
    anyhow::ensure!(
        data.len() as u64 <= MAX_BYTES,
        "folder checkpoint is too large"
    );
    dir.install_new(&name, |file| Ok(file.write_all(&data)?))
}

pub(crate) fn list(pool: &str, folder: &str) -> Result<Vec<Set>> {
    list_in(&root()?, pool, folder)
}

fn list_in(root: &Path, pool: &str, folder: &str) -> Result<Vec<Set>> {
    if !root.try_exists()? {
        return Ok(Vec::new());
    }
    let dir = super::export_local::LocalRoot::open(root)?;
    let mut sets = Vec::new();
    for entry in fs::read_dir(dir.path())? {
        let path = entry?.path();
        let Some(key) = path.file_stem().and_then(|key| key.to_str()) else {
            continue;
        };
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") || !hex(key) {
            continue;
        }
        let mut data = Vec::new();
        super::local_input::open_regular(&path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut data)?;
        anyhow::ensure!(
            data.len() as u64 <= MAX_BYTES,
            "folder checkpoint is too large"
        );
        let set: Set =
            serde_json::from_slice(&data).context("cannot read a saved folder checkpoint")?;
        set.validate()?;
        anyhow::ensure!(
            key == set.key()?,
            "saved checkpoint identity does not match its name"
        );
        if set.binding.pool == pool && set.folder == folder {
            sets.push(set);
        }
    }
    sets.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(sets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_checkpoint_store_roundtrips_without_replacing_names() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("sets");
        let original = Set::new(
            "작업 전",
            "Project".into(),
            Binding {
                pool: "Main".into(),
                workspace: "device".into(),
                generation: "1".repeat(64),
            },
            vec![Member {
                path: "Project/notes.txt".into(),
                revision: "a".repeat(64),
            }],
        )
        .unwrap();
        save_in(&root, &original).unwrap();
        let mut other = original.clone();
        other.members[0].revision = "f".repeat(64);
        assert!(save_in(&root, &other).is_err());
        assert_eq!(list_in(&root, "Main", "Project").unwrap(), [original]);
        other.members.push(Member {
            path: "Project/NOTES.TXT".into(),
            revision: "f".repeat(64),
        });
        assert!(other.validate().is_err());
        other.members.pop();
        other.members[0].path = "Projects/notes.txt".into();
        assert!(other.validate().is_err());
    }
}

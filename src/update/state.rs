//! Installation-scoped consent and bounded handoff. Nothing here is imported
//! with a portable RPool profile. Only the signed proof authorizes new bytes.
use super::disk::{self, Install};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use tempfile::NamedTempFile;

pub(crate) const NEXT: &str = "next.bin";
pub(crate) const PREVIOUS: &str = "previous.bin";
const STATE: &str = "state.json";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mode {
    #[default]
    Off,
    Notify,
    Automatic,
}

/// Locally trusted before-image plus independently signed candidate.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pending {
    pub(crate) from: String,
    pub(crate) before_hash: String,
    pub(crate) proof: String,
}

/// Intent committed before the single executable rename. Enables reconciliation
/// after loss of the launcher even between a successful rename and spawn.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Trial {
    pub(crate) pending: Pending,
    pub(crate) verified_at: u64,
}

/// Last engine switched by this launcher. Never a source of download authority.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Installed {
    pub(crate) tag: String,
    pub(crate) hash: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    pub(crate) schema: u8,
    pub(crate) binding: String,
    pub(crate) mode: Mode,
    pub(crate) serial: u64,
    pub(crate) last_check: u64,
    pub(crate) highest: Option<String>,
    pub(crate) installed: Option<Installed>,
    pub(crate) pending: Option<Pending>,
    pub(crate) trial: Option<Trial>,
    pub(crate) rolled_back: bool,
}

impl State {
    pub(crate) fn fresh(install: &Install) -> Self {
        Self { schema: 1, binding: install.binding.clone(), mode: Mode::Off,
            serial: 0, last_check: 0, highest: None, installed: None, pending: None, trial: None, rolled_back: false }
    }

    pub(crate) fn load(install: &Install) -> Result<Self> {
        install.ensure_area(false)?;
        let Some(file) = disk::file(&install.area.join(STATE))? else { return Ok(Self::fresh(install)); };
        let mut bytes = Vec::new();
        file.take(16385).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 16384, "oversize updater record");
        let record: Self = serde_json::from_slice(&bytes)?;
        ensure!(record.schema == 1 && record.binding == install.binding && serde_json::to_vec(&record)? == bytes,
            "unrecognized or moved updater state");
        ensure!(record.trial.is_none() || record.pending.is_none(), "ambiguous engine update");
        Ok(record)
    }

    pub(crate) fn save(&mut self, install: &Install) -> Result<()> {
        install.ensure_area(false)?;
        ensure!(self.binding == install.binding, "installation changed");
        self.serial = self.serial.checked_add(1).ok_or_else(|| anyhow::anyhow!("update counter exhausted"))?;
        let bytes = serde_json::to_vec(self)?;
        ensure!(bytes.len() <= 16384, "oversize updater record");
        let mut tmp = NamedTempFile::new_in(&install.area)?;
        tmp.write_all(&bytes)?;
        disk::commit(tmp, &install.area.join(STATE))
    }
}

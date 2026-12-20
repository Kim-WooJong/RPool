//! Sender-side ledger: which named receivers durably showed the current
//! operation. Local publication by the sender's own publisher is reported
//! separately and is never mistaken for receiver evidence. Receipts arrive
//! only as explicit values; nothing here fetches, publishes or schedules.
use super::inventory::Inventory;
use super::receipt::Receipt;
use super::MAX_HISTORY;
use crate::mount::metadata_limits::RECORD_BYTES_MAX;
use crate::mount::namespace::{durable_json, Namespace};
use crate::prelude::*;

const FILE: &str = "move-bundle-lab-ledger.json";
const LEDGER_BYTES_MAX: u64 = 2 * RECORD_BYTES_MAX as u64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recorded {
    receipt: String,
    generation: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    version: u32,
    /// Earlier operations of this sender, oldest first, bounded.
    history: Vec<String>,
    current: Inventory,
    /// Receiver device -> its accepted receipt for `current`.
    receipts: BTreeMap<String, Recorded>,
}

pub(super) struct Ledger {
    path: PathBuf,
    id: String,
    book: Book,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReceiptRefusal {
    Bounds,
    Corrupt,
    /// Claims file-body validation, which no receiver performs.
    Overclaim,
    /// Another pool, another sender, or a device that is not named.
    Foreign,
    /// Unknown operation or an expectation that does not match.
    Wrong,
    /// An earlier operation, or an older receipt of the same receiver.
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Accepted {
    Recorded,
    Unchanged,
    Refused(ReceiptRefusal),
}

/// The sender's own state of the move; never evidence about any receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Local {
    /// The sender workspace does not hold every member (wrong or lost state).
    NotInSenderState,
    /// Saved locally; this many members are not yet acknowledged by the
    /// sender's own publisher.
    Unpublished { files: usize, folders: usize },
    /// Every member is in the sender's published sets.
    Published,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Remote {
    NotSeen,
    /// A receipt says this generation of that PC's reloaded namespace
    /// showed the move. Metadata only; unauthenticated.
    Durable {
        generation: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Status {
    pub(super) local: Local,
    pub(super) receivers: BTreeMap<String, Remote>,
}

impl Ledger {
    /// Makes `inventory` the current operation (durably). An earlier one
    /// becomes history, so its receipts are recognized as stale; an operation
    /// from history can never become current again.
    pub(super) fn start(dir: &Path, inventory: &Inventory) -> Result<Self> {
        inventory.validate()?;
        let id = inventory.id()?;
        let path = dir.join(FILE);
        let book = match Self::read(&path)? {
            None => Book {
                version: 1,
                history: Vec::new(),
                current: inventory.clone(),
                receipts: BTreeMap::new(),
            },
            Some(book) => {
                let current = book.current.id()?;
                if current == id {
                    book
                } else {
                    anyhow::ensure!(
                        book.current.sender_device == inventory.sender_device
                            && book.current.scope == inventory.scope,
                        "the lab ledger belongs to another sender or pool"
                    );
                    anyhow::ensure!(
                        !book.history.contains(&id),
                        "an earlier operation cannot become current again"
                    );
                    let mut history = book.history;
                    history.push(current);
                    if history.len() > MAX_HISTORY {
                        history.remove(0);
                    }
                    Book {
                        version: 1,
                        history,
                        current: inventory.clone(),
                        receipts: BTreeMap::new(),
                    }
                }
            }
        };
        durable_json(&path, &book)?;
        Ok(Self { path, id, book })
    }

    pub(super) fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(FILE);
        let book = Self::read(&path)?.context("no lab ledger")?;
        let id = book.current.id()?;
        Ok(Self { path, id, book })
    }

    fn read(path: &Path) -> Result<Option<Book>> {
        let length = match fs::metadata(path) {
            Ok(meta) => meta.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        anyhow::ensure!(length <= LEDGER_BYTES_MAX, "lab ledger too large");
        let book: Book = serde_json::from_slice(&fs::read(path)?)?;
        anyhow::ensure!(
            book.version == 1 && book.history.len() <= MAX_HISTORY,
            "unsupported lab ledger"
        );
        book.current.validate()?;
        anyhow::ensure!(
            book.receipts
                .keys()
                .all(|r| book.current.receivers.binary_search(r).is_ok()),
            "lab ledger holds a receipt of an unnamed receiver"
        );
        Ok(Some(book))
    }

    /// Classifies one untrusted receipt; records it durably only if it is a
    /// new, matching receipt of a named receiver for the current operation.
    pub(super) fn accept(&mut self, bytes: &[u8]) -> Result<Accepted> {
        use ReceiptRefusal::*;
        if bytes.len() > RECORD_BYTES_MAX {
            return Ok(Accepted::Refused(Bounds));
        }
        let Ok((receipt_id, receipt)) = Receipt::parse(bytes) else {
            return Ok(Accepted::Refused(Corrupt));
        };
        if receipt.file_bodies_verified {
            return Ok(Accepted::Refused(Overclaim));
        }
        let current = &self.book.current;
        if receipt.scope != current.scope || receipt.sender_device != current.sender_device {
            return Ok(Accepted::Refused(Foreign));
        }
        if receipt.inventory != self.id {
            let stale = self.book.history.contains(&receipt.inventory);
            return Ok(Accepted::Refused(if stale { Stale } else { Wrong }));
        }
        if current
            .receivers
            .binary_search(&receipt.receiver_device)
            .is_err()
        {
            return Ok(Accepted::Refused(Foreign));
        }
        if receipt.expectation != current.expectation(&self.id)? {
            return Ok(Accepted::Refused(Wrong));
        }
        if let Some(known) = self.book.receipts.get(&receipt.receiver_device) {
            if known.receipt == receipt_id {
                return Ok(Accepted::Unchanged);
            }
            if receipt.receiver_generation <= known.generation {
                return Ok(Accepted::Refused(Stale));
            }
        }
        self.book.receipts.insert(
            receipt.receiver_device.clone(),
            Recorded {
                receipt: receipt_id,
                generation: receipt.receiver_generation,
            },
        );
        durable_json(&self.path, &self.book)?;
        Ok(Accepted::Recorded)
    }

    /// Local publication of `sender` (its own workspace) plus, per named
    /// receiver, whether a durable receipt was accepted.
    pub(super) fn status(&self, sender: &Namespace) -> Status {
        let inventory = &self.book.current;
        let holds = sender.device == inventory.sender_device
            && inventory.files.iter().all(|f| {
                sender.events.contains_key(&f.departure) && sender.events.contains_key(&f.arrival)
            })
            && inventory
                .folders
                .iter()
                .all(|m| sender.folder_records.contains_key(&m.id));
        let local = if !holds {
            Local::NotInSenderState
        } else {
            let files = inventory
                .files
                .iter()
                .flat_map(|f| [&f.departure, &f.arrival])
                .filter(|id| !sender.published.contains(*id))
                .count();
            let folders = inventory
                .folders
                .iter()
                .filter(|m| !sender.folders_published.contains(&m.id))
                .count();
            if files + folders == 0 {
                Local::Published
            } else {
                Local::Unpublished { files, folders }
            }
        };
        let receivers = inventory
            .receivers
            .iter()
            .map(|device| {
                let remote = match self.book.receipts.get(device) {
                    Some(known) => Remote::Durable {
                        generation: known.generation,
                    },
                    None => Remote::NotSeen,
                };
                (device.clone(), remote)
            })
            .collect();
        Status { local, receivers }
    }
}

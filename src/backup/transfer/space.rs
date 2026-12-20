//! Shared local free-space policy for restic operations.
//!
//! Every check measures the filesystem behind an already pinned
//! [`LocalRoot`] handle (`fstatfs` on macOS, `fstatvfs` on Linux), never a
//! path: it cannot be redirected by a swapped folder and costs one or two
//! syscalls, so progress loops may call it without walking any tree.
//!
//! A passing check is headroom observed at that moment, not a reservation.
//! Other writers can still consume space, so every write keeps its own error
//! handling. Faults carry byte counts only, never paths or OS error text.
//! Platforms without a pinned measurement report [`Fault::Unknown`].

use super::Tree;
use crate::drive_history::export_local::LocalRoot;
use std::fmt;

/// One mebibyte.
const MIB: u64 = 1 << 20;
/// Smallest safety margin.
const MARGIN_MIN: u64 = 64 * MIB;
/// Largest safety margin.
const MARGIN_MAX: u64 = 1 << 30;
/// Free space one journal update needs.
const JOURNAL: u64 = MIB;
/// Smallest per-entry allocation allowance, even on filesystems with smaller blocks.
const UNIT_MIN: u64 = 4096;
/// Smallest plausible filesystem block size.
const BLOCK_MIN: u64 = 512;
/// Largest plausible filesystem block size; larger reports are treated as corrupt.
const BLOCK_MAX: u64 = 64 * MIB;

/// Why a local space check did not pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    /// Measured free space is below the requirement.
    Short {
        /// Bytes needed, including per-entry allowances and the safety margin.
        required: u64,
        /// Bytes available to an unprivileged writer when measured.
        available: u64,
    },
    /// Free space could not be measured, or the requirement does not fit in `u64`.
    Unknown,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Short {
                required,
                available,
            } => write!(
                f,
                "local disk space too low: {required} bytes required, {available} bytes available"
            ),
            Self::Unknown => f.write_str("local disk free space is unknown"),
        }
    }
}

impl std::error::Error for Fault {}

/// Safety margin for a logical payload: 5% rounded up, within 64 MiB..=1 GiB.
pub(crate) fn margin(bytes: u64) -> u64 {
    (bytes / 20 + u64::from(bytes % 20 != 0)).clamp(MARGIN_MIN, MARGIN_MAX)
}

/// Overflow-checked addition; an unrepresentable requirement is unknown.
fn add(a: u64, b: u64) -> Result<u64, Fault> {
    a.checked_add(b).ok_or(Fault::Unknown)
}

/// Overflow-checked multiplication; an unrepresentable requirement is unknown.
fn mul(a: u64, b: u64) -> Result<u64, Fault> {
    a.checked_mul(b).ok_or(Fault::Unknown)
}

/// Pass only when the measured space covers the requirement.
fn fits(required: u64, available: u64) -> Result<(), Fault> {
    if available < required {
        return Err(Fault::Short {
            required,
            available,
        });
    }
    Ok(())
}

/// Logical bytes and entries still to be written locally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Demand {
    /// Logical bytes still to write.
    bytes: u64,
    /// Files and directories still to create.
    entries: u64,
    /// Largest single file that recovery stages at once.
    largest: u64,
    /// Original logical payload; fixes the margin while work progresses.
    original: u64,
}

impl Demand {
    /// Repository growth for an incremental backup: the larger of restic's
    /// added and packed sizes, with no separately counted entries. Without a
    /// file list, the whole growth counts as one staged object.
    pub(crate) fn incremental(added: u64, packed: u64) -> Self {
        let bytes = added.max(packed);
        Self {
            bytes,
            entries: 0,
            largest: bytes,
            original: bytes,
        }
    }

    /// Entries as `Some(file size)` or `None` for a directory.
    pub(crate) fn from_sizes(sizes: impl IntoIterator<Item = Option<u64>>) -> Result<Self, Fault> {
        let (mut bytes, mut entries, mut largest) = (0_u64, 0_u64, 0_u64);
        for size in sizes {
            entries = add(entries, 1)?;
            if let Some(size) = size {
                bytes = add(bytes, size)?;
                largest = largest.max(size);
            }
        }
        Ok(Self {
            bytes,
            entries,
            largest,
            original: bytes,
        })
    }

    /// Everything a full inventory writes, directories included.
    pub(crate) fn tree(tree: &Tree) -> Result<Self, Fault> {
        Self::from_sizes(
            tree.values()
                .map(|entry| entry.as_ref().map(|(size, _)| *size)),
        )
    }

    /// Bytes this demand needs on a filesystem with this allocation unit.
    fn needs(&self, unit: u64) -> Result<u64, Fault> {
        add(
            add(self.bytes, mul(self.entries, unit)?)?,
            margin(self.original),
        )
    }

    /// Bytes recovery needs to stage the largest single file.
    fn staging(&self, unit: u64) -> Result<u64, Fault> {
        add(add(self.largest, unit)?, margin(self.largest))
    }

    /// The pinned root has room for this demand.
    pub(crate) fn check(&self, root: &LocalRoot) -> Result<(), Fault> {
        let space = Space::read(root)?;
        fits(self.needs(space.unit)?, space.available)
    }

    /// Recovery writes into `root` and stages the largest file in `scratch`.
    /// Both are combined unless the volumes are known to be independent.
    pub(crate) fn check_recovery(
        &self,
        root: &LocalRoot,
        scratch: &LocalRoot,
    ) -> Result<(), Fault> {
        let (destination, staging) = Volume::pair(root, scratch)?;
        recover(self, destination, staging)
    }
}

/// Room for one journal update.
pub(crate) fn journal(root: &LocalRoot) -> Result<(), Fault> {
    fits(JOURNAL, Space::read(root)?.available)
}

/// Remaining work during a transfer. The margin stays that of the original
/// payload, so the requirement does not shrink toward zero near the end.
pub(crate) fn progress(
    root: &LocalRoot,
    remaining_bytes: u64,
    remaining_entries: u64,
    original_bytes: u64,
) -> Result<(), Fault> {
    Demand {
        bytes: remaining_bytes,
        entries: remaining_entries,
        largest: 0,
        original: original_bytes,
    }
    .check(root)
}

/// Combine restore and staging when space may be shared; otherwise check each.
fn recover(demand: &Demand, root: Volume, scratch: Volume) -> Result<(), Fault> {
    let restore = demand.needs(root.space.unit)?;
    let staging = demand.staging(scratch.space.unit)?;
    if root.shares(&scratch) {
        fits(
            add(restore, staging)?,
            root.space.available.min(scratch.space.available),
        )
    } else {
        fits(restore, root.space.available)?;
        fits(staging, scratch.space.available)
    }
}

/// Free space of one filesystem, measured from a pinned handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
struct Space {
    /// Bytes available to an unprivileged writer.
    available: u64,
    /// Per-entry allowance: one allocation block, at least [`UNIT_MIN`].
    unit: u64,
}

impl Space {
    /// Validate raw counters; inconsistent or overflowing reports are unknown.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    fn from_counters(available_blocks: u64, total_blocks: u64, block: u64) -> Result<Self, Fault> {
        if !(BLOCK_MIN..=BLOCK_MAX).contains(&block) || available_blocks > total_blocks {
            return Err(Fault::Unknown);
        }
        Ok(Self {
            available: mul(available_blocks, block)?,
            unit: block.max(UNIT_MIN),
        })
    }

    /// `f_bavail * f_bsize` from `fstatfs` on the pinned directory.
    #[cfg(target_os = "macos")]
    fn read(root: &LocalRoot) -> Result<Self, Fault> {
        let stat = statfs(root)?;
        Self::from_counters(
            widen(stat.f_bavail),
            widen(stat.f_blocks),
            widen(stat.f_bsize),
        )
    }

    /// `f_bavail * f_frsize` from `fstatvfs` on the pinned directory.
    #[cfg(target_os = "linux")]
    fn read(root: &LocalRoot) -> Result<Self, Fault> {
        use std::os::fd::AsRawFd;
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: the pinned fd stays open for the call; stat is storage for this exact struct.
        if unsafe { libc::fstatvfs(root.directory().as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(Fault::Unknown);
        }
        // SAFETY: a successful fstatvfs initialized stat.
        let stat = unsafe { stat.assume_init() };
        Self::from_counters(
            widen(stat.f_bavail),
            widen(stat.f_blocks),
            widen(stat.f_frsize),
        )
    }

    /// No pinned measurement here; never guess.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn read(_: &LocalRoot) -> Result<Self, Fault> {
        Err(Fault::Unknown)
    }
}

/// Free space plus what is needed to decide whether two roots share it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
struct Volume {
    /// Measured free space.
    space: Space,
    /// Device number of the pinned directory.
    device: u64,
    /// Space may be shared with the other member of this pair across devices.
    pooled: bool,
}

/// Subvolumes and memory filesystems can share capacity across devices of
/// the same kind. A tmpfs scratch area cannot hold an unrelated disk's tree.
#[cfg(any(test, target_os = "linux"))]
fn common_linux_pool(a: u32, b: u32) -> bool {
    a == b && matches!(a, 0x9123_683E | 0x0102_1994)
}

impl Volume {
    /// Independent only when both are distinct, unpooled devices.
    fn shares(&self, other: &Self) -> bool {
        self.pooled || other.pooled || self.device == other.device
    }

    /// Determine sharing for the pair, not from either root in isolation.
    /// The Darwin installer independently enforces same-volume staging.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn pair(root: &LocalRoot, scratch: &LocalRoot) -> Result<(Self, Self), Fault> {
        #[cfg(target_os = "macos")]
        let pooled = true;
        #[cfg(target_os = "linux")]
        let pooled = common_linux_pool(statfs(root)?.f_type as u32, statfs(scratch)?.f_type as u32);
        let read = |dir: &LocalRoot| -> Result<Self, Fault> {
            Ok(Self {
                space: Space::read(dir)?,
                device: device(dir)?,
                pooled,
            })
        };
        Ok((read(root)?, read(scratch)?))
    }

    /// No pinned measurement here; never guess.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn pair(_: &LocalRoot, _: &LocalRoot) -> Result<(Self, Self), Fault> {
        Err(Fault::Unknown)
    }
}

#[cfg(test)]
#[test]
fn linux_scratch_only_shares_a_pool_with_a_compatible_destination() {
    let (ext4, btrfs, tmpfs) = (0xEF53, 0x9123_683E, 0x0102_1994);
    assert!(!common_linux_pool(ext4, tmpfs));
    assert!(!common_linux_pool(tmpfs, btrfs));
    assert!(!common_linux_pool(btrfs, ext4));
    assert!(common_linux_pool(btrfs, btrfs));
    assert!(common_linux_pool(tmpfs, tmpfs));
}

/// `fstatfs` on the pinned directory, without any path lookup.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn statfs(root: &LocalRoot) -> Result<libc::statfs, Fault> {
    use std::os::fd::AsRawFd;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the pinned fd stays open for the call; stat is storage for this exact struct.
    if unsafe { libc::fstatfs(root.directory().as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(Fault::Unknown);
    }
    // SAFETY: a successful fstatfs initialized stat.
    Ok(unsafe { stat.assume_init() })
}

/// Device number of the pinned directory.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn device(root: &LocalRoot) -> Result<u64, Fault> {
    crate::drive_history::export_local::identity(root.directory())
        .map(|(device, _)| device)
        .map_err(|_| Fault::Unknown)
}

/// Lossless widening of platform counter types, whose width varies by target.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn widen<T: Into<u64>>(value: T) -> u64 {
    value.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(available: u64, unit: u64, device: u64, pooled: bool) -> Volume {
        Volume {
            space: Space { available, unit },
            device,
            pooled,
        }
    }

    #[test]
    fn margin_rounds_up_and_clamps() {
        assert_eq!(margin(0), MARGIN_MIN);
        assert_eq!(margin(20 * MARGIN_MIN), MARGIN_MIN);
        assert_eq!(margin(20 * MARGIN_MIN + 1), MARGIN_MIN + 1);
        assert_eq!(margin(20 * MARGIN_MAX), MARGIN_MAX);
        assert_eq!(margin(20 * MARGIN_MAX + 1), MARGIN_MAX);
        assert_eq!(margin(u64::MAX), MARGIN_MAX);
    }

    #[test]
    fn sizes_count_files_directories_and_largest() {
        let demand = Demand::from_sizes([None, Some(0), Some(10), Some(7)]).unwrap();
        assert_eq!(
            demand,
            Demand {
                bytes: 17,
                entries: 4,
                largest: 10,
                original: 17
            }
        );
        assert_eq!(
            Demand::from_sizes([Some(u64::MAX), Some(1)]),
            Err(Fault::Unknown)
        );
    }

    #[test]
    fn tree_includes_directories() {
        let mut tree = Tree::new();
        tree.insert("data".into(), None);
        tree.insert("data/00".into(), None);
        tree.insert("config".into(), Some((155, "a".into())));
        tree.insert("data/00/pack".into(), Some((4096, "b".into())));
        let demand = Demand::tree(&tree).unwrap();
        assert_eq!(
            (demand.bytes, demand.entries, demand.largest),
            (4251, 4, 4096)
        );
    }

    #[test]
    fn incremental_takes_larger_size_without_entries() {
        let demand = Demand::incremental(10, 30);
        assert_eq!((demand.bytes, demand.entries, demand.original), (30, 0, 30));
        assert_eq!(Demand::incremental(30, 10), demand);
    }

    #[test]
    fn requirement_adds_entry_allowance_and_original_margin() {
        let demand = Demand {
            bytes: 100,
            entries: 3,
            largest: 0,
            original: 40 * MARGIN_MAX,
        };
        assert_eq!(demand.needs(4096), Ok(100 + 3 * 4096 + MARGIN_MAX));
        let huge = Demand {
            entries: u64::MAX,
            ..demand
        };
        assert_eq!(huge.needs(4096), Err(Fault::Unknown));
        let full = Demand {
            bytes: u64::MAX,
            entries: 0,
            ..demand
        };
        assert_eq!(full.needs(4096), Err(Fault::Unknown));
    }

    #[test]
    fn fits_is_inclusive_and_reports_counts() {
        assert_eq!(fits(10, 10), Ok(()));
        assert_eq!(
            fits(11, 10),
            Err(Fault::Short {
                required: 11,
                available: 10
            })
        );
    }

    #[test]
    fn counters_are_validated() {
        assert_eq!(
            Space::from_counters(10, 100, 4096),
            Ok(Space {
                available: 40960,
                unit: 4096
            })
        );
        assert_eq!(Space::from_counters(10, 100, 512).unwrap().unit, UNIT_MIN);
        assert_eq!(Space::from_counters(1, 1, 65536).unwrap().unit, 65536);
        assert_eq!(Space::from_counters(0, 0, 4096).unwrap().available, 0);
        for (available, total, block) in [
            (10, 100, 0),
            (10, 100, 256),
            (10, 100, BLOCK_MAX + 1),
            (101, 100, 4096),
            (u64::MAX, u64::MAX, 4096),
        ] {
            assert_eq!(
                Space::from_counters(available, total, block),
                Err(Fault::Unknown)
            );
        }
    }

    #[test]
    fn shared_space_combines_restore_and_staging() {
        let demand = Demand::from_sizes([Some(MIB), None]).unwrap();
        let restore = MIB + 2 * 4096 + MARGIN_MIN;
        let staging = MIB + 4096 + MARGIN_MIN;
        let total = restore + staging;
        for (root, scratch) in [
            (
                volume(total, 4096, 1, false),
                volume(total + 1, 4096, 1, false),
            ),
            (volume(total, 4096, 1, true), volume(total, 4096, 2, false)),
            (volume(total, 4096, 1, false), volume(total, 4096, 2, true)),
        ] {
            assert_eq!(recover(&demand, root, scratch), Ok(()));
            let tight = Volume {
                space: Space {
                    available: total - 1,
                    unit: 4096,
                },
                ..scratch
            };
            assert_eq!(
                recover(&demand, root, tight),
                Err(Fault::Short {
                    required: total,
                    available: total - 1
                })
            );
        }
    }

    #[test]
    fn independent_volumes_are_checked_separately() {
        let demand = Demand::from_sizes([Some(MIB), None]).unwrap();
        let restore = MIB + 2 * 4096 + MARGIN_MIN;
        let staging = MIB + 4096 + MARGIN_MIN;
        let (root, scratch) = (
            volume(restore, 4096, 1, false),
            volume(staging, 4096, 2, false),
        );
        assert_eq!(recover(&demand, root, scratch), Ok(()));
        let low = volume(staging - 1, 4096, 2, false);
        assert_eq!(
            recover(&demand, root, low),
            Err(Fault::Short {
                required: staging,
                available: staging - 1
            })
        );
        let low = volume(restore - 1, 4096, 1, false);
        assert_eq!(
            recover(&demand, low, scratch),
            Err(Fault::Short {
                required: restore,
                available: restore - 1
            })
        );
    }

    #[test]
    fn display_has_counts_but_no_paths() {
        let short = Fault::Short {
            required: 12,
            available: 3,
        }
        .to_string();
        assert!(short.contains("12 bytes required") && short.contains("3 bytes available"));
        let unknown = Fault::Unknown.to_string();
        for text in [short, unknown] {
            assert!(!text.contains('/') && !text.contains('\\'));
        }
        let error: &dyn std::error::Error = &Fault::Unknown;
        assert!(error.source().is_none());
    }
}

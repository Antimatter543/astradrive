//! The names a mount shows things under: numbered where several are called
//! the same, as it recorded them.

use std::collections::BTreeMap;
use std::path::PathBuf;

use astradrive_domain::local_name::{assign_names, local_name};
use astradrive_domain::{AccountId, Drive, DriveItem, DriveItemId, DriveKind, ItemKind, Settings};

use crate::ports::{DriveIndex, PortError};
use crate::streaming::SHARED_DRIVES_NAMES;

type Names = BTreeMap<DriveItemId, String>;

pub(super) fn in_folder(
    index: &dyn DriveIndex,
    account: &AccountId,
    folder: &DriveItemId,
    children: &[DriveItem],
) -> Result<Names, PortError> {
    let shown = children.iter().filter(|i| {
        matches!(
            i.kind,
            ItemKind::Folder | ItemKind::File { .. } | ItemKind::GoogleDoc { .. }
        )
    });
    let recorded = index.local_names(account, folder)?;
    Ok(assign_names(
        shown.map(|i| (&i.id, local_name(&i.name, &i.kind))),
        |id| recorded.get(id).cloned(),
    ))
}

pub(super) fn of_shared_drives(
    index: &dyn DriveIndex,
    account: &AccountId,
    drives: &[Drive],
) -> Result<Names, PortError> {
    let shared = drives.iter().filter_map(|d| match &d.kind {
        DriveKind::Shared { name } => Some((&d.root, local_name(name, &ItemKind::Folder))),
        DriveKind::MyDrive => None,
    });
    let recorded = index.local_names(account, &DriveItemId::new(SHARED_DRIVES_NAMES))?;
    Ok(assign_names(shared, |id| recorded.get(id).cloned()))
}

/// Where an item is inside the account's folder; `None` if it is not (any
/// more), as far as the index knows.
pub(super) fn path_of(
    index: &dyn DriveIndex,
    account: &AccountId,
    settings: &Settings,
    id: &DriveItemId,
) -> Result<Option<PathBuf>, PortError> {
    let drives = index.drives(account)?;
    let (mut at, mut parts) = (id.clone(), Vec::new());
    // Bounded, in case of a loop.
    for _ in 0..256 {
        if let Some(drive) = drives.iter().find(|d| d.root == at) {
            match drive.kind {
                DriveKind::MyDrive => parts.push(settings.my_drive_folder.clone()),
                DriveKind::Shared { .. } => {
                    parts.extend(of_shared_drives(index, account, &drives)?.remove(&at));
                    parts.push(settings.shared_drives_folder.clone());
                }
            }
            return Ok(Some(parts.iter().rev().collect()));
        }
        let parent = index
            .item(account, &at)?
            .and_then(|i| i.parents.first().cloned());
        let Some(parent) = parent else {
            return Ok(None);
        };
        let children = index.children(account, &parent)?;
        let Some(name) = in_folder(index, account, &parent, &children)?.remove(&at) else {
            return Ok(None);
        };
        parts.push(name);
        at = parent;
    }
    Ok(None)
}

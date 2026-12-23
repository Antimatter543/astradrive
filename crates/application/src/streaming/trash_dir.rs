//! The desktop trash inside a streamed Drive.
//!
//! File managers do not delete: they move to the trash, which on a mount
//! other than home is `<mount>/.Trash-<uid>/` with `files/` (the items) and
//! `info/` (a `.trashinfo` description of each). Here that folder exists only
//! on this computer, and moving something into `files/` moves it to the Drive
//! trash, so "move to trash" behaves as in Drive. Restoring from the desktop
//! trash restores from the Drive trash. Emptying the desktop trash only
//! forgets the entries: Drive deletes trashed items for good after 30 days,
//! never AstraDrive.

use std::time::SystemTime;

use astradrive_domain::local_name::drive_name;
use astradrive_domain::{DriveItem, DriveItemId};

use super::{Content, Entry, LocalDir, Node, NodeId, ROOT, StreamError, StreamingDrive};
use crate::AppError;
use crate::ports::{Authenticator, CredentialStore, DriveService, LocalChange, StagedTarget};

/// `.Trash-<uid>` (or `.Trash`), as the freedesktop.org trash specification names it.
pub(super) fn is_trash_name(name: &str) -> bool {
    name == ".Trash"
        || name
            .strip_prefix(".Trash-")
            .is_some_and(|uid| !uid.is_empty() && uid.chars().all(|c| c.is_ascii_digit()))
}

impl<A, C, D> StreamingDrive<'_, A, C, D>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
{
    pub(super) fn local_dir(&self, node: NodeId) -> Option<LocalDir> {
        match self.state.table().content(node) {
            Some(Content::Local(kind)) => Some(kind),
            _ => None,
        }
    }

    /// Forgets what is no longer in the trash, if `dir` lists what is: Drive
    /// refused to trash it, or it was restored elsewhere.
    pub(super) fn forget_restored(&self, dir: NodeId) {
        if self.local_dir(dir) != Some(LocalDir::TrashFiles) {
            return;
        }
        let trashed: Vec<(String, DriveItemId)> = {
            let table = self.state.table();
            let children = table.local_children.get(&dir).into_iter().flatten();
            children
                .filter_map(|(name, node)| match table.content(*node)? {
                    Content::Trashed { id, .. } => Some((name.clone(), id)),
                    _ => None,
                })
                .collect()
        };
        for (name, id) in trashed {
            let parent = self
                .drive
                .known_item(&id)
                .and_then(|i| i.parents.first().cloned());
            if parent.is_some_and(|parent| self.drive.is_there(&parent).unwrap_or(false)) {
                self.remove_local(dir, &name);
                let info = format!("{name}.trashinfo");
                for children in self.state.table().local_children.values_mut() {
                    children.retain(|(name, _)| *name != info);
                }
            }
        }
    }

    /// The trash folder and its two subfolders; `None` for other names.
    pub(super) fn mkdir_local(
        &self,
        dir: NodeId,
        name: &str,
    ) -> Option<Result<Entry, StreamError>> {
        let kind = match (dir, self.local_dir(dir)) {
            (ROOT, None) if is_trash_name(name) => LocalDir::Trash,
            (_, Some(LocalDir::Trash)) if name == "files" => LocalDir::TrashFiles,
            (_, Some(LocalDir::Trash)) if name == "info" => LocalDir::TrashInfo,
            (_, Some(LocalDir::TrashFiles)) => LocalDir::Placeholder,
            (_, Some(_)) => return Some(Err(StreamError::NotPermitted)),
            _ => return None,
        };
        Some(Ok(self.add_local(dir, name, Content::Local(kind))))
    }

    /// A `.trashinfo` description, held in memory, or an empty placeholder
    /// in `files/`: trash-rs (COSMIC Files) creates one before renaming the
    /// trashed item over it, so that two deletions never collide.
    pub(super) fn create_local(
        &self,
        dir: NodeId,
        name: &str,
    ) -> Option<Result<Entry, StreamError>> {
        match self.local_dir(dir)? {
            LocalDir::TrashInfo | LocalDir::TrashFiles => Some(Ok(self.add_local(
                dir,
                name,
                Content::TrashInfo(Vec::new()),
            ))),
            _ => Some(Err(StreamError::NotPermitted)),
        }
    }

    /// Writes into a `.trashinfo`; `None` if the node is not one.
    pub(super) fn write_local(&self, node: NodeId, offset: u64, data: &[u8]) -> Option<u32> {
        let mut table = self.state.table();
        let Some(Content::TrashInfo(bytes)) = table.nodes.get_mut(&node).map(|n| &mut n.content)
        else {
            return None;
        };
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        if bytes.len() < start + data.len() {
            bytes.resize(start + data.len(), 0);
        }
        bytes[start..start + data.len()].copy_from_slice(data);
        Some(u32::try_from(data.len()).unwrap_or(u32::MAX))
    }

    /// Resizes a `.trashinfo` (`u64::MAX`: leave as is); `false` if the
    /// node is not one.
    pub(super) fn resize_local(&self, node: NodeId, len: u64) -> bool {
        let mut table = self.state.table();
        match table.nodes.get_mut(&node).map(|n| &mut n.content) {
            Some(Content::TrashInfo(bytes)) => {
                if len != u64::MAX {
                    bytes.resize(usize::try_from(len).unwrap_or(usize::MAX), 0);
                }
                true
            }
            _ => false,
        }
    }

    /// Removes an entry of the desktop trash (emptying it, or a deleted
    /// description). Never deletes anything in Drive.
    pub(super) fn remove_local(&self, dir: NodeId, name: &str) -> bool {
        let mut table = self.state.table();
        let Some(children) = table.local_children.get_mut(&dir) else {
            return false;
        };
        let before = children.len();
        let mut removed = Vec::new();
        children.retain(|(child, id)| {
            let keep = child != name;
            if !keep {
                removed.push(*id);
            }
            keep
        });
        let found = children.len() != before;
        // Whatever was inside goes too.
        while let Some(id) = removed.pop() {
            if let Some(inner) = table.local_children.remove(&id) {
                removed.extend(inner.into_iter().map(|(_, id)| id));
            }
            table.nodes.remove(&id);
        }
        found
    }

    /// Moving something into the desktop trash's `files/`: to the Drive trash.
    pub(super) async fn move_to_trash(
        &self,
        dir: NodeId,
        name: &str,
        trash_files: NodeId,
        new_name: &str,
    ) -> Result<(), StreamError> {
        let source = self.lookup(dir, name).await?.ok_or(StreamError::NotFound)?;
        let node = source.attr.id;
        let content = self.state.table().content(node);
        let content = content.ok_or(StreamError::NotFound)?;
        let trashed = match content {
            Content::File { id, .. } | Content::Shortcut { id, .. } => {
                Content::Trashed { id, dir: false }
            }
            Content::Folder(id) => Content::Trashed { id, dir: true },
            Content::Staged(key) => {
                let file = self.staged_file(&key).ok_or(StreamError::NotFound)?;
                let changed = self
                    .state
                    .table()
                    .staged
                    .get(&key)
                    .is_some_and(super::Staging::dirty);
                match file.target {
                    // An editor's temporary file, never uploaded.
                    _ if file.stays_here() => {
                        self.drop_staged(&key)?;
                        self.state.table().invalidate(dir);
                        return Ok(());
                    }
                    StagedTarget::Existing { id, .. } if !changed => {
                        self.drop_staged(&key)?;
                        Content::Trashed { id, dir: false }
                    }
                    _ => {
                        self.record(&key, true, |file| file.trashed = true)?;
                        Content::Staged(key)
                    }
                }
            }
            _ => return Err(StreamError::NotPermitted),
        };
        if let Content::Trashed { id, .. } = &trashed {
            self.trash_item(id, &self.folder_of(dir)?).await?;
        }
        let mut table = self.state.table();
        table.unplace(node);
        table.unlist_child(dir, node);
        // Same node: the kernel keeps the moved file's inode under its new name.
        put_local(&mut table, trash_files, new_name, node, trashed);
        Ok(())
    }

    /// Moving something out of the desktop trash: restored from the Drive
    /// trash, then moved if it goes elsewhere than where it was.
    pub(super) async fn restore_from_trash(
        &self,
        dir: NodeId,
        name: &str,
        new_dir: NodeId,
        new_name: &str,
    ) -> Result<(), StreamError> {
        self.forget_restored(dir);
        let entry = {
            let table = self.state.table();
            table
                .local_children
                .get(&dir)
                .and_then(|c| c.iter().find(|(n, _)| n == name).map(|(_, id)| *id))
                .and_then(|node| Some((node, table.content(node)?)))
        };
        let new_parent = self.folder_of(new_dir)?;
        let (node, id) = match entry {
            Some((node, Content::Trashed { id, .. })) => (node, id),
            Some((node, Content::Staged(key))) => {
                // Not even uploaded yet.
                let restored = self.record(&key, true, |file| {
                    file.trashed = false;
                    if let StagedTarget::New { parent, .. } = &mut file.target {
                        *parent = new_parent.clone();
                        new_name.clone_into(&mut file.name);
                    }
                })?;
                let file = restored.ok_or(StreamError::NotFound)?;
                let child = match &file.target {
                    StagedTarget::New { .. } => format!("staged:{key}"),
                    StagedTarget::Existing { id, .. } => {
                        if let Some(item) = self.drive.known_item(id) {
                            self.put_back(&item, &new_parent, new_name).await?;
                        }
                        id.to_string()
                    }
                };
                let mut table = self.state.table();
                if let Some(children) = table.local_children.get_mut(&dir) {
                    children.retain(|(n, _)| n != name);
                }
                table.place(node, new_dir, child);
                table.invalidate(new_dir);
                return Ok(());
            }
            _ => return Err(StreamError::NotPermitted),
        };
        let item = match self.drive.restore(&id).map_err(AppError::Storage)? {
            Some(item) => item,
            // Trashed before there was an index.
            None => {
                let token = self.tokens.access_token(self.account).await?;
                let restored = self
                    .drive
                    .change_now(&token, &id, None, LocalChange::Restore)
                    .await;
                let restored = restored.map_err(AppError::Drive)?;
                restored.ok_or(StreamError::NotFound)?
            }
        };
        let item = self.put_back(&item, &new_parent, new_name).await?;
        let mut table = self.state.table();
        if let Some(children) = table.local_children.get_mut(&dir) {
            children.retain(|(n, _)| n != name);
        }
        // Same node again, now the restored item.
        if let Some(content) = super::content_of(&item) {
            table.nodes.insert(
                node,
                Node {
                    content,
                    modified: item.modified,
                },
            );
        }
        table.place(node, new_dir, id.to_string());
        table.invalidate(new_dir);
        // What changed in a folder in the trash was not noticed.
        table.invalidate(node);
        Ok(())
    }

    /// Moves and renames a restored item, if it goes elsewhere than where it was.
    async fn put_back(
        &self,
        item: &DriveItem,
        parent: &DriveItemId,
        name: &str,
    ) -> Result<DriveItem, StreamError> {
        // Not cut or changed there because it cannot be shown in full here.
        let same = super::local_name(&item.name, &item.kind) == name;
        let from = item.parents.first();
        if from == Some(parent) && same {
            return Ok(item.clone());
        }
        let change = LocalChange::Move {
            to: (from != Some(parent)).then(|| parent.clone()),
            name: (!same).then(|| drive_name(name, &item.kind)),
        };
        let moved = self.change(&item.id, from, change).await?;
        moved.ok_or(StreamError::NotFound)
    }

    /// Renames an entry within the desktop trash, replacing any of that name.
    pub(super) fn rename_local(
        &self,
        dir: NodeId,
        name: &str,
        new_dir: NodeId,
        new_name: &str,
    ) -> Result<(), StreamError> {
        let mut table = self.state.table();
        let children = table
            .local_children
            .get_mut(&dir)
            .ok_or(StreamError::NotFound)?;
        let index = children
            .iter()
            .position(|(n, _)| n == name)
            .ok_or(StreamError::NotFound)?;
        let (_, id) = children.remove(index);
        let target = table.local_children.entry(new_dir).or_default();
        target.retain(|(n, _)| n != new_name);
        target.push((new_name.to_owned(), id));
        Ok(())
    }

    fn add_local(&self, dir: NodeId, name: &str, content: Content) -> Entry {
        let mut table = self.state.table();
        let id = table.next;
        table.next += 1;
        put_local(&mut table, dir, name, id, content);
        let attr = table.attr(id).expect("just added");
        Entry {
            name: name.to_owned(),
            attr,
        }
    }
}

/// Puts node `id` with `content` in a local folder, replacing any entry of that name.
fn put_local(table: &mut super::Table, dir: NodeId, name: &str, id: NodeId, content: Content) {
    table.nodes.insert(
        id,
        Node {
            content,
            modified: SystemTime::now(),
        },
    );
    let children = table.local_children.entry(dir).or_default();
    children.retain(|(child, _)| child != name);
    children.push((name.to_owned(), id));
}

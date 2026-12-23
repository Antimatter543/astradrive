//! Writing through the streaming tree.
//!
//! Rules (for uploading, see `upload.rs`):
//! - Written content goes to the staging area first and stays there until it
//!   is in Drive, also after a restart.
//! - Opening, writing, closing and saving through a temporary file never wait
//!   for Drive, so files whose content is on this computer can be edited
//!   offline.
//! - Opening a file for writing copies it to the staging area, but the copy
//!   counts as a change (uploaded, also after a restart) only from the first
//!   write: until then it may be incomplete, and it is dropped on close.
//! - Folders and names change here first, and later in Drive: see `queue.rs`.
//! - Deleting trashes (or, for others' items, removes from My Drive).
//! - Editors' temporary files are never uploaded; renaming one over a file
//!   uploads its content as a new version of that file, which keeps its
//!   history and sharing.

use std::time::SystemTime;

use astradrive_domain::local_name::drive_name;
use astradrive_domain::{DriveItem, DriveItemId, ItemKind};
use md5::{Digest, Md5};

use super::{
    Content, Entry, Node, NodeAttr, NodeId, NodeKind, Staging, StreamError, StreamingDrive, Table,
    hex, is_md5, version_of,
};
use crate::AppError;
use crate::ports::{
    Authenticator, CredentialStore, DriveService, LocalChange, PortError, StagedFile, StagedTarget,
};

impl<A, C, D> StreamingDrive<'_, A, C, D>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
{
    /// Picks up files staged before a restart, so they are shown and uploaded.
    pub fn recover(&self) -> Result<usize, AppError> {
        self.staging.remove_leftovers().map_err(AppError::Storage)?;
        let mut files = self.staging.list().map_err(AppError::Storage)?;
        files.sort_by_key(|file| file.modified);
        let mut staged = Vec::with_capacity(files.len());
        for file in files {
            let len = self.staging.len(&file.key).map_err(AppError::Storage)?;
            staged.push(Staging {
                // Not known to be in Drive: upload.
                generation: 1,
                saved: true,
                ..Staging::new(file, len)
            });
        }
        let count = staged.len();
        // While open, by the crash: what is in Drive is to go as well.
        let mut trashed = Vec::new();
        let mut table = self.state.table();
        for mut staging in staged {
            let key = staging.file.key.clone();
            if let StagedTarget::Existing { id, .. } = &staging.file.target {
                if staging.file.complete {
                    let older = table.staged_by_drive.insert(id.clone(), key.clone());
                    // The crash came while one was saved over the other.
                    if let Some(older) = older.and_then(|key| table.staged.get_mut(&key)) {
                        older.interrupted = true;
                    }
                } else {
                    staging.interrupted = true;
                    if staging.file.trashed {
                        trashed.push(id.clone());
                    }
                }
            }
            table.staged.insert(key, staging);
        }
        table.invalidate_all();
        drop(table);
        for id in trashed {
            self.discard(&id)?;
        }
        Ok(count)
    }

    /// A program is opening `node` for writing: its staged content stays
    /// until the matching [`release`](Self::release).
    pub fn hold(&self, node: NodeId) {
        *self.state.table().writers.entry(node).or_default() += 1;
    }

    /// A program closed a file it had open for writing. Once none has, what
    /// was written is complete; a staged copy without changes is dropped, so
    /// the file shows what is in Drive again.
    pub fn release(&self, node: NodeId) -> Result<(), StreamError> {
        let (key, dirty) = {
            let mut table = self.state.table();
            match table.writers.get_mut(&node) {
                Some(n) if *n > 1 => {
                    *n -= 1;
                    return Ok(());
                }
                _ => table.writers.remove(&node),
            };
            let Some(Content::Staged(key)) = table.content(node) else {
                return Ok(());
            };
            if table.is_open(&key) {
                return Ok(());
            }
            let Some(staging) = table.staged.get(&key) else {
                return Ok(());
            };
            let (dirty, trashed) = (staging.dirty(), staging.file.trashed);
            if dirty {
                (key, true)
            } else if trashed {
                // Uploaded and trashed while it was open.
                let generation = staging.generation;
                let StagedTarget::Existing { id, base_version } = staging.file.target.clone()
                else {
                    return Ok(());
                };
                drop(table);
                self.finish_trashing(&key, generation, &id, base_version)?;
                return Ok(());
            } else {
                show_uploaded(&mut table, &key);
                (key, false)
            }
        };
        if dirty {
            // Saving the details waits for the content to be on disk. That
            // takes long for a large file, so it is done before holding up
            // other files' details.
            self.staging.sync(&key).map_err(AppError::Storage)?;
            self.record(&key, true, |file| file.complete = true)?;
        } else {
            self.staging.remove(&key).map_err(AppError::Storage)?;
        }
        Ok(())
    }

    /// Makes what was written to a file so far survive a power cut.
    pub fn sync(&self, node: NodeId) -> Result<(), StreamError> {
        match self.staged_key(node) {
            Ok(key) => Ok(self.staging.sync(&key).map_err(AppError::Storage)?),
            Err(_) => Ok(()),
        }
    }

    pub async fn create(&self, dir: NodeId, name: &str) -> Result<Entry, StreamError> {
        if let Some(result) = self.create_local(dir, name) {
            return result;
        }
        let parent = self.folder_of(dir)?;
        let file = StagedFile {
            key: self.new_key(),
            name: name.to_owned(),
            target: StagedTarget::New { parent, id: None },
            modified: SystemTime::now(),
            dated: None,
            sent: None,
            complete: false,
            trashed: false,
        };
        self.staging.create(&file).map_err(AppError::Storage)?;
        let mut table = self.state.table();
        let id = table.node_for(dir, format!("staged:{}", file.key));
        table.nodes.insert(
            id,
            Node {
                content: Content::Staged(file.key.clone()),
                modified: file.modified,
            },
        );
        table.staged.insert(
            file.key.clone(),
            Staging {
                // Even an empty new file is uploaded.
                generation: 1,
                saved: true,
                ..Staging::new(file, 0)
            },
        );
        table.list_child(dir, name, id);
        let attr = table.attr(id).expect("just added");
        Ok(Entry {
            name: name.to_owned(),
            attr,
        })
    }

    /// Prepares a file for writing: its content moves to the staging area
    /// (none of it if `truncate`).
    pub async fn open_write(&self, node: NodeId, truncate: bool) -> Result<(), StreamError> {
        if self.resize_local(node, if truncate { 0 } else { u64::MAX }) {
            return Ok(());
        }
        let content = self
            .state
            .table()
            .content(node)
            .ok_or(StreamError::NotFound)?;
        match content {
            Content::Staged(key) => {
                if truncate {
                    self.resize(&key, 0)?;
                }
                Ok(())
            }
            Content::File {
                editable: false, ..
            } => Err(StreamError::NotPermitted),
            Content::File {
                id, size, version, ..
            } => {
                let key = self.new_key();
                self.staging.prepare(&key).map_err(AppError::Storage)?;
                let len = if truncate { 0 } else { size };
                let mut copied = self.copy_to_staging(&key, &id, &version, len).await;
                if matches!(&copied, Err(AppError::Drive(e)) if !e.is_unreachable()) {
                    // Damaged on disk, or changed in Drive while read: from
                    // Drive this time.
                    copied = self.copy_to_staging(&key, &id, &version, len).await;
                }
                if let Err(e) = copied {
                    let _ = self.staging.remove(&key);
                    return Err(e.into());
                }
                let name = self.name_in_drive(node, &id);
                let opened = {
                    let mut table = self.state.table();
                    let modified = table.nodes.get(&node).map(|n| n.modified);
                    // Opened by another program too, while this copied it.
                    let other = table.staged_by_drive.get(&id).cloned();
                    if other.is_none() {
                        table.staged_by_drive.insert(id.clone(), key.clone());
                        let file = StagedFile {
                            key: key.clone(),
                            name,
                            target: StagedTarget::Existing {
                                id,
                                base_version: version,
                            },
                            modified: SystemTime::now(),
                            dated: modified,
                            sent: None,
                            complete: true,
                            trashed: false,
                        };
                        table.staged.insert(key.clone(), Staging::new(file, len));
                    }
                    let opened = other.unwrap_or_else(|| key.clone());
                    if let Some(node) = table.nodes.get_mut(&node) {
                        node.content = Content::Staged(opened.clone());
                    }
                    opened
                };
                if opened != key {
                    self.staging.remove(&key).map_err(AppError::Storage)?;
                }
                if truncate {
                    self.resize(&opened, 0)?;
                }
                Ok(())
            }
            Content::Shortcut { .. } => Err(StreamError::NotPermitted),
            _ => Err(StreamError::IsDir),
        }
    }

    /// Copies the first `len` bytes of a Drive file to the staging area, in
    /// large pieces, through the block cache.
    async fn copy_to_staging(
        &self,
        key: &str,
        id: &DriveItemId,
        version: &str,
        len: u64,
    ) -> Result<(), AppError> {
        let ahead = self.state.config.readahead_blocks.max(1);
        let piece = self.state.config.block_size * ahead;
        let mut offset = 0;
        let mut hash = Md5::new();
        while offset < len {
            let end = (offset + piece).min(len);
            let data = self
                .read_range(id, version, len, offset, end, ahead)
                .await?;
            self.staging
                .write_at(key, offset, &data)
                .map_err(AppError::Storage)?;
            hash.update(&data);
            offset = end;
        }
        // What is edited is what gets uploaded: it must be one version, whole.
        if len > 0 && is_md5(version) && hex(hash) != version {
            self.cache.forget(id, version);
            return Err(AppError::Drive(PortError::new(
                "the copy on this computer is not what is in Drive",
            )));
        }
        Ok(())
    }

    /// The name in Drive of the file `id` shown as `node`, without asking
    /// Drive: from the index, or else the one it is shown under, which only
    /// differs for names not possible here and same-name siblings.
    fn name_in_drive(&self, node: NodeId, id: &DriveItemId) -> String {
        let known = self.drive.known_item(id).map(|item| item.name);
        known
            .or_else(|| self.state.table().shown.get(&node).cloned())
            .unwrap_or_else(|| id.to_string())
    }

    /// Counts a change about to be made to staged content, and saves that it
    /// is one, not complete until closed. At worst, what is in Drive is
    /// uploaded once more. `false` if it is not staged any more.
    fn begin_change(&self, key: &str) -> Result<bool, AppError> {
        let saved = {
            let mut table = self.state.table();
            let Some(staging) = table.staged.get_mut(key) else {
                return Ok(false);
            };
            staging.touch();
            staging.saved && !staging.file.complete
        };
        if !saved && let Err(e) = self.record(key, true, |file| file.complete = false) {
            // Refused, as on a full disk: nothing will change.
            if let Some(staging) = self.state.table().staged.get_mut(key)
                && staging.generation == staging.uploaded + 1
            {
                staging.generation -= 1;
            }
            return Err(e);
        }
        Ok(true)
    }

    /// Writes into a file opened with [`open_write`](Self::open_write).
    pub fn write(&self, node: NodeId, offset: u64, data: &[u8]) -> Result<u32, StreamError> {
        if let Some(written) = self.write_local(node, offset, data) {
            return Ok(written);
        }
        let key = self.staged_key(node)?;
        self.begin_change(&key)?;
        self.staging
            .write_at(&key, offset, data)
            .map_err(AppError::Storage)?;
        if let Some(staging) = self.state.table().staged.get_mut(&key) {
            staging.len = staging.len.max(offset + data.len() as u64);
        }
        Ok(u32::try_from(data.len()).unwrap_or(u32::MAX))
    }

    pub async fn set_len(&self, node: NodeId, len: u64) -> Result<(), StreamError> {
        if self.resize_local(node, len) {
            return Ok(());
        }
        // Not necessarily open: an upload may end, and take it out of the
        // staging area, in between.
        loop {
            if self.staged_key(node).is_err() {
                self.open_write(node, len == 0).await?;
            }
            let key = self.staged_key(node)?;
            if self.resize(&key, len)? {
                return Ok(());
            }
        }
    }

    /// Gives a file written here the date a program wants for it. Files
    /// already in Drive keep theirs.
    pub fn set_modified(&self, node: NodeId, date: SystemTime) -> Result<(), StreamError> {
        let Ok(key) = self.staged_key(node) else {
            return Ok(());
        };
        {
            let mut table = self.state.table();
            let open = table.is_open(&key);
            match table.staged.get_mut(&key) {
                Some(staging) if staging.generation > 0 => {
                    // It may just be uploading, with its date until now.
                    staging.generation += 1;
                    staging.file.dated = Some(date);
                }
                _ => return Ok(()),
            }
            if open {
                // Closing it saves that.
                return Ok(());
            }
        }
        self.record(&key, true, |_| {})?;
        Ok(())
    }

    fn resize(&self, key: &str, len: u64) -> Result<bool, StreamError> {
        if !self.begin_change(key)? {
            return Ok(false);
        }
        self.staging.set_len(key, len).map_err(AppError::Storage)?;
        if let Some(staging) = self.state.table().staged.get_mut(key) {
            staging.len = len;
        }
        Ok(true)
    }

    /// Uploads an edit of an existing file at once, as closing it does soon
    /// after through `ready_uploads`.
    #[cfg(test)]
    pub async fn flush(&self, node: NodeId) -> Result<Option<super::UploadOutcome>, StreamError> {
        let Ok(key) = self.staged_key(node) else {
            return Ok(None);
        };
        let edit =
            self.state.table().staged.get(&key).is_some_and(|s| {
                s.dirty() && matches!(s.file.target, StagedTarget::Existing { .. })
            });
        if !edit {
            return Ok(None);
        }
        Ok(Some(self.upload(&key).await?))
    }

    pub async fn mkdir(&self, dir: NodeId, name: &str) -> Result<Entry, StreamError> {
        if let Some(result) = self.mkdir_local(dir, name) {
            return result;
        }
        let parent = self.folder_of(dir)?;
        let id = self.new_id().await?;
        let create = LocalChange::CreateFolder {
            parent: parent.clone(),
            name: name.to_owned(),
        };
        let item = self.change(&id, Some(&parent), create).await?;
        let item = item.ok_or(StreamError::NotFound)?;
        let mut table = self.state.table();
        let id = table.node_for(dir, item.id.to_string());
        table.nodes.insert(
            id,
            Node {
                content: Content::Folder(item.id),
                modified: item.modified,
            },
        );
        table.list_child(dir, name, id);
        let attr = table.attr(id).expect("just added");
        Ok(Entry {
            name: name.to_owned(),
            attr,
        })
    }

    pub async fn unlink(&self, dir: NodeId, name: &str) -> Result<(), StreamError> {
        // Emptying the desktop trash only forgets its entries.
        if self.local_dir(dir).is_some() {
            return if self.remove_local(dir, name) {
                Ok(())
            } else {
                Err(StreamError::NotFound)
            };
        }
        let entry = self.lookup(dir, name).await?.ok_or(StreamError::NotFound)?;
        self.trash_node(entry.attr.id, &self.folder_of(dir)?)
            .await?;
        self.state.table().unlist_child(dir, entry.attr.id);
        Ok(())
    }

    pub async fn rmdir(&self, dir: NodeId, name: &str) -> Result<(), StreamError> {
        if self.local_dir(dir).is_some()
            || (dir == super::ROOT && super::trash_dir::is_trash_name(name))
        {
            return if self.remove_local(dir, name) {
                Ok(())
            } else {
                Err(StreamError::NotFound)
            };
        }
        let entry = self.lookup(dir, name).await?.ok_or(StreamError::NotFound)?;
        let content = self
            .state
            .table()
            .content(entry.attr.id)
            .ok_or(StreamError::NotFound)?;
        match content {
            Content::Folder(id) => {
                if !self.list(entry.attr.id).await?.is_empty() {
                    return Err(StreamError::NotEmpty);
                }
                self.discard_item(&id, &self.folder_of(dir)?, LocalChange::RemoveFolder)
                    .await?;
            }
            Content::Root | Content::SharedDrives => return Err(StreamError::NotPermitted),
            _ => return Err(StreamError::NotDir),
        }
        self.state.table().unlist_child(dir, entry.attr.id);
        Ok(())
    }

    pub async fn rename(
        &self,
        dir: NodeId,
        name: &str,
        new_dir: NodeId,
        new_name: &str,
    ) -> Result<(), StreamError> {
        match (self.local_dir(dir), self.local_dir(new_dir)) {
            (None, Some(super::LocalDir::TrashFiles)) => {
                return self.move_to_trash(dir, name, new_dir, new_name).await;
            }
            (Some(super::LocalDir::TrashFiles), None) => {
                return self.restore_from_trash(dir, name, new_dir, new_name).await;
            }
            (None, None) => {}
            // Within the desktop trash (e.g. a description written under a
            // temporary name, then renamed): local only.
            (Some(_), Some(_)) => return self.rename_local(dir, name, new_dir, new_name),
            _ => return Err(StreamError::NotPermitted),
        }
        let source = self.lookup(dir, name).await?.ok_or(StreamError::NotFound)?;
        let new_parent = self.folder_of(new_dir)?;
        let target = self
            .lookup(new_dir, new_name)
            .await?
            .filter(|t| t.attr.id != source.attr.id);
        let from = Place {
            dir,
            node: source.attr.id,
        };
        let to = Place {
            dir: new_dir,
            node: source.attr.id,
        };
        // Values are taken out of the table first: a lock in an `if let` or
        // `match` condition lasts for the whole block, and locking again
        // inside it would deadlock.
        let content = self
            .state
            .table()
            .content(source.attr.id)
            .ok_or(StreamError::NotFound)?;
        let source_target = match &content {
            Content::Staged(key) => {
                Some(self.staged_file(key).ok_or(StreamError::NotFound)?.target)
            }
            _ => None,
        };

        // A file never uploaded (typically an editor's temporary file).
        if let Content::Staged(key) = &content
            && let Some(StagedTarget::New { id, .. }) = source_target
        {
            let Some(target) = target else {
                let parent = new_parent;
                self.save_as(key, from, to, new_name, StagedTarget::New { parent, id })?;
                return Ok(());
            };
            let (onto, replaced) = match self.state.table().content(target.attr.id) {
                Some(Content::File {
                    id,
                    version,
                    editable: true,
                    ..
                }) => {
                    let base_version = version;
                    (StagedTarget::Existing { id, base_version }, None)
                }
                Some(Content::Staged(other)) => (
                    // With its own id: it may have reached Drive already.
                    StagedTarget::New {
                        parent: new_parent,
                        id,
                    },
                    Some(other),
                ),
                Some(Content::Folder(_)) => return Err(StreamError::IsDir),
                _ => return Err(StreamError::NotPermitted),
            };
            let onto = match replaced.as_ref().and_then(|other| self.staged_file(other)) {
                Some(StagedFile {
                    target: existing @ StagedTarget::Existing { .. },
                    ..
                }) => existing,
                _ => onto,
            };
            // Saved under its new name before the other goes: a crash or a
            // full disk in between must not lose both.
            self.save_as(key, from, to, new_name, onto)?;
            if let Some(other) = replaced {
                self.drop_staged(&other)?;
            }
            return Ok(());
        }

        let old_parent = self.folder_of(dir)?;
        let (drive_id, kind) = match &content {
            Content::File { id, .. } => (id.clone(), ItemKind::File { size: 0, md5: None }),
            Content::Shortcut { id, .. } => {
                (id.clone(), ItemKind::GoogleDoc { url: String::new() })
            }
            Content::Folder(id) => (id.clone(), ItemKind::Folder),
            Content::Staged(_) => match source_target {
                Some(StagedTarget::Existing { id, .. }) => {
                    (id, ItemKind::File { size: 0, md5: None })
                }
                _ => return Err(StreamError::NotFound),
            },
            Content::Root
            | Content::SharedDrives
            | Content::Local(_)
            | Content::TrashInfo(_)
            | Content::Trashed { .. } => return Err(StreamError::NotPermitted),
        };
        let mut replaced = None;
        if let Some(target) = target {
            match (target.attr.kind, &kind) {
                (NodeKind::Dir, ItemKind::Folder) => self.rmdir(new_dir, new_name).await?,
                (NodeKind::Dir, _) => return Err(StreamError::IsDir),
                (NodeKind::File, ItemKind::Folder) => return Err(StreamError::NotDir),
                (NodeKind::File, _) => {
                    if self
                        .save_over(from, to, new_name, &source.attr, &target.attr)
                        .await?
                    {
                        return Ok(());
                    }
                    if !self.can_discard(target.attr.id) {
                        return Err(StreamError::NotPermitted);
                    }
                    replaced = Some(target.attr.id);
                }
            }
        }
        let name_in_drive = drive_name(new_name, &kind);
        let to_folder = (old_parent != new_parent).then(|| new_parent.clone());
        // Only moved: then it is not cut or changed there because it cannot be
        // shown in full here, and a new name it got elsewhere stays.
        let known = self.drive.known_item(&drive_id);
        let same = known.is_some_and(|i| super::local_name(&i.name, &i.kind) == new_name);
        let name = (!same || to_folder.is_none()).then_some(name_in_drive);
        let change = LocalChange::Move {
            to: to_folder,
            name: name.clone(),
        };
        self.change(&drive_id, Some(&old_parent), change).await?;
        // Only now, so whatever goes wrong before leaves both. It goes to the
        // trash, where it can be restored.
        if let Some(replaced) = replaced {
            self.trash_node(replaced, &new_parent).await?;
        }
        {
            let mut table = self.state.table();
            table.moved(from, to, &drive_id.to_string());
            // It may get a number after its name there.
            table.invalidate(new_dir);
        }
        if let (Content::Staged(key), Some(name)) = (&content, name) {
            self.record(key, false, |file| file.name = name)?;
        }
        Ok(())
    }

    /// Saves a staged file under another name and target, and shows it there.
    fn save_as(
        &self,
        key: &str,
        from: Place,
        to: Place,
        name: &str,
        target: StagedTarget,
    ) -> Result<(), StreamError> {
        let existing = matches!(target, StagedTarget::Existing { .. });
        let mut before = None;
        let recorded = self.record(key, true, |file| {
            before = Some(file.clone());
            file.name = name.to_owned();
            file.target = target;
            if existing {
                // Whoever saves by renaming renames when done.
                file.complete = true;
                file.sent = None;
            }
        })?;
        let file = recorded.ok_or(StreamError::NotFound)?;
        if existing && let Some(id) = before.as_ref().and_then(maybe_in_drive) {
            self.discard(id)?;
        }
        let mut table = self.state.table();
        let child = match &file.target {
            StagedTarget::Existing { id, .. } => id.to_string(),
            StagedTarget::New { .. } => format!("staged:{key}"),
        };
        table.moved(from, to, &child);
        if existing {
            // Keeps its place among files of the same name.
            table.shown.insert(to.node, name.to_owned());
            table.invalidate(to.dir);
            if let Some(staging) = table.staged.get_mut(key) {
                let dated = staging.file.dated;
                staging.touch();
                staging.file.dated = dated;
            }
        } else {
            table.list_child(to.dir, name, to.node);
        }
        Ok(())
    }

    /// Replaces a file in Drive by another one there, as a new version of it,
    /// so it keeps its history and sharing: what a program does whose
    /// temporary file was uploaded before it renamed it. Only if the content
    /// is on this computer; otherwise `false`, and nothing was done.
    async fn save_over(
        &self,
        from: Place,
        to: Place,
        name: &str,
        source: &NodeAttr,
        target: &NodeAttr,
    ) -> Result<bool, StreamError> {
        let contents = {
            let table = self.state.table();
            (table.content(source.id), table.content(target.id))
        };
        let (source_id, here) = match contents.0 {
            Some(Content::File {
                id, size, version, ..
            }) => {
                let here = self.is_cached(&id, &version, size);
                (id, here)
            }
            Some(Content::Staged(key)) => match self.staged_file(&key).map(|f| f.target) {
                Some(StagedTarget::Existing { id, .. }) => (id, true),
                _ => return Ok(false),
            },
            _ => return Ok(false),
        };
        let (onto, replaced) = match contents.1 {
            Some(Content::File {
                editable: false, ..
            }) => return Err(StreamError::NotPermitted),
            Some(Content::File { id, version, .. }) => {
                let base_version = version;
                (StagedTarget::Existing { id, base_version }, None)
            }
            Some(Content::Staged(other)) => match self.staged_file(&other).map(|f| f.target) {
                Some(existing @ StagedTarget::Existing { .. }) => (existing, Some(other)),
                _ => return Ok(false),
            },
            _ => return Ok(false),
        };
        if !here {
            return Ok(false);
        }
        let parent = self.folder_of(from.dir)?;
        self.hold(from.node);
        let saved = async {
            self.open_write(from.node, false).await?;
            let key = self.staged_key(from.node)?;
            // Can be restored from there if what follows fails.
            self.trash_item(&source_id, &parent).await?;
            self.save_as(&key, from, to, name, onto)?;
            match replaced {
                Some(other) => self.drop_staged(&other),
                None => Ok(()),
            }
        }
        .await;
        let released = self.release(from.node);
        saved.and(released).map(|()| true)
    }

    /// Trashes what `node` shows, a file.
    async fn trash_node(&self, node: NodeId, parent: &DriveItemId) -> Result<(), StreamError> {
        let content = self.state.table().content(node);
        match content.ok_or(StreamError::NotFound)? {
            Content::Staged(key) => {
                let file = self.staged_file(&key).ok_or(StreamError::NotFound)?;
                if let StagedTarget::Existing { id, .. } = file.target {
                    if let Some(sent) = file.sent {
                        self.drive.add_ours(&id, sent);
                    }
                    self.trash_item(&id, parent).await?;
                }
                self.drop_staged(&key)
            }
            Content::File { id, .. } | Content::Shortcut { id, .. } => {
                self.trash_item(&id, parent).await
            }
            _ => Err(StreamError::IsDir),
        }
    }

    pub(super) async fn trash_item(
        &self,
        id: &DriveItemId,
        parent: &DriveItemId,
    ) -> Result<(), StreamError> {
        let versions = vec![];
        self.discard_item(id, parent, LocalChange::Trash { versions })
            .await
    }

    /// Whether [`trash_node`](Self::trash_node) is allowed, as far as is known.
    fn can_discard(&self, node: NodeId) -> bool {
        let content = self.state.table().content(node);
        let id = match content {
            Some(Content::File { id, .. } | Content::Shortcut { id, .. }) => Some(id),
            Some(Content::Staged(key)) => match self.staged_file(&key).map(|file| file.target) {
                Some(StagedTarget::Existing { id, .. }) => Some(id),
                _ => None,
            },
            _ => None,
        };
        let item = id.and_then(|id| self.drive.known_item(&id));
        item.is_none_or(|item| discardable(&item))
    }

    async fn discard_item(
        &self,
        id: &DriveItemId,
        parent: &DriveItemId,
        mut change: LocalChange,
    ) -> Result<(), StreamError> {
        let item = match self.drive.known_item(id) {
            Some(item) => Some(item),
            // Gone since it was listed; should it come back, it is not wanted.
            None if self.drive.ready() => None,
            None => {
                let token = self.tokens.access_token(self.account).await?;
                let item = self.drive.google().look(&token, id).await;
                Some(item.map_err(AppError::Drive)?.0)
            }
        };
        if let Some(item) = item {
            if !discardable(&item) {
                return Err(StreamError::NotPermitted);
            }
            if let LocalChange::Trash { versions } = &mut change
                && item.kind != ItemKind::Folder
            {
                versions.push(version_of(&item));
            }
        }
        self.change(id, Some(parent), change).await?;
        Ok(())
    }

    /// Changes an item: here at once and later in Drive, or in Drive right
    /// away while there is no index yet. Returns how it is now, if it is there.
    pub(super) async fn change(
        &self,
        id: &DriveItemId,
        from: Option<&DriveItemId>,
        change: LocalChange,
    ) -> Result<Option<DriveItem>, AppError> {
        if self.drive.ready() {
            let changed = self.drive.queue(id, from, change);
            return changed.map_err(AppError::Storage);
        }
        let token = self.tokens.access_token(self.account).await?;
        let changed = self.drive.change_now(&token, id, from, change).await;
        changed.map_err(AppError::Drive)
    }

    pub(super) fn drop_staged(&self, key: &str) -> Result<(), StreamError> {
        // Its details must not be saved again while it goes.
        let details = self.state.details();
        let dropped = {
            let mut table = self.state.table();
            let dropped = table.staged.remove(key).map(|staging| staging.file);
            if let Some(StagedFile {
                target: StagedTarget::Existing { id, .. },
                ..
            }) = &dropped
                && table.staged_by_drive.get(id).is_some_and(|k| k == key)
            {
                table.staged_by_drive.remove(id);
            }
            dropped
        };
        if let Some(id) = dropped.as_ref().and_then(maybe_in_drive) {
            self.discard(id)?;
        }
        self.staging.remove(key).map_err(AppError::Storage)?;
        drop(details);
        if let Some(StagedFile {
            target: StagedTarget::Existing { id, .. },
            sent: Some(sent),
            ..
        }) = dropped
        {
            // It may be in Drive by now: not someone else's change, neither
            // for deleting the file nor for what was saved over it.
            self.drive.add_ours(&id, sent.clone());
            let key = self.state.table().staged_by_drive.get(&id).cloned();
            if let Some(key) = key {
                self.record(&key, false, |file| {
                    file.sent.get_or_insert(sent);
                })?;
            }
        }
        Ok(())
    }

    /// The Drive folder behind a node; only real folders can hold files.
    pub(super) fn folder_of(&self, dir: NodeId) -> Result<DriveItemId, StreamError> {
        match self.state.table().content(dir) {
            Some(Content::Folder(id)) => Ok(id),
            Some(Content::Root | Content::SharedDrives) => Err(StreamError::NotPermitted),
            Some(_) => Err(StreamError::NotDir),
            None => Err(StreamError::NotFound),
        }
    }

    /// Unique across restarts: the mount time plus a counter.
    fn new_key(&self) -> String {
        let mounted = self
            .state
            .mounted_at
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mut table = self.state.table();
        let n = table.next;
        table.next += 1;
        format!("{mounted:x}-{n}")
    }
}

/// The id a new file has in Drive, if it was sent but no answer came.
fn maybe_in_drive(file: &StagedFile) -> Option<&DriveItemId> {
    match &file.target {
        StagedTarget::New { id, .. } if file.sent.is_some() => id.as_ref(),
        _ => None,
    }
}

/// A node in one of the folders it is listed in.
#[derive(Debug, Clone, Copy)]
struct Place {
    dir: NodeId,
    node: NodeId,
}

impl Table {
    /// Takes a node, now the child `child`, to another folder, where it is
    /// still to be listed.
    fn moved(&mut self, from: Place, to: Place, child: &str) {
        if self.dir_of(from.node) == Some(from.dir) {
            self.unplace(from.node);
        }
        self.place(to.node, to.dir, child.to_owned());
        self.shown.remove(&to.node);
        self.unlist_child(from.dir, from.node);
    }
}

/// Shows a staged file without changes as the Drive file it is a copy of,
/// and forgets it.
fn show_uploaded(table: &mut Table, key: &str) {
    let nodes = table.nodes_of_staged(key);
    let Some(staging) = table.staged.remove(key) else {
        return;
    };
    let modified = staging.file.date();
    let StagedTarget::Existing { id, base_version } = staging.file.target else {
        return; // Always one once uploaded.
    };
    table.staged_by_drive.remove(&id);
    for node in nodes {
        table.nodes.insert(
            node,
            Node {
                content: Content::File {
                    id: id.clone(),
                    size: staging.len,
                    version: base_version.clone(),
                    // It was open for writing.
                    editable: true,
                },
                modified,
            },
        );
        // It may have changed in Drive meanwhile.
        table.invalidate_around(node);
    }
}

fn discardable(item: &DriveItem) -> bool {
    item.capabilities.trash || item.capabilities.remove_from_my_drive
}

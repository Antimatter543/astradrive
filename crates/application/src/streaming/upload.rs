//! Uploading what was written here (see `write.rs`).
//!
//! Rules:
//! - An edit never overwrites what it was not made from: if the file changed
//!   in Drive meanwhile, may not be edited any more, or writing it was cut
//!   short by a crash, it goes next to it as a conflict copy.
//! - Nothing goes into a trashed folder, where Drive would delete it with the
//!   folder: it goes to the nearest folder still there, or to My Drive.
//! - An answer that never arrives makes no duplicates: new files get an id
//!   reserved in Drive, and what was sent is remembered by its MD5, both
//!   saved before the last byte leaves.
//! - Content leaves this computer's staging area only once Drive reports
//!   the same MD5.
//! - What Drive has is looked at again before the last piece of an edit
//!   leaves, if sending it took long.
//! - A file uploads once at a time, and so does each Drive file. What
//!   happens to it meanwhile (deleting, renaming, saving over it) is applied
//!   when that upload ends.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use astradrive_domain::local_name::conflict_copy_name;
use astradrive_domain::{DriveItem, DriveItemId, DriveKind, ItemKind};
use md5::{Digest, Md5};

use super::{
    Content, IndexUpdate, Node, NodeId, Staging, StreamError, StreamState, StreamingDrive, Table,
    content_of, hex, version_of,
};
use crate::AppError;
use crate::ports::{
    AccessToken, Authenticator, BlockKey, CredentialStore, DriveService, FileReader, Happened,
    ItemChange, LocalChange, Place, PortError, StagedFile, StagedTarget, StagingArea, Trashed,
    UploadTarget, What,
};

/// How long a folder found usable is not asked about again: many files
/// copied into it at once need one question, not one each.
const FOLDER_TTL: Duration = Duration::from_secs(10);
/// Each failure in a row doubles the wait, up to this many times.
const MAX_DOUBLINGS: u32 = 5;
/// A file whose upload keeps breaking off, though Drive answers otherwise, is
/// told as failed from this attempt on.
const TELL_AFTER: u32 = 3;
/// Files from this size on are large: they upload apart from the others,
/// which would wait for them.
pub const LARGE_FILE: u64 = 16 << 20;

/// What uploading a staged file did, besides uploading it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UploadOutcome {
    /// Name of the conflict copy it became.
    pub conflict_copy: Option<String>,
    /// Name of the folder it went to, as its own is gone or read-only.
    pub moved_to: Option<String>,
    /// The file that one is a copy of.
    pub conflict_with: Option<DriveItemId>,
    /// What it did, for the user to see; `None` if nothing.
    pub done: Option<Happened>,
}

/// Which staged files to upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uploads {
    All,
    Small,
    /// See [`LARGE_FILE`].
    Large,
}

/// A staged file to upload.
#[derive(Debug)]
pub struct ReadyUpload {
    key: String,
    pub name: String,
}

type WhenWhole<'a> = Box<dyn FnOnce(String) -> BoxFuture<'a, Result<(), PortError>> + Send + 'a>;
type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Reads a staged file for uploading, and tells its MD5 to `when_whole`
/// before handing over the last piece.
struct StagedReader<'a> {
    staging: &'a dyn StagingArea,
    state: &'a StreamState,
    key: &'a str,
    offset: u64,
    len: u64,
    hash: Md5,
    md5: Option<String>,
    when_whole: Option<WhenWhole<'a>>,
}

impl StagedReader<'_> {
    async fn ended(&mut self) -> Result<(), PortError> {
        if self.offset == self.len
            && let Some(when_whole) = self.when_whole.take()
        {
            let md5 = hex(std::mem::take(&mut self.hash));
            when_whole(md5.clone()).await?;
            self.md5 = Some(md5);
        }
        Ok(())
    }
}

impl FileReader for StagedReader<'_> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, PortError> {
        // Never past `len`: it may be growing.
        let left = usize::try_from(self.len - self.offset).unwrap_or(usize::MAX);
        let data = self
            .staging
            .read_at(self.key, self.offset, buf.len().min(left))?;
        buf[..data.len()].copy_from_slice(&data);
        self.offset += data.len() as u64;
        self.hash.update(&data);
        if let Some(staging) = self.state.table().staged.get_mut(self.key) {
            staging.sent = self.offset;
        }
        self.ended().await?;
        Ok(data.len())
    }
}

/// Marks a staged file as uploading until dropped (see `claim_upload`).
struct UploadClaim<'a> {
    state: &'a StreamState,
    key: String,
}

impl Drop for UploadClaim<'_> {
    fn drop(&mut self) {
        // Not `table()`: a lock poisoned by a panic must not panic again here.
        if let Ok(mut table) = self.state.table.lock() {
            table.uploading.remove(&self.key);
        }
    }
}

/// The item in Drive a file goes to, if that is settled.
fn in_drive(target: &StagedTarget) -> Option<&DriveItemId> {
    match target {
        StagedTarget::Existing { id, .. } => Some(id),
        StagedTarget::New { id, .. } => id.as_ref(),
    }
}

/// What is left to do for a staged file, given what Drive has.
enum Next {
    Send(StagedFile),
    /// Drive has this very content: an earlier attempt's answer got lost.
    AlreadyThere(StagedFile, DriveItem),
    /// Deleted here meanwhile, or to be tried again later.
    Gone,
}

impl<A, C, D> StreamingDrive<'_, A, C, D>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
{
    /// The staged files with changes not in Drive yet that can be uploaded
    /// now, with [`upload_ready`](Self::upload_ready), smallest first: edits
    /// of existing files, new files left unchanged for `new_file_quiet`, and
    /// files still open (or never closed) left unchanged for `open_quiet`. A
    /// file whose upload fails waits, longer each time; without a connection,
    /// all of them wait for `offline_backoff` after the first one fails.
    pub fn ready_uploads(&self, which: Uploads) -> Vec<ReadyUpload> {
        let config = self.state.config;
        let not_there_yet = self.drive.not_there_yet(self.state.unsent());
        let mut ready: Vec<(u64, String, String)> = {
            let table = self.state.table();
            table
                .staged
                .values()
                .filter(|s| s.dirty() && !s.file.stays_here())
                .filter(|s| !table.uploading.contains_key(&s.file.key))
                .filter(|s| !not_there_yet.contains(s.place()))
                .filter(|s| match which {
                    Uploads::All => true,
                    Uploads::Small => s.len < LARGE_FILE,
                    Uploads::Large => s.len >= LARGE_FILE,
                })
                .filter(|s| s.retry_after.is_none_or(|at| Instant::now() >= at))
                .filter(|s| {
                    let unfinished = !s.file.complete && !s.interrupted;
                    let quiet = match s.file.target {
                        StagedTarget::Existing { .. } => Duration::ZERO,
                        StagedTarget::New { .. } => config.new_file_quiet,
                    };
                    let quiet = if unfinished || table.is_open(&s.file.key) {
                        quiet.max(config.open_quiet)
                    } else {
                        quiet
                    };
                    s.changed.elapsed() >= quiet
                })
                .map(|s| (s.len, s.file.key.clone(), s.file.name.clone()))
                .collect()
        };
        ready.sort();
        let ready = ready.into_iter();
        ready
            .map(|(_, key, name)| ReadyUpload { key, name })
            .collect()
    }

    /// Uploads one of them; several may be at once. `None` if it is to wait
    /// after all: another one just found that there is no connection.
    pub async fn upload_ready(
        &self,
        file: &ReadyUpload,
    ) -> Option<Result<UploadOutcome, AppError>> {
        let waits = |s: &Staging| s.retry_after.is_some_and(|at| Instant::now() < at);
        if self.state.table().staged.get(&file.key).is_none_or(waits) {
            return None;
        }
        let result = self.upload(&file.key).await;
        let unreachable = matches!(&result, Err(e) if e.is_unreachable());
        let signed_out = matches!(&result, Err(AppError::SignInExpired(_)));
        // The others would fail alike, each after its own timeout. But one
        // upload may also break off by itself, every time: that must not hold
        // back the others.
        if signed_out || (unreachable && !self.reachable().await) {
            let config = self.state.config;
            let wait = match signed_out {
                true => config.retry_backoff,
                false => config.offline_backoff,
            };
            for staging in self.state.table().staged.values_mut() {
                staging.retry_after = Some(Instant::now() + wait);
                staging.attempts = 0;
            }
        } else if unreachable && let Some(staging) = self.state.table().staged.get_mut(&file.key) {
            staging.failed = staging.attempts >= TELL_AFTER;
        }
        Some(result)
    }

    /// Uploads all that are ready, one after the other.
    #[cfg(test)]
    pub(super) async fn upload_pending(
        &self,
        which: Uploads,
    ) -> Vec<(String, Result<UploadOutcome, AppError>)> {
        let mut results = Vec::new();
        for file in self.ready_uploads(which) {
            if let Some(result) = self.upload_ready(&file).await {
                results.push((file.name, result));
            }
        }
        results
    }

    /// Whether Drive answers at all.
    async fn reachable(&self) -> bool {
        let Ok(token) = self.tokens.access_token(self.account).await else {
            return false;
        };
        !matches!(self.drive.google().changes_cursor(&token).await, Err(e) if e.is_unreachable())
    }

    pub(super) async fn upload(&self, key: &str) -> Result<UploadOutcome, AppError> {
        let mut result = self.try_upload(key).await;
        let gone = matches!(&result, Err(AppError::Drive(e)) if e.is_not_found());
        if gone {
            // A folder was deleted elsewhere since it was found usable.
            self.state.table().usable_folders.clear();
        }
        if gone || self.tokens.refused(self.account, &result) {
            result = self.try_upload(key).await;
        }
        if let Some(staging) = self.state.table().staged.get_mut(key) {
            staging.failed = matches!(&result, Err(e) if !e.is_unreachable());
            if result.is_err() {
                let doublings = staging.attempts.min(MAX_DOUBLINGS);
                staging.attempts += 1;
                staging.retry_after =
                    Some(Instant::now() + self.state.config.retry_backoff * 2_u32.pow(doublings));
            } else {
                staging.attempts = 0;
            }
        }
        result
    }

    async fn try_upload(&self, key: &str) -> Result<UploadOutcome, AppError> {
        let nothing = Ok(UploadOutcome::default());
        let Some((mut file, generation, _claim)) = self.claim_upload(key) else {
            return nothing;
        };
        if file.stays_here() {
            return nothing;
        }
        let token = self.tokens.access_token(self.account).await?;
        // Again whenever something happened to it while it was sent, until
        // nothing does between looking and recording.
        let mut is_new;
        let (mut outcome, item, intact) = loop {
            let (sent, item, len, intact) = match self.next_step(&token, key, file).await? {
                Next::AlreadyThere(file, item) => {
                    let len = self.staging.len(key).map_err(AppError::Storage)?;
                    (file, item, len, true)
                }
                Next::Gone => return nothing,
                Next::Send(next) => match self.send(&token, key, &next).await {
                    Ok(Some((item, len, md5))) => {
                        let intact = match &item.kind {
                            ItemKind::File { md5: Some(got), .. } => *got == md5,
                            _ => true,
                        };
                        (next, item, len, intact)
                    }
                    // It changed meanwhile, here or in Drive: that settles anew where
                    // this goes.
                    Ok(None) => match self.staged_file(key) {
                        Some(now) => {
                            file = now;
                            continue;
                        }
                        None => return nothing,
                    },
                    // Deleted, saved over or written to meanwhile, which is
                    // likely why this failed. If there is anything left to
                    // upload, it is still pending.
                    Err(e) => {
                        let now = self.state.table().staged.get(key).map(|s| s.generation);
                        let changed = now.is_some_and(|now| now != generation);
                        if now.is_none() || (changed && !e.is_unreachable()) {
                            return nothing;
                        }
                        return Err(e);
                    }
                },
            };
            // Takes a while for a large file: before looking at what happened
            // to the staged file while it uploaded.
            if intact {
                self.cache_staged(key, &item, len).await;
            }
            let now = self.staged_file(key);
            match (&sent.target, now.as_ref().map(|now| &now.target)) {
                // Deleted, or saved over an existing file (its content then
                // goes there, next): what was just created must not stay.
                (StagedTarget::New { .. }, None | Some(StagedTarget::Existing { .. })) => {
                    self.discard(&item.id)?;
                    return nothing;
                }
                // Deleted, which trashed it already; or saved over by a file
                // whose edit began from the same version, which now continues
                // from this upload.
                (StagedTarget::Existing { id, base_version }, None) => {
                    self.rebase(id, base_version, &item)?;
                    return nothing;
                }
                // Saved over another file: its content goes there, next.
                (
                    StagedTarget::Existing { id, .. },
                    Some(StagedTarget::Existing { id: other, .. }),
                ) if id != other => return nothing,
                _ => {}
            }
            let Some(now) = now else { return nothing };
            is_new = matches!(sent.target, StagedTarget::New { .. });
            if is_new && (now.target != sent.target || now.name != sent.name) {
                // Renamed or moved: the file just created follows. If it did
                // not arrive intact, another takes its place.
                file = now;
                if !intact {
                    self.discard(&item.id)?;
                    let changed = self.record(key, true, |f| {
                        f.sent = None;
                        if let StagedTarget::New { id, .. } = &mut f.target {
                            *id = None;
                        }
                    })?;
                    match changed {
                        Some(changed) => file = changed,
                        None => return nothing,
                    }
                }
                continue;
            }
            if now.trashed
                && intact
                && self.finish_trashing(key, generation, &item.id, version_of(&item))?
            {
                return nothing;
            }
            if let Some(outcome) = self.finish_upload(key, generation, &item, len, intact, &now)? {
                break (outcome, item, intact);
            }
            file = now;
        };
        let what = match (&outcome.conflict_with, &outcome.moved_to) {
            (Some(with), _) => What::Conflict {
                with: with.clone(),
                kept: None,
            },
            (None, Some(_)) => What::SavedElsewhere,
            (None, None) if is_new => What::Added,
            (None, None) => What::Edited,
        };
        let mut done = Happened::to(&item, Place::Here, what);
        if let Some(original) = &outcome.conflict_with
            && let Some(original) = self.drive.known_item(original)
        {
            done.name = original.name;
        }
        outcome.done = Some(done);
        // Not always the folder it was put in: that may be gone.
        self.state.index_changed(&IndexUpdate {
            folders: item.parents,
            ..IndexUpdate::default()
        });
        if !intact {
            return Err(AppError::Drive(PortError::new(
                "Drive received something else than was sent",
            )));
        }
        Ok(outcome)
    }

    /// Takes a staged file with changes not in Drive for uploading, unless
    /// it is uploading already or another upload updates the same Drive file:
    /// two uploads at once would race, and the older content could land last.
    /// A file passed over stays pending, for the next round to pick up.
    fn claim_upload(&self, key: &str) -> Option<(StagedFile, u64, UploadClaim<'_>)> {
        let mut table = self.state.table();
        let staging = table.staged.get(key).filter(|s| s.dirty())?;
        let (file, generation) = (staging.file.clone(), staging.generation);
        if table.uploading.contains_key(key) || !self.claim_item(&mut table, key, &file) {
            return None;
        }
        let claim = UploadClaim {
            state: self.state,
            key: key.to_owned(),
        };
        Some((file, generation, claim))
    }

    /// Has the Drive file a staged one goes to for itself, which changes when
    /// its target does. Also not while a change to it is being sent: the older
    /// of the two answers could be taken for the newer.
    fn claim_item(&self, table: &mut Table, key: &str, file: &StagedFile) -> bool {
        let id = in_drive(&file.target);
        let mut others = table.uploading.iter().filter(|(other, _)| *other != key);
        let taken =
            |id| others.any(|(_, other)| other.as_ref() == Some(id)) || self.drive.is_sending(id);
        if id.is_some_and(taken) {
            return false;
        }
        table.uploading.insert(key.to_owned(), id.cloned());
        true
    }

    /// Looks at what Drive has now, and settles where the file goes (see the
    /// rules above). Changes of plan are saved before anything is sent.
    async fn next_step(
        &self,
        token: &AccessToken,
        key: &str,
        mut file: StagedFile,
    ) -> Result<Next, AppError> {
        loop {
            if !self.claim_item(&mut self.state.table(), key, &file) {
                // Still pending.
                return Ok(Next::Gone);
            }
            let changed = match file.target.clone() {
                StagedTarget::Existing { id, base_version } => {
                    let found = self.look_around(token, &id).await;
                    let (name, parent, conflict) = match found {
                        Ok((current, Trashed::No)) => {
                            let version = version_of(&current);
                            let ours = file.sent.as_ref() == Some(&version);
                            if ours && self.staged_md5(key).await? == version {
                                self.drive.record(ItemChange::Changed(current.clone()));
                                return Ok(Next::AlreadyThere(file, current));
                            }
                            if (ours || version == base_version)
                                && current.capabilities.edit
                                && !self.interrupted(key)
                            {
                                if ours {
                                    self.drive.record(ItemChange::Changed(current));
                                    self.settle(key, &file, |f| {
                                        f.sent = None;
                                        f.target = StagedTarget::Existing {
                                            id,
                                            base_version: version,
                                        };
                                    })?;
                                }
                                return Ok(self.staged_file(key).map_or(Next::Gone, Next::Send));
                            }
                            // The user may decide between the two at once,
                            // before the change feed tells of this one.
                            self.drive.record_found(current.clone());
                            let name = conflict_copy_name(&file.name, &(self.conflict_label)());
                            (name, current.parents.first().cloned(), true)
                        }
                        // Deleted elsewhere while edited here: the edit stays,
                        // as a new file.
                        Ok((current, _)) => {
                            (file.name.clone(), current.parents.first().cloned(), false)
                        }
                        Err(e) if e.is_not_found() => (file.name.clone(), None, false),
                        Err(e) => return Err(AppError::Drive(e)),
                    };
                    let parent = match parent {
                        Some(parent) => parent,
                        None => self.my_drive(token).await?,
                    };
                    let (folder, original) = (parent.clone(), id);
                    let mut settled = false;
                    let changed = self.settle(key, &file, |f| {
                        f.name.clone_from(&name);
                        f.target = StagedTarget::New { parent, id: None };
                        f.sent = None;
                        settled = true;
                    })?;
                    if settled && let Some(staging) = self.state.table().staged.get_mut(key) {
                        // A file of its own now: it replaces nothing.
                        staging.interrupted = false;
                        if conflict {
                            staging.outcome.conflict_copy = Some(name);
                            staging.outcome.conflict_with = Some(original);
                        }
                    }
                    // What is in Drive shows beside it from now on.
                    self.state.index_changed(&IndexUpdate {
                        folders: vec![folder],
                        ..IndexUpdate::default()
                    });
                    changed
                }
                StagedTarget::New {
                    parent,
                    id: Some(id),
                } if file.sent.is_some() => {
                    // Sent before, without an answer: did it arrive?
                    let sent = file.sent.clone().unwrap_or_default();
                    match self.look_around(token, &id).await {
                        Ok((item, Trashed::No)) => {
                            let from = item.parents.first().unwrap_or(&parent);
                            if item.name != file.name || *from != parent {
                                let (to, _) = self.usable_folder(token, &parent).await?;
                                let follow = LocalChange::Move {
                                    to: Some(to),
                                    name: Some(file.name.clone()),
                                };
                                self.drive
                                    .change_now(token, &id, Some(from), follow)
                                    .await
                                    .map_err(AppError::Drive)?;
                            } else {
                                self.drive.record(ItemChange::Changed(item));
                            }
                            self.settle(key, &file, |f| {
                                f.target = StagedTarget::Existing {
                                    id,
                                    base_version: sent,
                                };
                            })?
                        }
                        Ok(_) => self.settle(key, &file, |f| {
                            f.target = StagedTarget::New { parent, id: None };
                            f.sent = None;
                        })?,
                        Err(e) if e.is_not_found() => self.settle(key, &file, |f| f.sent = None)?,
                        Err(e) => return Err(AppError::Drive(e)),
                    }
                }
                StagedTarget::New { parent, id } => {
                    let (folder, moved_to) = self.usable_folder(token, &parent).await?;
                    if folder == parent && id.is_some() {
                        return Ok(Next::Send(file));
                    }
                    let id = match id {
                        Some(id) => id,
                        None => self.new_id().await?,
                    };
                    let changed = self.record(key, true, |f| {
                        // Unless it was moved here meanwhile.
                        if let StagedTarget::New {
                            parent: now,
                            id: at,
                        } = &mut f.target
                        {
                            *at = Some(id);
                            if *now == parent {
                                *now = folder;
                            }
                        }
                    })?;
                    if moved_to.is_some()
                        && let Some(staging) = self.state.table().staged.get_mut(key)
                    {
                        staging.outcome.moved_to = moved_to;
                    }
                    changed
                }
            };
            match changed {
                Some(changed) => file = changed,
                None => return Ok(Next::Gone),
            }
        }
    }

    /// How an item is in Drive, which takes several seconds to tell that what
    /// is in a folder just trashed is trashed with it: so its folder is asked
    /// about too, as before anything new goes there.
    async fn look_around(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> Result<(DriveItem, Trashed), PortError> {
        let (item, trashed) = self.drive.look(token, id).await?;
        let Some(folder) = item.parents.first().filter(|_| trashed == Trashed::No) else {
            return Ok((item, trashed));
        };
        let known = self.state.table().usable_folders.get(folder).copied();
        if known.is_some_and(|at| at.elapsed() < FOLDER_TTL) {
            return Ok((item, trashed));
        }
        match self.drive.look(token, folder).await {
            Ok((around, Trashed::No)) if around.capabilities.edit => {
                let mut table = self.state.table();
                table.usable_folders.insert(folder.clone(), Instant::now());
            }
            Ok((_, Trashed::No)) => {}
            Ok(_) => return Ok((item, Trashed::WithFolder)),
            // Shared without its folder.
            Err(e) if e.is_not_found() => {}
            Err(e) => return Err(e),
        }
        Ok((item, trashed))
    }

    /// Records a change of plan for a staged file, unless it goes elsewhere
    /// (moved, renamed, saved over another) than when it was `seen`: then
    /// what to do is still to be found out.
    fn settle(
        &self,
        key: &str,
        seen: &StagedFile,
        change: impl FnOnce(&mut StagedFile),
    ) -> Result<Option<StagedFile>, AppError> {
        self.record(key, true, |now| {
            if (&now.name, &now.target) == (&seen.name, &seen.target) {
                change(now);
            }
        })
    }

    /// `folder` if new files can go there: it, or else the nearest folder
    /// above it, not in the trash and not read-only; at worst My Drive. Its
    /// name comes with it if it is another one.
    async fn usable_folder(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> Result<(DriveItemId, Option<String>), AppError> {
        if !self.drive.not_there_yet([folder.clone()]).is_empty() {
            return Err(AppError::Drive(PortError::unreachable(
                "its folder is not in Drive yet",
            )));
        }
        let known = self.state.table().usable_folders.get(folder).copied();
        if known.is_some_and(|at| at.elapsed() < FOLDER_TTL) {
            return Ok((folder.clone(), None));
        }
        let drives = self.drive.drives(token).await.map_err(AppError::Drive)?;
        let mut at = folder.clone();
        // Bounded, in case of a loop.
        for _ in 0..256 {
            if drives.iter().any(|d| d.root == at) {
                break;
            }
            match self.drive.look(token, &at).await {
                Ok((item, Trashed::No)) if item.capabilities.edit => {
                    let mut table = self.state.table();
                    table.usable_folders.insert(at.clone(), Instant::now());
                    let name = (at != *folder).then_some(item.name);
                    return Ok((at, name));
                }
                Ok((item, _)) => match item.parents.first() {
                    Some(parent) => at = parent.clone(),
                    None => break,
                },
                Err(e) if e.is_not_found() => break,
                Err(e) => return Err(AppError::Drive(e)),
            }
        }
        if at == *folder && drives.iter().any(|d| d.root == at) {
            return Ok((at, None));
        }
        let name = self
            .settings
            .load()
            .map_err(AppError::Storage)?
            .my_drive_folder;
        Ok((self.my_drive(token).await?, Some(name)))
    }

    async fn my_drive(&self, token: &AccessToken) -> Result<DriveItemId, AppError> {
        let drives = self.drive.drives(token).await.map_err(AppError::Drive)?;
        drives
            .into_iter()
            .find(|d| d.kind == DriveKind::MyDrive)
            .map(|d| d.root)
            .ok_or_else(|| AppError::Drive(PortError::new("no My Drive")))
    }

    /// An id for a new item in Drive, asked for many at a time.
    pub(super) async fn new_id(&self) -> Result<DriveItemId, AppError> {
        if let Some(id) = self.drive.spare_id() {
            return Ok(id);
        }
        if let Some(id) = self.state.table().reserved_ids.pop() {
            return Ok(id);
        }
        let token = self.tokens.access_token(self.account).await?;
        let ids = self.drive.google().new_ids(&token).await;
        let mut ids = ids.map_err(AppError::Drive)?;
        let id = ids
            .pop()
            .ok_or_else(|| AppError::Drive(PortError::new("no ids")))?;
        self.state.table().reserved_ids.extend(ids);
        Ok(id)
    }

    /// Sends a staged file's content where it goes. Returns the file in
    /// Drive, and the size and MD5 of what was sent; `None` if the file
    /// changed in Drive meanwhile, and was not replaced.
    async fn send(
        &self,
        token: &AccessToken,
        key: &str,
        file: &StagedFile,
    ) -> Result<Option<(DriveItem, u64, String)>, AppError> {
        let started = Instant::now();
        let clash = AtomicBool::new(false);
        let len = self.staging.len(key).map_err(AppError::Storage)?;
        let target = match &file.target {
            StagedTarget::Existing { id, .. } => UploadTarget::Existing(id),
            StagedTarget::New {
                parent,
                id: Some(id),
            } => UploadTarget::New {
                id,
                parent,
                name: &file.name,
            },
            StagedTarget::New { id: None, .. } => unreachable!("reserved by next_step"),
        };
        if let Some(staging) = self.state.table().staged.get_mut(key) {
            staging.sent = 0;
        }
        let mut reader = StagedReader {
            staging: self.staging,
            state: self.state,
            key,
            offset: 0,
            len,
            hash: Md5::new(),
            md5: None,
            when_whole: Some(Box::new(|md5| {
                Box::pin(async {
                    if let StagedTarget::Existing { id, base_version } = &file.target
                        && started.elapsed() >= self.state.config.recheck_after
                    {
                        let (now, trashed) = self.drive.look(token, id).await?;
                        if trashed != Trashed::No || version_of(&now) != *base_version {
                            clash.store(true, Ordering::Relaxed);
                            return Err(PortError::new("changed in Drive meanwhile"));
                        }
                    }
                    // Deleted or saved over another file meanwhile: then it
                    // must not arrive.
                    let mut wanted = false;
                    self.record(key, true, |f| {
                        wanted = in_drive(&f.target) == in_drive(&file.target);
                        if wanted {
                            f.sent = Some(md5.clone());
                        }
                    })
                    .map_err(PortError::new)?;
                    if !wanted {
                        clash.store(true, Ordering::Relaxed);
                        return Err(PortError::new("changed here meanwhile"));
                    }
                    if let Some(id) = in_drive(&file.target) {
                        self.drive.add_ours(id, md5);
                    }
                    Ok(())
                })
            })),
        };
        if len == 0 {
            // Nobody reads an empty file.
            reader.ended().await.map_err(AppError::Drive)?;
        }
        let sent = self
            .drive
            .upload(token, target, len, file.date(), &mut reader)
            .await;
        if clash.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let item = sent.map_err(AppError::Drive)?;
        let md5 = reader
            .md5
            .take()
            .ok_or_else(|| AppError::Drive(PortError::new("upload ended early")))?;
        Ok(Some((item, len, md5)))
    }

    async fn staged_md5(&self, key: &str) -> Result<String, AppError> {
        let mut hash = Md5::new();
        let mut offset = 0;
        loop {
            let data = self
                .staging
                .read_at(key, offset, 1 << 20)
                .map_err(AppError::Storage)?;
            if data.is_empty() {
                return Ok(hex(hash));
            }
            hash.update(&data);
            offset += data.len() as u64;
            // A large file takes seconds: others get their turn.
            tokio::task::yield_now().await;
        }
    }

    fn interrupted(&self, key: &str) -> bool {
        let table = self.state.table();
        table.staged.get(key).is_some_and(|s| s.interrupted)
    }

    /// After an upload of an edit of `id` begun from version `replaced`, a
    /// staged file saved over it (see `rename`) began from that version too.
    /// It now continues from the uploaded one, so this upload is not taken
    /// for a change made in Drive by someone else.
    fn rebase(
        &self,
        id: &DriveItemId,
        replaced: &str,
        uploaded: &DriveItem,
    ) -> Result<(), AppError> {
        let key = self.state.table().staged_by_drive.get(id).cloned();
        let Some(key) = key else { return Ok(()) };
        self.record(&key, false, |f| {
            if let StagedTarget::Existing { base_version, .. } = &mut f.target
                && base_version == replaced
            {
                *base_version = version_of(uploaded);
            }
        })
        .map(|_| ())
    }

    /// Trashes an item that is in Drive, or may be, though what it was for is
    /// gone here.
    pub(super) fn discard(&self, id: &DriveItemId) -> Result<(), AppError> {
        let trash = LocalChange::Trash { versions: vec![] };
        self.drive
            .queue(id, None, trash)
            .map(|_| ())
            .map_err(AppError::Storage)
    }

    /// Hands a staged file in the trash over to Drive's, once its content is
    /// there. `false`, and nothing done, if it was restored or
    /// written to meanwhile, or may still be.
    pub(super) fn finish_trashing(
        &self,
        key: &str,
        generation: u64,
        id: &DriveItemId,
        version: String,
    ) -> Result<bool, AppError> {
        let _details = self.state.details();
        let done = |table: &Table| {
            let trashed = |s: &Staging| s.file.trashed && s.generation == generation;
            !table.is_open(key) && table.staged.get(key).is_some_and(trashed)
        };
        if !done(&self.state.table()) {
            return Ok(false);
        }
        // First, so a crash in between does not bring it back.
        let versions = vec![version];
        self.drive
            .queue(id, None, LocalChange::Trash { versions })
            .map_err(AppError::Storage)?;
        {
            let mut table = self.state.table();
            if !done(&table) {
                // Opened again just now, for writing.
                drop(table);
                self.drive.restore(id).map_err(AppError::Storage)?;
                return Ok(false);
            }
            for node in table.nodes_of_staged(key) {
                if let Some(node) = table.nodes.get_mut(&node) {
                    let id = id.clone();
                    node.content = Content::Trashed { id, dir: false };
                }
            }
            table.staged.remove(key);
            table.staged_by_drive.remove(id);
        }
        self.staging.remove(key).map_err(AppError::Storage)?;
        Ok(true)
    }

    /// Records an upload. If not `intact`, it is sent once more. `None`, and
    /// nothing done, if what is staged is not named or going where `seen` says
    /// any more.
    fn finish_upload(
        &self,
        key: &str,
        generation: u64,
        item: &DriveItem,
        len: u64,
        intact: bool,
        seen: &StagedFile,
    ) -> Result<Option<UploadOutcome>, AppError> {
        let _details = self.state.details();
        let mut table = self.state.table();
        let open = table.is_open(key);
        let Some(staging) = table.staged.get_mut(key) else {
            return Ok(None);
        };
        if staging.file.name != seen.name || staging.file.target != seen.target {
            return Ok(None);
        }
        let changed = staging.generation != generation || !intact;
        let outcome = std::mem::take(&mut staging.outcome);
        if intact {
            staging.uploaded = generation;
        }
        staging.file.sent = None;
        let before = std::mem::replace(
            &mut staging.file.target,
            StagedTarget::Existing {
                id: item.id.clone(),
                base_version: version_of(item),
            },
        );
        if changed || open {
            // Written to during the upload, or may still be: it stays staged,
            // as an edit of what was just uploaded.
            staging.saved = changed;
            if !changed {
                staging.len = len;
            }
            let file = staging.file.clone();
            table.retargeted(key, &before);
            drop(table);
            // In the trash, that must be known after a restart, too.
            if changed || file.trashed {
                self.staging.update(&file)
            } else {
                self.staging.settle(key)
            }
            .map_err(AppError::Storage)?;
            return Ok(Some(outcome));
        }
        table.retargeted(key, &before);
        let nodes: Vec<NodeId> = table.nodes_of_staged(key);
        table.staged.remove(key);
        table.staged_by_drive.remove(&item.id);
        for node in nodes {
            if let Some(content) = content_of(item) {
                table.nodes.insert(
                    node,
                    Node {
                        content,
                        modified: item.modified,
                    },
                );
            }
            table.invalidate_around(node);
        }
        drop(table);
        self.staging.remove(key).map_err(AppError::Storage)?;
        Ok(Some(outcome))
    }

    /// Puts uploaded content in the block cache, so reading it back does not
    /// download it again. Best effort.
    async fn cache_staged(&self, key: &str, item: &DriveItem, len: u64) {
        let block_size = self.state.config.block_size;
        let version = version_of(item);
        let mut hash = Md5::new();
        let mut cached = true;
        for index in 0..len.div_ceil(block_size) {
            let block = BlockKey {
                file: item.id.clone(),
                version: version.clone(),
                index,
            };
            let size = (len - index * block_size).min(block_size);
            cached = self
                .staging
                .read_at(key, index * block_size, size as usize)
                .is_ok_and(|data| {
                    hash.update(&data);
                    self.cache.put(&block, &data).is_ok()
                });
            if !cached {
                break;
            }
            tokio::task::yield_now().await;
        }
        // Written to or deleted meanwhile: this is not what was uploaded.
        let has_md5 = matches!(&item.kind, ItemKind::File { md5: Some(_), .. });
        if !cached || (has_md5 && hex(hash) != version) {
            self.cache.forget(&item.id, &version);
        }
    }

    /// Changes a staged file's details, in the staging area first; there
    /// only if it is a change to upload, or `save` makes it one. Returns the
    /// new details; `None` if it is not staged (any more).
    pub(super) fn record(
        &self,
        key: &str,
        save: bool,
        change: impl FnOnce(&mut StagedFile),
    ) -> Result<Option<StagedFile>, AppError> {
        // Held across both, so what is saved is always the latest.
        let _details = self.state.details();
        let (mut file, save) = {
            let table = self.state.table();
            let Some(staging) = table.staged.get(key) else {
                return Ok(None);
            };
            (staging.file.clone(), save || staging.saved)
        };
        change(&mut file);
        if save {
            self.staging.update(&file).map_err(AppError::Storage)?;
        }
        let mut table = self.state.table();
        let Some(staging) = table.staged.get_mut(key) else {
            return Ok(None);
        };
        staging.saved = save;
        // The only details changed without this lock, by every write.
        file.modified = staging.file.modified;
        file.dated = staging.file.dated;
        let before = std::mem::replace(&mut staging.file, file.clone()).target;
        table.retargeted(key, &before);
        Ok(Some(file))
    }

    pub(super) fn staged_file(&self, key: &str) -> Option<StagedFile> {
        let table = self.state.table();
        table.staged.get(key).map(|s| s.file.clone())
    }

    pub(super) fn staged_key(&self, node: NodeId) -> Result<String, StreamError> {
        match self.state.table().content(node) {
            Some(Content::Staged(key)) => Ok(key),
            Some(_) => Err(StreamError::NotPermitted),
            None => Err(StreamError::NotFound),
        }
    }
}

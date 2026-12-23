# AstraDrive

Google Drive as a mounted folder for Linux, in Rust: stream everything, keep chosen items offline, edit without internet. Began as NextGDrive 1.0.3 (GPL-3.0-or-later; keep the credit in the README and the About window). Dependencies must have GPL-3.0-compatible licenses.

## Rules

- **Never lose a change, never delete for good.** Deleting trashes in Drive; both sides changed → conflict copy; staged content is removed only after Drive reports the same MD5.
- Code, comments and docs in English. No user-facing text in code: every message goes in all three `crates/i18n/locales/*/main.ftl` (a test compares their ids).
- Dependencies point inward only: `domain` ← `application` ← adapters ← `composition` ← `cli`, `gui`. `domain` and `application` know nothing of Google, files, GTK or clap. Front-ends hold no logic.
- `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings` and `cargo test` must be clean.

## Crates

| Crate | What |
|---|---|
| `domain` | Accounts, items, settings; `local_name`: Drive name → valid, unique file name |
| `application` | `streaming/` (the virtual folder), `use_cases/`, `ports/` (traits the adapters implement) |
| `adapter-google` | OAuth (PKCE, loopback) and Drive API v3 |
| `adapter-fuse` | The FUSE filesystem; needs `fusermount3` |
| `adapter-cache` | Downloaded blocks: `~/.cache/astradrive/blocks/<file>/<version>/<n>` |
| `adapter-localfs` | `DiskStaging`: what waits to be uploaded, `~/.local/share/astradrive/staging/<account>/` |
| `adapter-sqlite` | `DriveIndex`: the list of everything in Drive |
| `adapter-config`, `adapter-keyring`, `adapter-dbus` | TOML settings, sign-in tokens, the session-bus service |
| `composition` | Wires it together; `host.rs` is the long-running service, `stream.rs` one mount |
| `cli`, `gui` | `astradrive` (clap builder API) and `astradrive-gui` (GTK 4, libadwaita) |

`integrations/dolphin/` has the C++ plugins. They read the extended attributes `user.astradrive.{state,pinned,id}` that the mount serves.

## How it works

**One host per session.** Owning the D-Bus name `io.github.antimatter543.AstraDrive.Sync` means "I run in the background": normally the app, or `astradrive daemon`. Everything else asks it over D-Bus. It must unmount before exiting (`SyncHost::shutdown`), or the folder is left dead ("not connected", errno 107); `clear_stale_mount` repairs that after a crash.

**Reading** (`streaming/mod.rs`). `StreamState` keeps a table of nodes and listings, always answered from memory or the index, and refreshed in the background. Same-name siblings are numbered, and each keeps its name. What changes here changes the listing in place (`list_child`, `unlist_child`): listing a folder of thousands again for each file copied into it took most of the time. Requests for blocks already being downloaded wait for them, and fail with them (`start_fetching`). While a file is read from start to end, the next two requests' worth is fetched ahead (`read_ahead`), at the cost of up to 16 MB for nothing when the reader stops early. Drive's downloads do not say which version they are: whole files are compared with their MD5, and parts of larger ones ask for the version now and then. What was copied to be edited is always compared.

**The index** (`streaming/index.rs`) is updated from Drive's change feed, whose answers may be older than what this computer did meanwhile. `Pending::confirmed` keeps those from being undone.

**The change queue** (`streaming/queue.rs`). Creating folders, renaming, moving, trashing and restoring are saved to SQLite with the index change they make, show at once, and are sent by `SendChanges`. The index always holds *what Drive has, with the queued changes made to it*: whatever Drive says goes through `Pending::project` first. Sending looks at Drive before changing it, so a repeat after a lost answer does nothing. Uploads wait for a folder not created yet; trashing a folder waits for the uploads in it. Removing an empty folder (`RemoveFolder`) looks whether it is still empty in Drive: what others added stays. Before the index is built, changes go straight to Drive. `IndexedDrive` holds the index, the queue and Drive itself: only what must ask Google goes through `google()`, and how one item is through `look()`, because Drive calls the content of a restored folder trashed for some seconds more. `streaming/tests/queue.rs` has two random mixes, and `side_by_side.rs` runs changes, uploads and index updates at the same time with random pauses: after touching any of this, run them over others too: `SEEDS=401..9000 cargo test -p astradrive-application mix` (and `side_by_side_runs`).

**Writing** (`streaming/write.rs`, `streaming/upload.rs`). Every write goes to staging first; closing the file marks it complete. One still open is uploaded only once nothing was written to it for `open_quiet`, and again when it changes. New files wait for `new_file_quiet`, because programs save through temporary files renamed over the original. `next_step` looks at Drive before each upload. The date shown is `StagedFile::date`, to the millisecond as in Drive: a date that changes by uploading makes editors warn that someone else changed the file. A date a program sets (`dated`) lasts until the next write; `modified` is always the last change, which orders files after a crash. Moving sends no name, as names can be cut or changed to be shown here. Things about Drive that are easy to get wrong:
- Uploading into a trashed folder *succeeds*, and the file is unreachable. `usable_folder` checks the whole path first.
- Moving something out of a trashed folder *succeeds*, and marks it as trashed itself. `move_item` restores it then.
- What is in a folder just trashed counts as *not* trashed for 5 to 8 seconds. `look_around` asks about the folder too.
- Restoring a folder also restores what was trashed in it *before*, even by itself.
- An upload whose answer was lost may have worked. New files carry an ID reserved beforehand, and edits remember the MD5 sent, so a retry never duplicates or conflicts with itself.
- Resumable uploads continue from the `Range` Drive reports, in multiples of 256 KiB.
- Drive cannot replace a file only if it is unchanged. `StagedReader` looks once more before the last piece leaves when sending took longer than `recheck_after`.
- One Drive file is changed by one request at a time: of two answers, the older could be taken for the newer. `claim_item` and `Pending::next` see to it.
- Anything can happen to a file while it uploads (rename, delete, save over, another write). `try_upload` compares before and after, and `finish_upload` records nothing if it no longer matches. Tests for all of it: `streaming/tests/races.rs`.
- A file deleted here before Drive's answer came may exist in Drive all the same: `finish_trashing` queues trashing it.

**Offline** (`use_cases/offline.rs`, `host.rs`). Pinned files are the same cache blocks, never evicted. The host downloads what is missing, several files at a time, and looks again only once the offline items or the index changed (or an hour passed).

**Activity** (`ports/activity.rs`, `use_cases/activity.rs`). What was done here is recorded when Drive has it (`Sent`, `UploadOutcome::done`), and what was done elsewhere when the change feed tells of it (`IndexUpdate::elsewhere`, minus `Pending::is_ours`). It is kept in the index's SQLite file, which the app reads directly; uploads in progress come from the host over D-Bus (`Uploads`). A conflict stays listed until the user decides. Keeping this computer's version uploads it as a new version of the original file, so links and sharing stay, and only then trashes the copy; nothing is decided if either file is no longer as shown.

**Trash** (`streaming/trash_dir.rs`). File managers' `.Trash-<uid>` is emulated in memory: moving in trashes in Drive, moving out restores.

**Locks.** `StreamState::details` before `table`, never after. Never call `table()` in an `if let`/`match` condition whose body locks again: the temporary lives until the end of the block, and it deadlocks.

**Blocking.** Hashing and syncing a large file takes seconds: in the mount it goes through `spawn_blocking`, in an upload it yields after each block.

**GUI.** GTK stays on the main thread; work goes through `ctx::spawn`. A page's state is an `Rc` kept alive by its root widget (`keep_alive`), and closures hold only `Weak`. Text with names or errors in it is not markup: `plain_toast`, `use_markup(false)`, `markup_escape_text`; one `&` would leave it empty. `home_page.rs` is the main screen. Icons and `data/style*.css` are embedded by `data/resources.gresource.xml`.

## Releasing

`.github/workflows/build.yml` checks every push. `main` becomes the prerelease `main-latest`; a tag becomes a release with its `.deb`. To release: set `version` in `Cargo.toml`, run `cargo check` for `Cargo.lock`, commit, then `git tag v1.2.3 && git push origin v1.2.3`. `scripts/package.sh` builds the same `.deb` locally.

## Trying it

`XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_CACHE_HOME` isolate everything but the keyring. Write `sync_root` into the isolated `astradrive/settings.toml` before the first command, or it uses the real `~/GoogleDrive`. The tests marked `ignored` need FUSE, a session bus (with no AstraDrive running) and a keyring.

If a mount hangs, `echo 1 > /sys/fs/fuse/connections/<minor>/abort`; the minor is in `/proc/self/mountinfo`.

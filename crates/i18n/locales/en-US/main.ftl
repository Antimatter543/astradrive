app-name = AstraDrive

## Shared

# Used to format sizes such as "1.5 GB".
decimal-separator = .
account-removed = Account { $email } unlinked. Everything in its Google Drive stays.
account-not-revoked = AstraDrive's access could not be withdrawn from the Google account ({ $details }). To withdraw it yourself, open https://myaccount.google.com/permissions
account-added = Account { $email } linked.
quota-used = { $used } of { $total } used ({ $free } free)
quota-used-unlimited = { $used } used
auth-callback-success = You are signed in. You can close this tab and return to AstraDrive.
auth-callback-failure = Sign-in was not completed. Return to AstraDrive and try again.

# Folders created inside each account folder. Chosen once, on first use.
folder-my-drive = My Drive
folder-shared-drives = Shared drives
sync-conflict-copy = Changed here and in Google Drive; your version was kept as { $path }
sync-moved-to = “{ $name }” was saved in { $folder }: its own folder is gone from Google Drive, or read-only
notify-moved-title = “{ $name }” was saved in { $folder }
notify-moved-body = Its own folder was deleted from Google Drive, or you may not write to it any more.
# Inserted in file names, e.g. "report (conflict copy 2026-10-23 14-30).pdf".
conflict-copy-label = conflict copy { $date }

status-up-to-date = Up to date
status-checked-ago = { $minutes ->
    [0] checked just now
    [one] checked 1 minute ago
   *[other] checked { $minutes } minutes ago
}
status-starting = Starting…
status-offline = Offline
status-offline-waiting = { $count ->
    [one] Offline · 1 change will be sent once connected
   *[other] Offline · { $count } changes will be sent once connected
}
status-uploading = { $count ->
    [one] Sending 1 change…
   *[other] Sending { $count } changes…
}
status-problem = Problem with { $email }: { $message }

status-attention = Needs your attention
status-downloading = Downloading offline files
status-left = { $size } left
status-download-failed = { $count ->
    [one] 1 file could not be downloaded for offline use
   *[other] { $count } files could not be downloaded for offline use
}
notify-conflict-title = { $count ->
    [one] A file changed in two places
   *[other] { $count } files changed in two places
}
notify-problem-title = Could not sync { $email }
notify-mount-failed-title = Could not open the Google Drive folder of { $email }
notify-upload-failed-title = Could not upload “{ $name }” yet
notify-change-undone-title = Google Drive did not accept a change to “{ $name }”; it was undone
notify-background-title = AstraDrive is still syncing
notify-background-body = Open it again from your apps to see it. To stop syncing, choose Quit in its menu.

# strftime syntax: https://docs.rs/jiff/latest/jiff/fmt/strtime/
date-format = %Y-%m-%d %H:%M
trash-restored = “{ $name }” restored to { $location }.
trash-restored-unknown = “{ $name }” restored.
trash-location-unknown = a folder you can no longer access

stream-waiting = Waiting for a connection to upload what was saved here
stream-pending = { $count ->
    [one] 1 file written earlier was not in Google Drive yet; uploading it.
   *[other] { $count } files written earlier were not in Google Drive yet; uploading them.
}

offline-complete = { $total }, on this computer
offline-progress = { $cached } of { $total } downloaded
cache-usage = { $used } in use, { $offline } of it available offline. Limit: { $limit } (offline files not counted).
cache-cleared = Freed { $freed }. Files are downloaded again when opened.

## CLI

cli-about = Sync your Google Drive accounts with local folders.
cli-heading-usage = Usage:
cli-heading-commands = Commands
cli-heading-arguments = Arguments
cli-heading-options = Options
cli-help = Print help
cli-version = Print version
cli-account-about = Manage linked Google accounts
cli-account-list-about = List linked accounts
cli-account-remove-about = Unlink an account (local files are kept)
cli-account-remove-email = Email of the account to unlink
cli-account-remove-force = Even if files changed here are not in Google Drive yet (they stay on this computer, and are uploaded if you add the account again)
cli-account-add-about = Link a Google account (opens your browser to sign in)
cli-account-status-about = Show storage usage of linked accounts
cli-account-status-email = Only this account (default: all)
cli-account-add-open-url = Open this address in your browser to sign in:
cli-account-add-waiting = Waiting for you to sign in…
cli-account-add-stream = Its whole Google Drive appears in { $path } (files are downloaded when opened) while AstraDrive runs: the app, or "astradrive daemon".
cli-account-list-empty = No accounts linked.
cli-config-about = Show or change settings
cli-config-show-about = Show current settings
cli-config-sync-root-about = Change the folder that holds synced accounts
cli-config-sync-root-path = New sync folder
cli-sync-about = Check for changes and upload what is waiting now
cli-account-email = Account email
cli-settings-sync-root = Sync folder: { $path }
cli-sync-root-changed = Sync folder changed to { $path }.
cli-daemon-about = Keep accounts in sync in the foreground, without a graphical interface
cli-daemon-started = AstraDrive is running and checks Google Drive every { $secs } seconds. Press Ctrl+C to stop.
cli-daemon-stopped = AstraDrive stopped.
cli-status-about = Show what AstraDrive is doing in the background
cli-status-not-running = AstraDrive is not running in the background. Open the app, or run "astradrive daemon".
cli-sync-requested = Asked the AstraDrive running in the background to check now.
cli-daemon-already-running = AstraDrive is already running in the background (the app in the system tray, or another "astradrive daemon").
cli-trash-about = See and restore items in the Google Drive trash
cli-trash-list-about = List what is in the trash (kept for 30 days)
cli-trash-restore-about = Put an item back where it was
cli-trash-item-id = Item id, as shown by "trash list"
cli-trash-empty = The trash is empty.
cli-trash-entry = { $name }  (in { $location })  [{ $id }]
cli-offline-about = Keep files and folders on this computer, to use them without internet
cli-offline-add-about = Make a file or folder available offline
cli-offline-remove-about = Stop keeping a file or folder offline (it stays in Google Drive)
cli-offline-list-about = List what is available offline
cli-offline-path = Path inside an account's folder, e.g. ~/GoogleDrive/you@gmail.com/My Drive/Docs
cli-offline-added = “{ $name }” will be kept on this computer. It is downloaded in the background.
cli-offline-removed = “{ $name }” is no longer kept offline.
cli-offline-empty = Nothing is available offline.
cli-offline-outside = { $path } is not inside the folder of a linked account.
cli-cache-about = Manage the space used by downloaded files
cli-cache-show-about = Show how much space the cache uses
cli-cache-clear-about = Remove downloaded content, except what is available offline (nothing in Google Drive changes)
cli-cache-limit-about = Set how much space the cache may use (offline files not counted)
cli-cache-size = Size, e.g. 5G or 500M
cli-cache-invalid-size = not a size: use e.g. 5G, 500M or 1.5G
cli-cache-limit-set = The cache may now use up to { $limit }.

## GUI

gui-load-error-title = Could Not Load Accounts
gui-remove-account = Unlink account
gui-remove-confirm-title = Unlink { $email }?
gui-remove-confirm-body = Its Drive folder will disappear from this computer; everything in Google Drive stays. Other computers where you use AstraDrive with this account will have to sign in again.
gui-cancel = Cancel
gui-close = Close
gui-remove = Unlink
gui-add-account = Add Account
gui-add-waiting-title = Sign In With Google
gui-add-waiting-body = Continue in your browser. If it did not open, use the link below.
gui-open-browser = Open sign-in page
gui-quota-loading = Checking storage…
gui-quota-error = Could not check storage
gui-main-menu = Main Menu
gui-preferences = Preferences
gui-about = About AstraDrive
gui-quit = Quit
gui-about-comments = Your Google Drive as a folder on Linux: files download when you open them, and the ones you choose work offline.
gui-sync-group = Location
gui-open-folder = Open Folder
gui-sync-root = Drive Folder
gui-sync-root-change = Change…
gui-sync-root-note = Each account gets its own folder inside it.
gui-background-group = Background
gui-autostart = Start at Login
gui-autostart-subtitle = Runs in the system tray, without opening the window
gui-autostart-failed = Could not change starting at login: { $details }
gui-host-elsewhere = Another AstraDrive process (such as "astradrive daemon") is already syncing in the background.
tray-open = Open AstraDrive
tray-sync-now = Sync Now
tray-quit = Quit
gui-notifications = Notifications
gui-notifications-subtitle = Tell me about conflicts and sync problems
gui-trash = Google Drive Trash
gui-trash-subtitle = Restore items deleted in the last 30 days
gui-trash-empty-title = Trash Is Empty
gui-trash-empty-description = Items deleted from Google Drive stay here for 30 days.
gui-trash-restore = Restore
gui-trash-entry = In { $location }
gui-trash-entry-dated = In { $location } · deleted { $date }
gui-offline = Available Offline
gui-offline-description = Kept in full on this computer and up to date. Everything else is downloaded when you open it.
gui-offline-empty = Nothing chosen yet
gui-offline-add-file = Add File…
gui-offline-add-folder = Add Folder…
gui-offline-remove = Stop keeping offline
gui-cache-group = Space on This Computer
gui-cache-description = Files you open are kept for a while, so they open faster the next time.
gui-cache-usage = Space Used
gui-cache-calculating = Calculating…
gui-cache-limit = Limit
gui-cache-limit-subtitle = Older content is removed past this; offline files are not counted
gui-cache-clear = Free Up Space
gui-cache-clear-subtitle = Removes downloaded copies; offline files are kept
gui-cache-clear-action = Clear
gui-cache-clear-title = Clear the cache?
gui-cache-clear-body = Downloaded content is removed from this computer, except files available offline. Nothing changes in Google Drive; files are downloaded again when opened.

gui-welcome-title = Your Google Drive, in a Folder
gui-welcome-description = Browse, open and save files as if they were on this computer. Choose what stays available without internet.
gui-welcome-action = Sign In With Google
gui-open-web = Open on the Web
gui-account-menu = Account Menu
gui-about-built-on = Built On
gui-offline-none = Choose what to keep on this computer
gui-offline-everything = Everything
gui-offline-count = { $count ->
    [one] 1 item
   *[other] { $count } items
}
gui-offline-all = Keep All of My Drive Offline
gui-offline-all-subtitle = New files are downloaded as they appear
gui-offline-all-on = All of My Drive is already included.
gui-offline-items = Files and Folders

## Activity

gui-activity = Activity
gui-activity-subtitle = What was uploaded and changed
activity-conflicts = { $count ->
    [one] 1 file changed in two places: choose what to keep
   *[other] { $count } files changed in two places: choose what to keep
}
activity-others = { $count ->
    [one] { $name } and 1 more
   *[other] { $name } and { $count } more
}
activity-added = Uploaded
activity-created = Created
activity-edited = Changes uploaded
activity-renamed = Renamed
activity-moved = Moved
activity-deleted = Moved to the trash
activity-restored = Restored
activity-saved-elsewhere = Saved here, as its own folder is gone or read-only
activity-refused = Change undone: { $details }
activity-drive-added = Added in Google Drive
activity-drive-edited = Changed in Google Drive
activity-drive-renamed = Renamed in Google Drive
activity-drive-moved = Moved in Google Drive
activity-drive-deleted = Deleted in Google Drive
activity-kept-mine = Changed in two places; you kept this computer's version
activity-kept-drives = Changed in two places; you kept Google Drive's version
activity-kept-both = Changed in two places; you kept both
activity-today = Today
activity-yesterday = Yesterday
# strftime syntax, as date-format.
day-format = %Y-%m-%d
time-format = %H:%M
gui-activity-decide = Choose What to Keep
gui-activity-decide-subtitle = Changed here and in Google Drive · { $date }
gui-activity-uploading = On the Way to Google Drive
gui-activity-sent = { $sent } of { $size }
gui-activity-waiting = Waiting · { $size }
gui-activity-failed = Could not be uploaded yet; trying again · { $size }
gui-activity-empty-title = Nothing Yet
gui-activity-empty-description = Files uploaded from this computer and changes made elsewhere will show up here.
gui-conflict-resolve = Choose…
gui-conflict-title = Changed in Two Places
gui-conflict-body = “{ $name }” was changed both on this computer and in Google Drive. Both versions are safe.
gui-conflict-mine = This Computer's Version
gui-conflict-drives = Google Drive's Version
gui-conflict-version = { $date } · { $size }
gui-conflict-open = Open
gui-conflict-keep = Keep This
gui-conflict-both = Keep Both
gui-conflict-note = The version you do not keep can still be found in Google Drive for 30 days: in the trash, or in the file's version history.
gui-conflict-read-only = You may not change this file, so your version stays a copy.
gui-conflict-done = “{ $name }”: done.
cli-activity-about = Show what was uploaded and changed lately, and files changed in two places
cli-activity-resolve-about = Choose which version to keep of a file changed in two places
cli-activity-id = Its number, as shown by "activity show"
cli-activity-show-about = List them, newest first
cli-activity-keep = mine (this computer's version), drive (Google Drive's) or both
cli-activity-empty = Nothing yet.
cli-activity-unknown = There is no such file to decide about: { $id }
cli-activity-conflict = [{ $id }] { $name }  changed here ({ $mine }) and in Google Drive ({ $drives })
error-changed-again = The file changed again just now. Look at both versions once more, then choose.

## Errors

error-account-not-found = No account with email { $email }.
error-invalid-email = Invalid email address: { $email }
error-storage = Could not access stored data: { $details }
error-no-config-dir = Could not determine the configuration directory (is $HOME set?).
error-missing-credentials = No stored credentials for { $email }. Add the account again.
error-sign-in-expired = Google asks { $email } to sign in again: add the account again in AstraDrive. Nothing waiting to be uploaded is lost.
error-auth = Sign-in failed: { $details }
error-credentials = Could not access the system keyring: { $details }
error-drive = Google Drive request failed: { $details }
error-oauth-client-missing = The Google OAuth client is not configured. Save the JSON file downloaded from Google Cloud Console as { $path }, or set { $id_var } and { $secret_var }.
error-oauth-client-unreadable = Could not read the OAuth client file { $path }: { $details }
error-invalid-sync-root = The sync folder must be an absolute path: { $path }
error-dbus = Could not use the session bus (D-Bus): { $details }
error-mount = Could not show Google Drive in { $path }: { $details }
error-pending-uploads = { $count ->
    [one] 1 change made here is not in Google Drive yet. Try again once it is.
   *[other] { $count } changes made here are not in Google Drive yet. Try again once they are.
}
error-mount-not-empty = The folder { $path } is not empty, so Google Drive cannot be shown there. Move its content elsewhere.

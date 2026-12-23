<p align="center"><img src="data/icons/app.svg" alt="" width="112"></p>
<h1 align="center">AstraDrive</h1>
<p align="center">A free, open-source Google Drive client for Linux.<br>Your Drive as a normal folder, including without internet.</p>
<p align="center"><a href="https://raeduslabs.com/astradrive/">Website</a> · <a href="#install">Install</a> · <a href="#questions">Questions</a></p>

<p align="center"><img src="docs/images/home.webp" alt="AstraDrive's window: up to date, with the account, Activity, Available Offline and Google Drive Trash" width="592"></p>

Google has no Drive app for Linux. AstraDrive does there what Google Drive for desktop does on Windows:

- **Your whole Drive in one folder** (`~/GoogleDrive/<email>`), My Drive and shared drives, for several accounts. Files download when you open them, so it takes almost no space.
- **Available offline**: mark files, folders, or all of My Drive to keep them on the computer. You can edit them without internet; changes upload when you reconnect.
- **Instant folders**: creating, renaming, moving and deleting happen at once, with or without internet, and reach Google in the background.
- **Automatic both ways**: saving uploads the file, and changes made elsewhere show up within seconds.
- **Activity**: what is uploading, what changed here and what changed in Google Drive. When a file was changed in both, open the two versions and choose which to keep, or keep both.
- **In your desktop**: a tray icon with the current status, and in Dolphin (KDE) status icons on files plus *Available Offline*, *Online Only* and *Open in Google Drive* in the right-click menu.
- **A command line** for everything the app does: `astradrive --help`.

It speaks English, Portuguese and Spanish.

<p align="center"><img src="docs/images/dolphin.webp" alt="Google Drive files in KDE's Dolphin: ticks on offline files, clouds on online-only ones, and Available Offline in the menu" width="620"></p>

<p align="center">
<img src="docs/images/activity.webp" alt="The Activity page: a file changed in two places at the top, then what was uploaded and changed today" width="49%">
<img src="docs/images/conflict.webp" alt="Changed in Two Places: open this computer's version or Google Drive's, keep one of them, or keep both" width="49%">
</p>

## How it treats your files

- Nothing is ever deleted for good: deleting a file moves it to Google Drive's trash, where it stays for 30 days.
- A file changed in two places is kept twice, never overwritten, until you choose which version to keep.
- What you save is written to the computer's disk first, and is only removed from there once Google confirms it has the same content. It survives crashes, restarts and lost connections.
- If a file's folder was deleted elsewhere while you were editing, the file goes to the nearest folder that still exists, and you are told.

As with any sync tool, keep backups of what you cannot afford to lose.

## Privacy

AstraDrive talks only to Google. There is no server in between, no telemetry and no update check. Your sign-in is kept in the system keyring (KWallet, GNOME Keyring). Details: [PRIVACY.md](PRIVACY.md).

## Install

On Ubuntu 24.04, or a system based on it, download the `.deb` from the [latest release](https://github.com/Antimatter543/astradrive/releases/latest) and open it, or:

```sh
sudo apt install ./astradrive_*_amd64.deb
```

There are no automatic updates: a newer version is installed the same way.

Then give it a Google client of your own (free, once):

1. In the [Google Cloud console](https://console.cloud.google.com/), create a project and enable the **Google Drive API**.
2. Set up the consent screen for external users and add yourself as a test user. While the app is in *Testing*, Google asks you to sign in again every 7 days; publishing it ends that.
3. Create an OAuth client of type **Desktop app**, download its JSON and save it as `~/.config/astradrive/oauth-client.json`.

Open AstraDrive and sign in. From then on it starts with your session; *Preferences* can turn that off. The Dolphin additions show up after logging out and in again.

<details>
<summary>Building it yourself</summary>

Needs Rust 1.92 or newer, FUSE 3, GTK 4.14 and libadwaita 1.5. On Ubuntu 24.04:

```sh
sudo apt install fuse3 libgtk-4-dev libadwaita-1-dev librsvg2-common
sudo apt install g++ make qtbase5-dev libkf5kio-dev   # for the Dolphin menu and icons
scripts/install-user.sh                               # only for you, no root; --uninstall removes it
scripts/package.sh                                    # or this: makes the .deb, in dist/
```

</details>

## Limits

- Google Docs, Sheets and Slides are links that open in the browser; they cannot be edited offline.
- "Shared with me", Drive shortcuts and files their owner does not let you download are not shown.
- Files copied in keep their dates; folders do not, and changing only the date of a file already in Drive (`touch`) does nothing. Permissions and owners are not kept.
- The Dolphin additions are for KDE Frameworks 5 (Plasma 5.27).

## Questions

**How is it different from `rclone mount`?** rclone is a command-line tool for dozens of cloud services, and the better choice for servers and scripts. AstraDrive only does Google Drive, but has an app, lets you pick files to keep offline, and uploads what you edited offline when you reconnect.

**Is it an alternative to Insync?** For Google Drive on Linux, yes, and it is free. Insync also does OneDrive and Dropbox, runs on Windows and macOS, and comes with support.

**Does it work on GNOME, or on Ubuntu 26.04?** It is a GTK app and its folder opens in any file manager, but it is made and tested on Ubuntu 24.04 with KDE. GNOME 50 [removed its own Google Drive support](https://astraedus.dev/blog/google-drive-gnome-50-ubuntu-26-04/).

**Why does Google ask me to sign in every 7 days?** Your Google client is still in *Testing*. [Publish it, or use Google's Personal mode](https://astraedus.dev/blog/google-oauth-refresh-token-expires-7-days/).

**Is it made by Google?** No. It is an independent project that uses Google's public Drive API.

More: [Google Drive clients for Linux compared](https://astraedus.dev/blog/google-drive-linux-clients-compared-2026/) · [Google Drive API gotchas](https://astraedus.dev/blog/google-drive-api-gotchas/)

## Credits

AstraDrive began as [NextGDrive](https://github.com/diegofaraujo/nextgdrive) 1.0.3 by **Diego Araujo**. It was the launchpad for this project: the layered design, the sign-in, the streaming folder and the translations started there. AstraDrive has since gone its own way, with offline editing, a rewritten upload path, the Dolphin integration, a new interface, and no Mirror mode. If you want packages for your distribution or two-way mirroring, have a look at the original. Thank you, Diego.

## License

[GPL-3.0-or-later](LICENSE), like the original. Copyright © 2026 Diego Araujo and NextGDrive contributors; changes © 2026 AstraDrive contributors.

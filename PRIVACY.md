# Privacy

AstraDrive is a program that runs on your computer and shows your Google Drive as a folder. It talks only to Google. Its authors run no server, and receive nothing from it: no files, no account details, no usage data, no crash reports.

## What it can access

When you sign in, Google asks you to let AstraDrive see and change the files in your Google Drive, and see your email address and name. It uses that access only to:

- list your files and folders, and download what you open or keep offline;
- upload what you save, and create, rename, move, trash and restore what you do so to in the folder;
- show which account is linked and how much storage it uses.

It does this only while it runs, for you, on your computer. Nobody else gets the data: it is not sold, shared, used for advertising, or used to train any model.

AstraDrive's use and transfer of information received from Google APIs adheres to the [Google API Services User Data Policy](https://developers.google.com/terms/api-services-user-data-policy), including the Limited Use requirements.

## What stays on your computer

| What | Where |
|---|---|
| The key that keeps you signed in | your system keyring (KWallet, GNOME Keyring) |
| Settings, and which accounts are linked | `~/.config/astradrive` |
| The list of what is in your Drive, recent activity, and changes not uploaded yet | `~/.local/share/astradrive` |
| Files you opened or keep offline | `~/.cache/astradrive` |

These folders are readable by your user only.

## Ending it

Unlink the account in AstraDrive: it deletes the key and the list of your files, and asks Google to withdraw its access. You can also withdraw access yourself at <https://myaccount.google.com/permissions>. Deleting the three folders above removes everything else. Files in your Google Drive are not affected.

Questions: open an [issue](https://github.com/Antimatter543/astradrive/issues).

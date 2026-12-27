# Privacy policy: Option Desk

Last updated: 27 December 2026

Option Desk is a private, self-hosted trading desk. Its owner runs it on their own servers for their own use. It is not
offered to the public. This page explains what it does with a Google account when the owner connects Google Drive for
backups.

## What it can access

Option Desk asks Google for one permission, `https://www.googleapis.com/auth/drive.file`. With it, the desk can see and
change only the files it created itself. It cannot see, change or delete anything else in the Drive.

It also reads how much storage space is left in the Drive, to check that a backup fits. It does not ask for your name,
email address, contacts, mail or calendar.

## What it does with that access

- It creates a folder named "Option Desk backups" and uploads backups of the desk to it.
- It lists those backups, downloads one when the owner asks to import it, and deletes old ones that are no longer needed.

Google user data is used for nothing else. It is not used for advertising, for profiling or to train models.

## Where data is kept

- **Backups** hold the desk's own data, such as its trades, settings and recorded prices. Each file in them is locked with
  AES-256 before it leaves the server, with a recovery key that the owner keeps.
- **The Google sign-in** (an access token) is kept in a private file on the owner's server. It is sent only to Google.

## Sharing

Google user data is not sold or shared with anyone. If the owner has set up Telegram, the desk also sends a small, locked
copy of its own data, and messages about how the backup went, to the owner's Telegram chat. The Google sign-in is never
part of that.

## Limited Use

Option Desk's use of information received from Google APIs adheres to the
[Google API Services User Data Policy](https://developers.google.com/terms/api-services-user-data-policy), including the
Limited Use requirements.

## Stopping access and deleting data

- In the desk: Settings, Backups, **Disconnect Google Drive**. This gives the access back to Google and removes the sign-in
  from the server.
- Or at Google: remove Option-desk at <https://myaccount.google.com/connections>.

Backups already in the Drive stay there until the owner deletes them.

## Contact

Questions: open an issue at <https://github.com/anand-808/stock_market_sim/issues>. Issues are public, so leave out
anything private.

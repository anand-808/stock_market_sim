# Daily backup and one-click import

Every evening at 9 PM server 1 packs both servers into one locked zip, reads the whole zip back, puts it in your Google
Drive and sends a small one to Telegram. Old recordings, which never change, go to Drive once in zips of their own. Settings, Backups shows the copies, and Import brings one back.

## What happens to the copies

- **Google Drive keeps 5.** A new copy is uploaded and compared with Google's own checksum of it. Only then is the oldest
  deleted, for good and not into Drive's bin, so its space is free at once. For a few minutes there are 6.
- **Old recordings are stored once.** Option minutes, footprints and quotes of past days are most of what the desk weighs
  (about 340 MB, and about 25 MB more each trading day). Each night the ones Drive doesn't have yet go up in one
  `OptionDesk-recordings-...zip`; the daily zip (about 70 to 85 MB) only names them. A recordings zip is deleted when none of
  the 5 copies needs it. If you delete one yourself, those recordings go up again the next night, as long as the servers
  still have them.
- So one daily zip by itself is the whole desk except the old recordings. Import on the page takes those from the servers,
  where they normally still are, and fetches only lost ones from Drive.
- Without Google Drive the zip on server 1 holds everything, recordings too.
- Back up now makes a copy like any other, so it also counts towards the 5.
- If an upload fails, no older copy is deleted, and Telegram says so.
- The desk sees and changes only files it made itself. Files you put in the folder are never counted or touched.
- The newest zip also stays on server 1, so importing it needs no download.

## What is in a zip

Both desk folders (`/opt/optionselling`, `/opt/engines`) with every database, setting, login, model, recorded price and the
program itself, plus the service files. Databases are copied in one moment while the desk runs. For a new server it also
holds the web address's set-up, the firewall and the key between the two servers.

Left out: Bharat's desk (`users/`), old release backups, and the brokers' instrument lists, which are downloaded again each
morning. The list is in `rust/crates/backup/src/plan.rs`; everything not named there goes in.

The zip is locked with AES-256 and your **recovery key**. 7-Zip opens it on any computer with that key.

## What an import does

1. Import on the page fetches the copy and checks every file and database in it. Nothing on the desk changes.
2. On your yes: both halves are laid beside the running desk, the desk stops, the files are swapped, and the open paper
   trades are counted against the backup's own list. Then server 2 starts, then server 1.
3. If any step fails, or a server restarts in the middle, both servers go back by themselves to how they were.
4. The desk from before the import stays for 7 days. Undo brings it back.

It refuses a zip that is damaged, that this desk didn't make, or while a real trade is open, and from 8 AM to 3:45 PM on
market days. Real orders are off after every import. The history of desk logins is never replaced by an old one.
After importing an older copy, the broker token in it is an old one too: the automatic login fetches a new one, or paste
today's.

## Set-up (once)

1. From the laptop, outside market hours:
   `S1=ubuntu@<server 1> S2=ubuntu@<server 2> SSH_OPTS="-i ~/.ssh/key" bash deploy/backup/deploy_backup.sh`
   The desk and the engines keep running. Then the usual deploy of the desk's program, whose restart shows the card.
2. Yours, about 10 minutes, on the page (Settings, Backups lists the same steps with links):
   - Google Cloud: a project named Option Desk (free, no card), the Google Drive API switched on.
   - Google Auth Platform: External, and under Audience **Publish app**. Left in testing, Google ends the access after 7 days.
   - Clients: one of the type "TVs and Limited Input devices". Paste its ID and secret on the page, press Get a code, and
     type the code on Google's page.
   - Show the recovery key (it asks for the desk's password) and keep it in a password manager or on paper.
3. Back up now, for the first copy.

## Look and undo

- On server 1: `sudo /usr/local/lib/optiondesk-backup/optiondesk-backup backup look` (what a backup would hold), `... status`,
  `journalctl -u optiondesk-backup -u optiondesk-backup-ask --since today`.
- Any computer with the desk's program can check a zip: `optionselling-rs backup check FILE.zip`.
- Off: on each server `sudo bash /usr/local/lib/optiondesk-backup/install_backup.sh off`. Copies, key and login stay.

## Both servers lost

`deploy/backup/new_servers.sh` puts the desk back on two new, empty servers from the Drive folder (one daily zip and all
the recordings zips) and the recovery key; its first lines say how. It runs from the laptop, so that the key never travels over an open web page. Afterwards point the web
address at the new server 1 and connect Google Drive again.

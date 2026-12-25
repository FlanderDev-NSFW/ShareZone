# Changelog

## Unreleased

- **Desktop: no more accounts.** You start with a name and twelve recovery words instead of an invite and a password. You add people and your own devices with a link or QR code and compare a number; the server learns neither names nor zones nor who is in them. New: people who can only look, "Stop sharing" for a single file, sharing while the server is away (the others hear of it later), an option to hide your IP address from others, and getting back in with the recovery words after losing all devices.
  - **Existing zones don't carry over.** Set them up again and invite people and devices anew. The old data stays on the disk (`state.db`), but this version doesn't use it.
  - It can't share with Android yet, which still uses accounts.
  - The server has to be updated first; older ones don't have what this needs.
- **Desktop and Android:** the files of a zone are a list now: preview, name, size, where it is from, how long it stays, and a button to download or open it.
- **Desktop and Android:** clicking a file opens a gallery: turn with a swipe or the arrow keys, zoom, details, download and open from there. Files that are on the device show in full, others as their small preview.
- **Desktop and Android:** light and dark colors, following the system unless you choose one in the settings.
- **Android:** a Settings screen with colors, sending rules and the setup check, which used to be under Devices.
- **Server that only passes data on:** with `SZ_LISTS=devices` in `.env` the server no longer stores the (encrypted) file lists, requests or device addresses, and erases what it has. The devices keep signed lists and swap them directly, also on behalf of devices that are offline. The default is unchanged. Before switching, update all devices; one of them should always be on. See the README and DESIGN.md §14.
- **Server setup:** `compose.yaml` changes: it passes `SZ_LISTS` on, and ntfy keeps undelivered wake-ups in memory instead of in a file. `deploy.sh` keeps your other settings in `.env`.
- **CLI: no more accounts**, as on the desktop. `sharezone-cli join <link>` makes a machine another device of yours; `setup` starts as a new person. Also new: `invite`, `confirm`, `people`, `role`, `remove`, `leave`, `share`, `unshare`, `files`, `get`, `requests`, `settings` and `forget-everything`; the terminal UI can do the same. Commands work while the service runs. `login` and `approve` are gone.
  - **Existing zones don't carry over.** After the update, the service waits until the machine is set up again. Watched folders, the server and the setting for requests are kept; `sharezone-cli folders take-over <zone>` chooses the new zone for the folders. See `crates/sharezone-cli/README.md`.
  - If nobody watches the machine, `sharezone-cli settings requests always` lets the people in its zones get files without an answer from there. As before, only your own devices can by default.
- **CLI:** the service syncs as soon as there is news instead of only every 30 seconds, and stops cleanly when systemd ends it.
- **Android:** closing the app now also closes its connection to the server right away.
- **Server:** deleting a file now also removes the encrypted copy of its details (name, size) that stayed in the server's event log for up to 30 days. Existing copies are erased from the database at the first start.

## 0.6.1

- **CLI:** a file in a watched folder is shared only once it has stopped changing for two minutes, and temporary download names (`.part`, `.!qB`, `.crdownload` and similar) are skipped. Without this, a folder that a downloader writes into could share half-finished files.

## 0.6.0

- **Updates:** the CLI (`sharezone-cli update`, and `u` on its Overview), the Linux desktop app (`sharezone --update-check` / `--update`, and a check at start) and the Android app (a daily check that notifies you and opens the system installer) check the GitHub release and install only a file whose SHA256 matches `SHA256SUMS`. The server gets `deploy/check-update.sh`, which only reports; updating it stays a deliberate step. See DESIGN.md §13.

## 0.5.0

- **New: `sharezone-cli`**, a command-line device for machines without a screen. Without arguments it opens a terminal UI. It shares new files from watched folders and can run as its own systemd user service. See `crates/sharezone-cli/README.md`.
- The apps and the server are unchanged.

## 0.4.2

Only the server changes; the apps are the same as 0.4.1.

- **Server:** comes as a finished Docker image for ARM and PC processors, `ghcr.io/flanderdev-nsfw/sharezone-server`. The server archive now holds just the setup around it.
- **Server:** restarts take a second instead of ten.

Updating a server set up from the 0.4.1 archive: use the new `compose.yaml` and `.env`, put your own push name back in, and run `docker compose up -d`. Your data stays.

## 0.4.1

The first public release, under the GNU AGPL 3.0.

- **Start over without any device left:** after signing out of your only device you can sign in again. Others in your zones are asked to compare your account fingerprint first. For a lost device, whoever runs the server runs `sharezone-server reset-devices <username>`.
- **Windows:** the desktop app for Windows 10 and 11 (64-bit), with an installer. Tested under Wine only so far.
- **Android:** if the server can't be reached at start, the app says so and keeps trying, instead of showing the sign-in form.
- **Android:** "Is this really …?" appears right away when someone starts over, not only after the next sync.
- **Android:** "stay connected" no longer freezes the app.
- **Server:** someone added to a zone in the moment their app connects gets its live updates right away, not only after half a minute.
- **Android and desktop:** signing out asks first, warns on your only device, and explains what happens when the server can't be reached.
- **Linux:** start at login works from the first sign-in on; a file renamed right after it appeared is no longer missed.

Update the server and all apps in a zone together: older apps refuse people who started over.

## 0.4.0

- File transfers between devices, directly or through the relay, on Android and Linux.

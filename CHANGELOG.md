# Changelog

## Unreleased

- **Android:** ShareZone has its own icon, also for notifications and for icons in the colors of the wallpaper.
- **Security:** newer versions of the libraries for keys and for encrypting push messages. The old ones had published warnings: one about calculations whose duration could give away something about a key (used once per wake-up of a phone, with a new key each time), one about a kind of build that ShareZone doesn't use. Nothing else changes; devices with 0.8.0 and this version share as before.

## 0.8.0

**Update all devices and the server together.** Zones, people and settings stay.

- **New recovery words:** if you lost yours, make new ones in the settings (`sharezone-cli phrase new`). They work in all zones you're in. Your other devices ask whether that was you; "no" also removes the device that made them. The old words go on working for whoever has them.
- **No server is suggested any more.** When you make a zone, the app asks for the address of a server that you or someone you know runs. The README says how to set one up.
- **A member can't block a zone any more** by filling up its mailbox: changes in who is in the zone still get around, and an hour later there is a new mailbox.
- **Copied data** (the app's folder on a second computer, for example) is noticed: the copy goes on as a device of its own instead of getting in the other one's way.
- **Later versions:** from now on, an app that is too old for a zone says so instead of getting it wrong.
- **Fixed:** someone who left a zone while the server was away could stay in the others' lists.
- **Server:** limits for what one network address may leave, request and keep open. The relay now asks for the access code, too.
- **Server setup:** all settings are in `.env`, explained in `.env.example`, and `compose.yaml` needn't be changed any more. It can also run directly on the internet, with its own certificate. The versions of all parts are fixed.
  - **If you run a server:** take all files from the new archive. The push server only starts with `COMPOSE_PROFILES=push` and `SZ_PUSH_URL=https://<its name>` in `.env`; that name used to be in `compose.yaml`.

## 0.7.0

- **No more accounts, in all apps.** You start with a name and twelve recovery words instead of an invite and a password. You add people and your own devices with a link or QR code and compare a number; the server learns neither names nor zones nor who is in them. New: people who can only look, "Stop sharing" for a single file, sharing while the server is away (the others hear of it later), an option to hide your IP address from others, and getting back in with the recovery words after losing all devices.
  - **Existing zones don't carry over.** Set them up again and invite people and devices anew. The old data stays on the device (`state.db`), but this version doesn't use it.
  - **All devices and the server have to be updated together:** this version can't share with older ones.
- **Server:** it only passes sealed messages on and keeps them in memory: no accounts, no database, nothing on disk, nothing to back up. With `SZ_ACCESS_CODE` in `.env` only those with the code can use it; the code is part of the server's address, `https://example.org/<code>`, and links carry it along. Without one, whoever knows the address can.
  - `SZ_DB`, `SZ_PUSH_REWRITE`, `SZ_ACK_TIMEOUT_MS`, `SZ_SETUP_INVITE_FILE` and the command `reset-devices` are gone; take the new `compose.yaml` and `Caddyfile`. The old volume `server-data` isn't used any more and isn't deleted either.
- **Android:** tapping a ShareZone link, or scanning its code with the camera app, opens ShareZone. It always asks before joining. Each zone gets its own address from the push app (ntfy), and a new one when someone leaves; wake-ups no longer go through ShareZone's server.
- **Desktop and Android:** the files of a zone are a list now: preview, name, size, where it is from, how long it stays, and a button to download or open it.
- **Desktop and Android:** clicking a file opens a gallery: turn with a swipe or the arrow keys, zoom, details, download and open from there. Files that are on the device show in full, others as their small preview.
- **Desktop and Android:** light and dark colors, following the system unless you choose one in the settings.
- **Android:** a Settings screen with colors, sending rules and the setup check, which used to be under Devices.
- **CLI:** `sharezone-cli join <link>` makes a machine another device of yours; `setup` starts as a new person. Also new: `invite`, `confirm`, `people`, `role`, `remove`, `leave`, `share`, `unshare`, `files`, `get`, `requests`, `settings` and `forget-everything`; the terminal UI can do the same. Commands work while the service runs. `login` and `approve` are gone.
  - After the update, the service waits until the machine is set up again. Watched folders, the server and the setting for requests are kept; `sharezone-cli folders take-over <zone>` chooses the new zone for the folders. See `crates/sharezone-cli/README.md`.
  - If nobody watches the machine, `sharezone-cli settings requests always` lets the people in its zones get files without an answer from there. As before, only your own devices can by default.
- **CLI:** the service syncs as soon as there is news instead of only every 30 seconds, and stops cleanly when systemd ends it.
- **Android:** closing the app now also closes its connection to the server right away.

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

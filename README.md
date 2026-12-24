# ShareZone

Share recent photos, videos, screenshots and downloads between your own devices and with people you trust, without sending them anywhere first.

Every device notices new files by itself and lists them in your **zones**. Anyone in a zone sees the list and can fetch a file, which then goes straight from device to device. A server you run yourself introduces the devices to each other; it can't read file contents, names or previews.

- **Android** 10 and later, **Linux** (x86_64, Wayland or X11), **Windows** 10 and 11 (64-bit)
- End-to-end encrypted, with keys that never leave the devices
- Direct connections at home and on the road; a relay on your server only when nothing else works
- No accounts anywhere else, no tracking, no cloud storage

> **Early days.** One person builds and uses this. Nobody has audited the cryptography, and the Windows app has only been tested under Wine. Don't make it the only copy of anything.

## Install

Everything is on the [releases page](https://github.com/FlanderDev-NSFW/ShareZone/releases/latest), with checksums in `SHA256SUMS`.

| | File | Then |
|---|---|---|
| Android | `ShareZone-<version>.apk` | Open it on the phone (64-bit ARM). For requests while the app is closed, also install [ntfy](https://ntfy.sh). |
| Linux | `ShareZone-<version>-linux-x86_64.tar.gz` | Unpack, run `tools/install-desktop.sh` (no root needed). |
| Windows | `ShareZone-Setup-<version>.exe` | Run it. It isn't signed, so Windows warns first. |
| Server | `sharezone-server-<version>.tar.gz`, or the image `ghcr.io/flanderdev-nsfw/sharezone-server` | See below. |

The apps suggest the author's own server, which only people with an invite can use. Enter the address of yours instead.

## Run your own server

You need a 64-bit Linux machine with Docker, such as a Raspberry Pi 4 or 5 or any PC, and two public HTTPS names that lead to it, for example through a Cloudflare tunnel:

| Name (example) | Goes to | For |
|---|---|---|
| `sharezone.example.org` | `127.0.0.1:62549` | Server and relay |
| `push.example.org` | `127.0.0.1:62550` | Waking phones (ntfy) |

1. Unpack the server archive and replace `push.flander.dev` with your own name in both places in `compose.yaml`.
2. Run `sudo docker compose up -d` there, or `SZ_DEPLOY_HOST=<ssh host> ./deploy.sh` from another computer.
3. The first start writes a one-time invite for the administrator to the log: `sudo docker compose logs server`. Use it in an app under "I have an invite".
4. On phones, set your push name as the default server in the ntfy app.

Back up the Docker volume `server-data`. If someone has lost all their devices, `sudo docker compose exec server sharezone-server reset-devices <username>` lets them sign in again.

The server never stores files, but by default it keeps the encrypted lists of what is shared. With `SZ_LISTS=devices` in `.env` it only passes data on and the devices keep the lists. For that, all apps have to be 0.7 or newer, and one device should always be on, such as a PC or a machine with `sharezone-cli`; otherwise devices only hear of new files while they are online together. The switch erases the stored lists, but not your backups of them. See [docs/DESIGN.md §14](docs/DESIGN.md).

To update, change the version in `.env` and run `sudo docker compose up -d` again. The changelog says when `compose.yaml` changes too.

## Build and contribute

Rust workspace with a Kotlin app: `crates/` (protocol, cryptography, core, server, Android bindings), `desktop/` (GPUI), `android/` (Compose). `cargo test` runs the tests; the scripts in `tools/` build each product. How it works and why is in [docs/DESIGN.md](docs/DESIGN.md), what changed in [CHANGELOG.md](CHANGELOG.md).

Found a security problem? Please open an issue that only asks for a private contact, without the details.

## License

[GNU AGPL 3.0](LICENSE). If you change ShareZone and let others use it, even just over a network, you have to offer them your source code.

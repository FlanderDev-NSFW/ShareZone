# ShareZone

Share recent photos, videos, screenshots and downloads between your own devices and with people you trust, without sending them anywhere first.

Every device notices new files by itself and lists them in your **zones**. Anyone in a zone sees the list and can fetch a file, which then goes straight from device to device. A small server, yours or someone else's, passes sealed messages between the devices; it can't read them and doesn't know who you are or whom you share with.

- **Android** 10 and later, **Linux** (x86_64, Wayland or X11), **Windows** 10 and 11 (64-bit)
- End-to-end encrypted, with keys that never leave the devices
- Direct connections at home and on the road; a relay on your server only when nothing else works
- No accounts, no tracking, no cloud storage: you start with a name, and nobody but the people in your zones ever sees it

> **Early days.** One person builds and uses this. Nobody has audited the cryptography, and the Windows app has only been tested under Wine. Don't make it the only copy of anything.

## Install

Everything is on the [releases page](https://github.com/FlanderDev-NSFW/ShareZone/releases/latest), with checksums in `SHA256SUMS`.

| | File | Then |
|---|---|---|
| Android | `ShareZone-<version>.apk` | Open it on the phone (64-bit ARM). For requests while the app is closed, also install [ntfy](https://ntfy.sh). |
| Linux | `ShareZone-<version>-linux-x86_64.tar.gz` | Unpack, run `tools/install-desktop.sh` (no root needed). |
| Windows | `ShareZone-Setup-<version>.exe` | Run it. It isn't signed, so Windows warns first. |
| Server | `sharezone-server-<version>.tar.gz`, or the image `ghcr.io/flanderdev-nsfw/sharezone-server` | See below. |

The apps suggest the author's own server, which only works with an access code. Enter the address of yours instead.

## Run your own server

You need a 64-bit Linux machine with Docker, such as a Raspberry Pi 4 or 5 or any PC, and two public HTTPS names that lead to it, for example through a Cloudflare tunnel:

| Name (example) | Goes to | For |
|---|---|---|
| `sharezone.example.org` | `127.0.0.1:62549` | Server and relay |
| `push.example.org` | `127.0.0.1:62550` | Waking phones (ntfy) |

1. Unpack the server archive and replace `push.flander.dev` with your own name in `compose.yaml`.
2. Without more, whoever knows the address can use the server for their own zones. To keep it to yourself, write `SZ_ACCESS_CODE=<12 to 64 letters and digits>` into `.env`.
3. Run `sudo docker compose up -d` there, or `SZ_DEPLOY_HOST=<ssh host> ./deploy.sh` from another computer.
4. Make a zone in the app with your server's address, `https://sharezone.example.org`, or `https://sharezone.example.org/<code>` if it has one. People you invite don't have to type anything: the link has it all.
5. On phones, set your push name as the default server in the ntfy app.

There is nothing to back up: the server knows no people, devices or zones, and keeps only sealed messages in memory for devices that are away. If it starts again, the devices put back what is missing. The zones are on the devices, so what you should keep safe are your twelve recovery words.

To update, change the version in `.env` and run `sudo docker compose up -d` again. The changelog says when `compose.yaml` or `Caddyfile` change too; after that, also run `sudo docker compose restart caddy`.

## Build and contribute

Rust workspace with a Kotlin app: `crates/` (protocol, cryptography, core, server, Android bindings), `desktop/` (GPUI), `android/` (Compose). `cargo test` runs the tests; the scripts in `tools/` build each product. How it works and why is in [docs/DESIGN.md](docs/DESIGN.md), what changed in [CHANGELOG.md](CHANGELOG.md).

Found a security problem? Please open an issue that only asks for a private contact, without the details.

## License

[GNU AGPL 3.0](LICENSE). If you change ShareZone and let others use it, even just over a network, you have to offer them your source code.

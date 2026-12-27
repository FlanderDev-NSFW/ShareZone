# ShareZone

Share recent photos, videos, screenshots and downloads between your own devices and with people you trust, without sending them anywhere first.

Every device notices new files by itself and lists them in your **zones**. Anyone in a zone sees the list and can fetch a file, which then goes straight from device to device. A small server, yours or someone else's, passes sealed messages between the devices; it can't read them and doesn't know who you are or whom you share with.

- **Android** 10 and later, **Linux** (x86_64, Wayland or X11), **Windows** 10 and 11 (64-bit)
- End-to-end encrypted, with keys that never leave the devices
- Direct connections at home and on the road; a relay on your server only when nothing else works
- No accounts, no tracking, no cloud storage: you start with a name, and nobody but the people in your zones ever sees it

<p align="center">
  <img src="docs/images/desktop.png" alt="The desktop app: the files of the zone “Family”, each with a preview, its name, size and the device it is from" width="66%">
  <img src="docs/images/android.png" alt="The Android app with the same kind of list" width="25%">
</p>

> **Early days.** One person builds and uses this. Nobody has audited the cryptography, and the Windows app has only been tested under Wine. Don't make it the only copy of anything.

## Install

Everything is on the [releases page](https://github.com/FlanderDev-NSFW/ShareZone/releases/latest), with checksums in `SHA256SUMS`.

| | File | Then |
|---|---|---|
| Android | `ShareZone-<version>.apk` | Open it on the phone (64-bit ARM). For requests while the app is closed, also install [ntfy](https://ntfy.sh). |
| Linux | `ShareZone-<version>-linux-x86_64.tar.gz` | Unpack, run `tools/install-desktop.sh` (no root needed). |
| Windows | `ShareZone-Setup-<version>.exe` | Run it. It isn't signed, so Windows warns first. |
| No screen (Linux) | `sharezone-cli-<version>-linux-x86_64.tar.gz` or `…-linux-aarch64.tar.gz` | Unpack, put `sharezone-cli` in your `PATH`. See [below](#without-a-screen). |
| Server | `sharezone-server-<version>.tar.gz`, or the image `ghcr.io/flanderdev-nsfw/sharezone-server` | See below. |

Someone has to run a server: you, or someone you know. The apps ask for its address when you make a zone; whoever you invite gets it with the link.

## Without a screen

`sharezone-cli` is ShareZone for a home server, a Raspberry Pi or anything else you reach over ssh. It shares what appears in the folders you choose and can fetch files from your zones. (It has nothing to do with the server below; both can run on the same machine.)

![The terminal UI of sharezone-cli with the files of a zone](docs/images/cli.png)

To add a machine to your zones, choose "Invite" in one of the apps, then "A device of mine", and open the link there:

```bash
sharezone-cli join '<link>'                  # shows a number; compare it with the other device
sharezone-cli folders add ~/Pictures Family  # new files in there are shared with the zone "Family"
sharezone-cli service install                # goes on in the background, also after a restart
```

Without arguments it opens the terminal UI above. Everything works as a command, too: `files`, `get`, `share`, `invite`, `status` and [more](crates/sharezone-cli/README.md).

## Your own server

You need a 64-bit Linux machine that is always on, such as a Raspberry Pi 4 or 5 or any PC, with Docker (Compose 2.24 or newer), and a name on the internet that leads to it. The server needs little: some hundred MB of memory, and no disk space for data.

1. Unpack the server archive on that machine and copy `.env.example` to `.env`. All settings are explained in there.
2. **Who may use it:** set `SZ_ACCESS_CODE`, unless everyone who finds the address may use your server for their own zones.
3. **How it is reached,** one of these:
   - **You already have a tunnel** (Cloudflare or similar) **or a web server** with https there: let it pass your name, for example `share.example.org`, on to `127.0.0.1:62549`. WebSockets have to be allowed.
   - **The machine is reached directly** (ports 80 and 443 lead to it, and nothing else uses them): set `COMPOSE_FILE` and `SZ_HOST` in `.env`. The certificate comes by itself.
4. `sudo docker compose up -d`
5. Make a zone in the app with the address `https://share.example.org/<your access code>`, or without the last part if there is no code.

**Phones:** Android only lets ShareZone wake up in the background with the help of a push app such as [ntfy](https://ntfy.sh). That works with ntfy's public server, which then sees when a phone is woken, but not why. For a push server of your own, set `COMPOSE_PROFILES` and `SZ_PUSH_URL` in `.env`, let that second name lead to `127.0.0.1:62550`, and choose it as the default server in the ntfy app.

There is nothing to back up: the server knows no people, devices or zones, and keeps only sealed messages in memory for devices that are away. If it starts again, the devices put back what is missing. The zones are on the devices, so what you should keep safe are your twelve recovery words.

To update, unpack the new archive over the old one, set the new `SZ_VERSION` in `.env`, and run `sudo docker compose up -d && sudo docker compose restart caddy relay`. From another computer, `SZ_DEPLOY_HOST=<ssh host> ./deploy.sh` does all that. The changelog says if there is more to do.

## Build and contribute

Rust workspace with a Kotlin app: `crates/` (protocol, cryptography, core, server, Android bindings), `desktop/` (GPUI), `android/` (Compose). `cargo test` runs the tests; the scripts in `tools/` build each product. How it works and why is in [docs/DESIGN.md](docs/DESIGN.md), what changed in [CHANGELOG.md](CHANGELOG.md).

Found a security problem? Please open an issue that only asks for a private contact, without the details.

## License

[GNU AGPL 3.0](LICENSE). If you change ShareZone and let others use it, even just over a network, you have to offer them your source code.

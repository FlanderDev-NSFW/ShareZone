# sharezone-cli

ShareZone for a machine without a screen. Without arguments it opens a terminal UI; everything also works as a command, over plain ssh. It can run as its own background service (systemd user unit on Linux). It never manages the ShareZone server.

## Setting up

There are no accounts. A machine is either another device of someone, or a new person.

**Another device of yours** (the usual case). On your phone or PC, open a zone, choose to invite, and pick "A device of mine". With a second `sharezone-cli`: `sharezone-cli invite <zone> --as device`. Then on the new machine:

```bash
sharezone-cli join '<link>' --device my-box    # shows a number; confirm it on the other device
```

It gets all your zones. A recovery phrase isn't needed.

**A new person:**

```bash
sharezone-cli setup --name Anna --device my-box        # prints twelve recovery words, once: write them down
sharezone-cli zones create Home --server https://your.server
sharezone-cli invite Home --as member                  # prints a link and a QR code, then waits and asks
```

**After losing all devices:** someone in your zone runs `sharezone-cli invite <zone> --as recover` (or does the same in an app), and you run `sharezone-cli join '<link>' --name Anna`. It asks for the twelve words, or reads them from standard input.

**After losing only the twelve words:** `sharezone-cli phrase new` prints new ones for all your zones. Your other devices ask whether that was you; `phrase accept` and `phrase refuse` answer such a question here.

**The service:**

```bash
sharezone-cli folders add ~/Pictures Home       # files added there from now on are shared
sharezone-cli service install                   # run in the background, also after a reboot (see the hint for linger)
sharezone-cli service logs
sharezone-cli status                            # who you are here, zones, folders, and what's wrong
```

The service can be installed before anything is set up; it waits.

## Things to know

- **Watched folders:** files that are there already when a folder is added are not shared, only new ones. A new file is shared once it hasn't changed for two minutes. Temporary names (`.part`, `.crdownload` and similar) are skipped. A deleted file is taken off the list.
- **When someone wants a file from here:** your own devices get it without asking. For everyone else someone has to say yes, in the terminal UI or with `sharezone-cli requests`, within two minutes. On a machine that nobody watches, use `sharezone-cli settings requests always`: everyone in a zone then gets the files that this machine shares there.
- **Inviting:** compare the number with the other side before you confirm; that is what keeps a stranger who got hold of the link out. In scripts: `invite … --detach` prints only the link, `invitations` shows who opened it, and `confirm <number>` lets them in. The number has to come from the other side. `--detach` needs the service. Open invitations end when the service restarts.
- **Only one program has the zones open.** While the service runs, commands and the terminal UI go through it (a socket in the data folder, for your user only). Otherwise they open the zones themselves, and files are handed out only while the terminal UI is open. After an update the service has to be restarted; `update` does that.
- **Where things are:** `~/.local/share/sharezone-cli`, readable for your user only. There is no keyring, so the keys are as safe as that folder. Files that you get land in its `downloads` folder.
- `SHAREZONE_CLI_HOME=<dir>` keeps everything in one folder and leaves systemd alone, for tests.

## Coming from 0.6 or older

Those versions had accounts, and their zones don't carry over. Watched folders, the server address and the setting for requests do.

1. Update the server and the other devices first, and set the zones up there.
2. `sharezone-cli update`. The service goes on running and waits.
3. `sharezone-cli join '<link>'` with a link for a device of yours (or `setup`, see above).
4. `sharezone-cli folders take-over <zone>`: from now on, new files in the folders from before are shared with that zone. Files already in them are not.
5. `sharezone-cli status`.

The old data stays where it is: `state.db` and `seen.json` in the data folder, `~/.config/sharezone-cli/config.json`. Only the last is read, once, for the settings above. Delete it by hand when you don't need the old version any more.

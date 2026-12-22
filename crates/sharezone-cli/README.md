# sharezone-cli

ShareZone for a machine without a screen. Without arguments it opens a terminal UI; it can also run as its own background service (systemd user unit on Linux). It never manages the ShareZone server.

```bash
sharezone-cli                                   # terminal UI
printf '%s' "$PASSWORD" | sharezone-cli login --server https://your.server --user me --name my-box
sharezone-cli folders add ~/Pictures <zone-id>  # files added there from now on are shared
sharezone-cli service install                   # run in the background, also after a reboot (see the hint for linger)
sharezone-cli service logs
```

Files already in a watched folder when it is added are not shared; only new files are. Device data lives in `~/.local/share/sharezone-cli` (owner-only permissions, no keyring). Set `SHAREZONE_CLI_HOME=<dir>` to keep everything in one folder and skip systemd, for tests.

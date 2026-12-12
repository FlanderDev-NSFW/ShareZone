#!/usr/bin/env bash
# push-test.sh LABEL [--plain]  — send one Web Push to the spike app and print what the app logged.
# Run from Git Bash on Windows (adb on PATH). Phone state (doze/bucket/exemption) is set by the caller.
export MSYS_NO_PATHCONV=1
LABEL="$1"; shift
N=$(adb shell run-as dev.sharezone.spike cat files/spike.log | wc -l)
wsl.exe -d archlinux -- bash -lc "~/opt/zigvenv/bin/python /mnt/d/Repos/ShareZone/spikes/tools/webpush_send.py /mnt/d/Repos/ShareZone/spikes/.endpoint.json '$LABEL' $*" | tail -1
sleep "${WAIT:-20}"
echo "== $LABEL"
adb shell run-as dev.sharezone.spike cat files/spike.log | tail -n +"$((N + 1))" | grep -E "\] (D:|app:)" | cut -c1-230

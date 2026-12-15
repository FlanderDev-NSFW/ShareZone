#!/usr/bin/env python3
"""Print the notices of the libraries in the released programs (THIRD-PARTY-NOTICES.txt).

Takes every crate in Cargo.lock's graph, build and test helpers included: a few too many rather
than one too few. Identical texts are printed once.
Usage: tools/third-party.py > THIRD-PARTY-NOTICES.txt
"""
import json
import pathlib
import subprocess

ROOT = pathlib.Path(__file__).resolve().parent.parent
# Not crates: libraries of the Android app (android/app/build.gradle.kts).
ANDROID = [
    ("AndroidX, Jetpack Compose, Material 3, WorkManager", "Apache-2.0", "The Android Open Source Project"),
    ("Kotlin, kotlinx.coroutines", "Apache-2.0", "JetBrains s.r.o. and contributors"),
    ("Java Native Access (JNA)", "Apache-2.0 OR LGPL-2.1-or-later", "Timothy Wall and contributors"),
    ("UnifiedPush connector", "Apache-2.0", "UnifiedPush contributors"),
    ("ZXing, ZXing Android Embedded", "Apache-2.0", "ZXing authors, Journey Mobile"),
]

meta = json.loads(subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked"],
                                 cwd=ROOT, check=True, capture_output=True, text=True).stdout)
texts = {}
bare = []
for p in sorted((p for p in meta["packages"] if p["source"]), key=lambda p: (p["name"], p["version"])):
    folder = pathlib.Path(p["manifest_path"]).parent
    label = f'{p["name"]} {p["version"]} ({p["license"] or "see text"})'
    files = {f for f in folder.iterdir()
             if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT", "UNLICENSE"))
             and f.suffix not in (".rs", ".toml", ".json")}
    if p["license_file"] and (folder / p["license_file"]).is_file():
        files.add((folder / p["license_file"]).resolve())
    if not files:
        bare.append(f'{label}, {", ".join(p["authors"]) or p["repository"] or "crates.io"}')
    for f in sorted(files):
        text = f.read_text(encoding="utf-8", errors="replace").strip()
        texts.setdefault(" ".join(text.split()), (text, []))[1].append(label)

line = "=" * 80
print("ShareZone is licensed under the GNU AGPL 3.0 (see LICENSE). It contains the libraries below,")
print("each under its own license.\n")
print("Android app only:")
for name, lic, who in ANDROID:
    print(f"  {name}: {lic}, Copyright {who}")
print("\nCrates that name a license but come without its text:")
for b in bare:
    print(f"  {b}")
for text, users in texts.values():
    print(f"\n{line}\n" + "\n".join(dict.fromkeys(users)) + f"\n{line}\n\n{text}")

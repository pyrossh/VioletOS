#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-or-later
# VioletOS for the Google Pixel 10a in a window on this Mac: opens the app beside this script. No phone is involved.
# A click is a finger. P is the power key, the arrows up and down (or + and -) are the volume keys, H plugs headphones in.
# Wi-Fi: VIOLET LAB and GUEST WIFI are open, VIOLET HOME's password is violet-home. All of them lead to the Mac's internet.
# What the phone saves is in data/disk. Put the folder data away, with the window closed, and the phone is new again.
# VIOLET_* and PIXEL_* variables are passed on (targets/pixel-10a/emulator/README.md).
app="$(cd "$(dirname "$0")" && pwd)/VioletOS Pixel 10a.app"
words=()
while IFS= read -r v; do words+=(--env "$v"); done < <(env | grep -E '^(VIOLET|PIXEL)_')
[ -n "$PIXEL_QUIET" ] && exec open -g "${words[@]}" "$app"
open ${words[@]+"${words[@]}"} "$app" || exit
sleep 1.5  # the window may have come up behind this terminal: once more, and it is in front
exec open "$app"

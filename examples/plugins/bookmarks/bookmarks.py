#!/usr/bin/env python3
"""Example hyprbeam plugin: search and open Firefox/Chromium-style bookmarks
from a plain text file (one `title<TAB>url` per line).

Install:
  mkdir -p ~/.config/hyprbeam/plugins/bookmarks
  cp examples/plugins/bookmarks/* ~/.config/hyprbeam/plugins/bookmarks/
  hyprbeam reload
"""

import json
import os
import subprocess
import sys

FILE = os.path.expanduser(os.environ.get("BOOKMARKS_FILE", "~/.config/hyprbeam/bookmarks.tsv"))


def load():
    try:
        with open(FILE) as f:
            rows = [l.rstrip("\n").split("\t", 1) for l in f if "\t" in l]
    except FileNotFoundError:
        rows = [["hyprbeam on GitHub", "https://github.com/sortedcord/hyprbeam"]]
    return {url: title for title, url in rows}


def reply(msg):
    sys.stdout.write(json.dumps(msg) + "\n")
    sys.stdout.flush()


bookmarks = load()

for line in sys.stdin:
    req = json.loads(line)
    rid = req["id"]
    if req["type"] == "query":
        q = req["text"].lower()
        items = [
            # No `score`: hyprbeamd fuzzy-ranks titles itself.
            {"key": url, "title": title, "subtitle": url, "icon": "bookmarks",
             "actions": [{"id": "copy", "title": "Copy URL"}]}
            for url, title in bookmarks.items()
            if all(w in (title + " " + url).lower() for w in q.split())
        ]
        reply({"type": "results", "id": rid, "items": items[:50]})
    elif req["type"] == "activate":
        cmd = ["wl-copy", "--", req["key"]] if req.get("action") == "copy" else ["xdg-open", req["key"]]
        subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, start_new_session=True)
        reply({"type": "ok", "id": rid})
    else:
        reply({"type": "error", "id": rid, "message": f"unknown request {req['type']}"})

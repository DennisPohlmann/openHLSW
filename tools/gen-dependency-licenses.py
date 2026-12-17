#!/usr/bin/env python3
"""Writes assets/DEPENDENCIES.tsv: every crate in Cargo.lock with its version, licence and
home page, shown under "? -> License". Run from the repository root after changing
dependencies (a test fails while the file and Cargo.lock disagree)."""
import json, subprocess

meta = json.loads(subprocess.run(
    ["cargo", "metadata", "--format-version", "1", "--locked"],
    check=True, capture_output=True, text=True).stdout)
root = {p for p in meta["workspace_members"]}
rows = sorted(
    (p["name"], p["version"], p.get("license") or "see its license file",
     p.get("repository") or p.get("homepage") or "")
    for p in meta["packages"] if p["id"] not in root)
with open("assets/DEPENDENCIES.tsv", "w", encoding="utf-8") as f:
    f.write("# Crate\tVersion\tLicense\tSource\n")
    for row in rows:
        f.write("\t".join(row) + "\n")
print(len(rows), "crates")

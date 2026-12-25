"""Pack a source tree as .tar.gz: python -I pack_source.py <tree> <out.tar.gz>

Everything but git's own data and Meson's packagecache (the archives it has unpacked already).
Windows' tar.exe crashes on this tree.
"""
import os
import pathlib
import sys
import tarfile

LEFT_OUT = {".git", "packagecache"}
tree, out = pathlib.Path(sys.argv[1]).resolve(), sys.argv[2]
# paths in it can be longer than Windows' usual 260 characters
start = ("\\\\?\\" if os.name == "nt" else "") + str(tree)


def keep(member):
    return None if member.name.rsplit("/", 1)[-1] in LEFT_OUT else member


with tarfile.open(out, "w:gz", format=tarfile.PAX_FORMAT) as tar:
    tar.add(start, arcname=tree.name, filter=keep)


def count(folder):
    n = 0
    for entry in os.scandir(folder):
        if entry.name in LEFT_OUT:
            continue
        n += count(entry.path) if entry.is_dir(follow_symlinks=False) else 1
    return n


# read back whole: every file of the tree is in it
with tarfile.open(out) as tar:
    packed = sum(not member.isdir() for member in tar)
if packed != count(start):
    sys.exit(f"{packed} files packed, the tree has {count(start)}")
print(f"{packed} files packed")

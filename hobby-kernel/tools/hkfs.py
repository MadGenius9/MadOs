#!/usr/bin/env python3
"""hkfs disk images from the host: create, inspect and check them.

    python3 tools/hkfs.py mkfs IMAGE SIZE_KIB     create an empty filesystem
    python3 tools/hkfs.py ls IMAGE [PATH]         list a directory
    python3 tools/hkfs.py cat IMAGE PATH          print a file
    python3 tools/hkfs.py fsck IMAGE              check consistency (exit 1 if not)

This is a second, independent implementation of the format described in
src/hkfs.h, used to check what the kernel writes.
"""
from __future__ import annotations

import struct
import sys
from pathlib import Path

BLOCK = 512
MAGIC = 0x53464B48
VERSION = 1
INODE_SIZE = 64
INODES_PER_BLOCK = BLOCK // INODE_SIZE
NDIRECT = 12
NINDIRECT = BLOCK // 4
DIRENT = 32
NAME_MAX = 27
ROOT = 1
T_FREE, T_FILE, T_DIR = 0, 1, 2
SUPER_FMT = "<9I"
INODE_FMT = "<HHI12III"  # type, reserved, size, direct[12], indirect, pad


class Image:
    def __init__(self, path: str) -> None:
        self.data = bytearray(Path(path).read_bytes())
        if len(self.data) < BLOCK:
            raise SystemExit("image too small")
        (self.magic, self.version, self.blocks, self.inodes, self.bitmap_start, self.bitmap_blocks,
         self.inode_start, self.inode_blocks, self.data_start) = struct.unpack_from(SUPER_FMT, self.data, 0)
        if self.magic != MAGIC or self.version != VERSION:
            raise SystemExit("not an hkfs image (bad magic or version)")
        if self.blocks * BLOCK > len(self.data):
            raise SystemExit("superblock claims more blocks than the image has")

    def block(self, n: int) -> bytes:
        return bytes(self.data[n * BLOCK:(n + 1) * BLOCK])

    def used(self, n: int) -> bool:
        byte = self.data[(self.bitmap_start * BLOCK) + n // 8]
        return bool(byte & (1 << (n % 8)))

    def inode(self, ino: int) -> dict:
        off = (self.inode_start + ino // INODES_PER_BLOCK) * BLOCK + (ino % INODES_PER_BLOCK) * INODE_SIZE
        f = struct.unpack_from(INODE_FMT, self.data, off)
        return {"type": f[0], "size": f[2], "direct": list(f[3:15]), "indirect": f[15]}

    def indirect_table(self, ind: dict) -> list[int]:
        if not ind["indirect"]:
            return []
        return list(struct.unpack_from(f"<{NINDIRECT}I", self.data, ind["indirect"] * BLOCK))

    def pointers(self, ind: dict) -> list[int]:
        """Block pointer for each file block index (0 = hole)."""
        table = self.indirect_table(ind)
        return ind["direct"] + (table if table else [0] * NINDIRECT)

    def read(self, ino: int) -> bytes:
        ind = self.inode(ino)
        out = bytearray()
        for i, b in enumerate(self.pointers(ind)):
            if len(out) >= ind["size"]:
                break
            out += self.block(b) if b else bytes(BLOCK)
        return bytes(out[:ind["size"]])

    def entries(self, ino: int) -> list[tuple[str, int, int]]:
        """(name, inode, byte offset) of the used entries of a directory."""
        raw = self.read(ino)
        result = []
        for off in range(0, len(raw) - DIRENT + 1, DIRENT):
            child, = struct.unpack_from("<I", raw, off)
            if child:
                name = raw[off + 4:off + DIRENT].split(b"\0", 1)[0].decode("latin-1")
                result.append((name, child, off))
        return result

    def lookup(self, path: str) -> int:
        ino = ROOT
        for part in [p for p in path.split("/") if p]:
            if self.inode(ino)["type"] != T_DIR:
                raise SystemExit(f"{path}: not a directory")
            match = [c for n, c, _ in self.entries(ino) if n == part]
            if not match:
                raise SystemExit(f"{path}: no such file or directory")
            ino = match[0]
        return ino


def mkfs(path: str, size_kib: int) -> None:
    blocks = size_kib * 1024 // BLOCK
    inodes = max(64, (blocks // 8 + INODES_PER_BLOCK - 1) // INODES_PER_BLOCK * INODES_PER_BLOCK)
    bitmap_blocks = (blocks + BLOCK * 8 - 1) // (BLOCK * 8)
    inode_blocks = inodes // INODES_PER_BLOCK
    bitmap_start = 1
    inode_start = bitmap_start + bitmap_blocks
    data_start = inode_start + inode_blocks
    if data_start + 16 > blocks:
        raise SystemExit("image too small")
    img = bytearray(blocks * BLOCK)
    struct.pack_into(SUPER_FMT, img, 0, MAGIC, VERSION, blocks, inodes, bitmap_start, bitmap_blocks,
                     inode_start, inode_blocks, data_start)
    for b in range(data_start):  # metadata blocks are in use
        img[bitmap_start * BLOCK + b // 8] |= 1 << (b % 8)
    root_off = (inode_start + ROOT // INODES_PER_BLOCK) * BLOCK + (ROOT % INODES_PER_BLOCK) * INODE_SIZE
    struct.pack_into(INODE_FMT, img, root_off, T_DIR, 0, 0, *([0] * NDIRECT), 0, 0)
    Path(path).write_bytes(img)
    print(f"hkfs: {path}: {blocks} blocks ({blocks - data_start} for data), {inodes} inodes")


def fsck(path: str) -> int:
    img = Image(path)
    errors: list[str] = []

    def err(msg: str) -> None:
        errors.append(msg)

    if img.bitmap_start != 1 or img.bitmap_blocks * BLOCK * 8 < img.blocks:
        err("bad bitmap geometry")
    if img.inode_start != img.bitmap_start + img.bitmap_blocks:
        err("inode table does not follow the bitmap")
    if img.inode_blocks * INODES_PER_BLOCK < img.inodes:
        err("inode table too small for the inode count")
    if img.data_start != img.inode_start + img.inode_blocks or img.data_start >= img.blocks:
        err("bad data region start")
    if errors:
        for e in errors:
            print("FSCK:", e)
        return 1

    owner: dict[int, str] = {}  # block -> who uses it

    def claim(block: int, who: str) -> None:
        if not img.data_start <= block < img.blocks:
            err(f"{who}: block {block} outside the data region")
        elif block in owner:
            err(f"{who}: block {block} also used by {owner[block]}")
        else:
            owner[block] = who

    seen: dict[int, str] = {}
    files = dirs = 0

    def visit(ino: int, path: str) -> None:
        nonlocal files, dirs
        if not 0 < ino < img.inodes:
            err(f"{path}: inode {ino} out of range")
            return
        if ino in seen:
            err(f"{path}: inode {ino} already linked as {seen[ino]}")
            return
        seen[ino] = path
        node = img.inode(ino)
        if node["type"] not in (T_FILE, T_DIR):
            err(f"{path}: inode {ino} has type {node['type']}")
            return
        if node["size"] > (NDIRECT + NINDIRECT) * BLOCK:
            err(f"{path}: size {node['size']} exceeds the maximum")
            return
        needed = (node["size"] + BLOCK - 1) // BLOCK
        if node["indirect"]:
            claim(node["indirect"], f"{path} (indirect)")
        for i, b in enumerate(img.pointers(node)):
            if b and i >= needed:
                err(f"{path}: block {b} allocated past the end of the file (index {i})")
            if b:
                claim(b, path)
        if node["type"] == T_FILE:
            files += 1
            return
        dirs += 1
        if node["size"] % DIRENT:
            err(f"{path}: directory size {node['size']} is not a multiple of {DIRENT}")
        names = set()
        for name, child, _ in img.entries(ino):
            if not name or "/" in name or len(name) > NAME_MAX:
                err(f"{path}: bad entry name {name!r}")
            if name in names:
                err(f"{path}: duplicate entry {name!r}")
            names.add(name)
            visit(child, path.rstrip("/") + "/" + name)

    if img.inode(ROOT)["type"] != T_DIR:
        err("root inode is not a directory")
    else:
        visit(ROOT, "/")

    for ino in range(ROOT + 1, img.inodes):
        if img.inode(ino)["type"] != T_FREE and ino not in seen:
            err(f"inode {ino} is allocated but not in any directory (orphan)")
    for b in range(img.blocks):
        expected = b < img.data_start or b in owner
        if img.used(b) != expected:
            what = "marked used but not referenced (leak)" if img.used(b) else "referenced but marked free"
            err(f"block {b} {what}")

    for e in errors:
        print("FSCK:", e)
    data_blocks = img.blocks - img.data_start
    status = "clean" if not errors else f"{len(errors)} error(s)"
    print(f"hkfs fsck: {status} ({files} files, {dirs} directories, {len(owner)}/{data_blocks} data blocks used)")
    return 1 if errors else 0


def main() -> int:
    args = sys.argv[1:]
    if not args:
        print(__doc__)
        return 2
    cmd = args[0]
    if cmd == "mkfs" and len(args) == 3:
        mkfs(args[1], int(args[2]))
        return 0
    if cmd == "fsck" and len(args) == 2:
        return fsck(args[1])
    if cmd == "ls" and len(args) in (2, 3):
        img = Image(args[1])
        ino = img.lookup(args[2] if len(args) == 3 else "/")
        for name, child, _ in img.entries(ino):
            node = img.inode(child)
            print(f"{'<dir>' if node['type'] == T_DIR else node['size']:>8}  {name}{'/' if node['type'] == T_DIR else ''}")
        return 0
    if cmd == "cat" and len(args) == 3:
        img = Image(args[1])
        sys.stdout.buffer.write(img.read(img.lookup(args[2])))
        return 0
    print(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main())

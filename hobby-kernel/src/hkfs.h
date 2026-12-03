#ifndef HKFS_H
#define HKFS_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "blockdev.h"

/* hkfs: a small Unix-style filesystem on a block device, mounted at /disk.

   On-disk layout, in 512-byte blocks (all integers little-endian):
     block 0              superblock (struct hkfs_super)
     bitmap_start ...     block bitmap, 1 bit per block, 1 = used
     inode_start ...      inode table, 8 inodes of 64 bytes per block
     data_start ...       file and directory contents
   Inode 0 is unused (a directory entry with inode 0 is a free slot) and
   inode 1 is the root directory. A file has 12 direct block pointers and
   one single-indirect block of 128 pointers: at most 140 blocks (70 KiB).
   A directory's contents are 32-byte entries {inode, name[28]}.
   Every change is written through to the disk immediately; there is no
   cache and no journal. tools/hkfs.py implements the same format
   independently (mkfs, ls, cat, fsck).

   Paths are relative to the mount point: "/" is the root, "/a/b" a file
   or directory inside it. Functions return a negative errno on failure.
   The caller serializes access (interrupts off). */

#define HKFS_MAGIC 0x53464B48u /* "HKFS" */
#define HKFS_VERSION 1
#define HKFS_BLOCK 512
#define HKFS_NDIRECT 12
#define HKFS_NINDIRECT (HKFS_BLOCK / 4)
#define HKFS_MAX_FILE ((HKFS_NDIRECT + HKFS_NINDIRECT) * HKFS_BLOCK)
#define HKFS_NAME_MAX 27
#define HKFS_ROOT 1

#define HKFS_FREE 0
#define HKFS_FILE 1
#define HKFS_DIR 2

struct hkfs_super {
    uint32_t magic;
    uint32_t version;
    uint32_t blocks;
    uint32_t inodes;
    uint32_t bitmap_start;
    uint32_t bitmap_blocks;
    uint32_t inode_start;
    uint32_t inode_blocks;
    uint32_t data_start;
};

int hkfs_mount(struct blockdev *dev);
bool hkfs_mounted(void);

/* Inode number for a path, or -ENOENT / -ENOTDIR. */
int hkfs_lookup(const char *path);
int hkfs_stat(uint32_t ino, int *type, uint32_t *size);

int hkfs_read(uint32_t ino, uint32_t offset, void *buf, uint32_t len);
/* Writes len bytes at offset, growing the file. Returns the bytes written
   (less than len only when the disk or the maximum file size is reached). */
int hkfs_write(uint32_t ino, uint32_t offset, const void *buf, uint32_t len);
int hkfs_truncate(uint32_t ino);

/* Creates a file or directory; -EEXIST if the name is taken. */
int hkfs_create(const char *path, int type);
/* Removes a file or an empty directory. */
int hkfs_unlink(const char *path);

/* Name and type of the index-th entry of a directory: 1, or 0 past the end. */
int hkfs_readdir(uint32_t dir, uint32_t index, char name[HKFS_NAME_MAX + 1], int *type);

/* Data blocks in total and free. */
void hkfs_statfs(uint32_t *total, uint32_t *free);

#endif

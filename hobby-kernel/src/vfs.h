#ifndef VFS_H
#define VFS_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "fs.h"

/* One namespace over two filesystems: the writable hkfs disk mounted at
   /disk, and the read-only initial ramdisk everywhere else. Functions
   return 0 or a count on success and a negative errno on failure. They
   disable interrupts while they run (the disk driver polls). */

#define VFS_MOUNT "/disk"

/* open() flags; the values match Linux. */
#define O_RDONLY 0
#define O_WRONLY 1
#define O_RDWR 2
#define O_ACCMODE 3
#define O_CREAT 0x40
#define O_TRUNC 0x200
#define O_APPEND 0x400

enum vfs_kind {
    VFS_CLOSED,
    VFS_RAMDISK,
    VFS_DISK,
};

struct vfs_file {
    uint8_t kind; /* enum vfs_kind */
    uint32_t flags;
    const struct fs_node *node; /* VFS_RAMDISK */
    uint32_t ino;               /* VFS_DISK */
    uint32_t offset;
};

int vfs_open(const char *path, uint32_t flags, struct vfs_file *f);
int vfs_read(struct vfs_file *f, void *buf, uint32_t len);
int vfs_write(struct vfs_file *f, const void *buf, uint32_t len);
int vfs_stat(const char *path, bool *is_dir, uint32_t *size);
/* Name of the index-th entry of a directory: 1, or 0 past the end. */
int vfs_readdir(const char *path, uint32_t index, char *name, size_t len, bool *is_dir);
int vfs_mkdir(const char *path);
int vfs_unlink(const char *path);

/* The contents of a whole file, for loading programs. If *allocated is set,
   the caller frees *data with kfree. */
int vfs_load(const char *path, const uint8_t **data, uint32_t *size, bool *allocated);

const char *vfs_strerror(int err); /* accepts err or -err */

#endif

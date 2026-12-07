#include "vfs.h"

#include "errno.h"
#include "heap.h"
#include "hkfs.h"
#include "kstring.h"
#include "sync.h"

/* The part of path inside the disk ("/" for "/disk"), or NULL. */
static const char *disk_path(const char *path)
{
    size_t n = sizeof(VFS_MOUNT) - 1;
    if (memcmp(path, VFS_MOUNT, n) != 0)
        return NULL;
    if (path[n] == '\0')
        return "/";
    return path[n] == '/' ? path + n : NULL;
}

static bool readable(const struct vfs_file *f)
{
    return (f->flags & O_ACCMODE) != O_WRONLY;
}

static bool writable(const struct vfs_file *f)
{
    return (f->flags & O_ACCMODE) != O_RDONLY;
}

static int open_locked(const char *path, uint32_t flags, struct vfs_file *f)
{
    if (path[0] != '/')
        return -ENOENT;
    bool wants_write = (flags & O_ACCMODE) != O_RDONLY || (flags & (O_CREAT | O_TRUNC));
    const char *dp = disk_path(path);
    if (dp && hkfs_mounted()) {
        int ino = hkfs_lookup(dp);
        if (ino == -ENOENT && (flags & O_CREAT))
            ino = hkfs_create(dp, HKFS_FILE);
        if (ino < 0)
            return ino;
        int type;
        uint32_t size;
        int err = hkfs_stat((uint32_t)ino, &type, &size);
        if (err)
            return err;
        if (type == HKFS_DIR)
            return -EISDIR;
        if ((flags & O_TRUNC) && (flags & O_ACCMODE) != O_RDONLY) {
            err = hkfs_truncate((uint32_t)ino);
            if (err)
                return err;
        }
        f->kind = VFS_DISK;
        f->ino = (uint32_t)ino;
    } else {
        const struct fs_node *node = fs_lookup(path);
        if (!node)
            return wants_write ? -EROFS : -ENOENT;
        if (node->is_dir)
            return -EISDIR;
        if (wants_write)
            return -EROFS;
        f->kind = VFS_RAMDISK;
        f->node = node;
    }
    f->flags = flags;
    f->offset = 0;
    return 0;
}

int vfs_open(const char *path, uint32_t flags, struct vfs_file *f)
{
    uint32_t irq = irq_save();
    int r = open_locked(path, flags, f);
    irq_restore(irq);
    return r;
}

int vfs_read(struct vfs_file *f, void *buf, uint32_t len)
{
    if (!readable(f))
        return -EBADF;
    uint32_t irq = irq_save();
    int n;
    if (f->kind == VFS_DISK) {
        n = hkfs_read(f->ino, f->offset, buf, len);
    } else if (f->kind == VFS_RAMDISK) {
        uint32_t left = f->node->size - f->offset;
        n = (int)(len < left ? len : left);
        memcpy(buf, f->node->data + f->offset, (size_t)n);
    } else {
        n = -EBADF;
    }
    if (n > 0)
        f->offset += (uint32_t)n;
    irq_restore(irq);
    return n;
}

int vfs_write(struct vfs_file *f, const void *buf, uint32_t len)
{
    if (!writable(f) || f->kind != VFS_DISK)
        return -EBADF;
    uint32_t irq = irq_save();
    int n = 0;
    if (f->flags & O_APPEND) {
        int type;
        n = hkfs_stat(f->ino, &type, &f->offset);
    }
    if (n == 0)
        n = hkfs_write(f->ino, f->offset, buf, len);
    if (n > 0)
        f->offset += (uint32_t)n;
    irq_restore(irq);
    return n;
}

static int stat_locked(const char *path, bool *is_dir, uint32_t *size)
{
    const char *dp = disk_path(path);
    if (dp && hkfs_mounted()) {
        int ino = hkfs_lookup(dp);
        if (ino < 0)
            return ino;
        int type;
        int err = hkfs_stat((uint32_t)ino, &type, size);
        *is_dir = type == HKFS_DIR;
        return err;
    }
    const struct fs_node *node = fs_lookup(path);
    if (!node)
        return -ENOENT;
    *is_dir = node->is_dir;
    *size = node->size;
    return 0;
}

int vfs_stat(const char *path, bool *is_dir, uint32_t *size)
{
    uint32_t irq = irq_save();
    int r = stat_locked(path, is_dir, size);
    irq_restore(irq);
    return r;
}

static int copy_name(char *out, size_t len, const char *name)
{
    size_t n = strlen(name);
    if (n + 1 > len)
        return -ERANGE;
    memcpy(out, name, n + 1);
    return 1;
}

static int readdir_locked(const char *path, uint32_t index, char *name, size_t len, bool *is_dir)
{
    const char *dp = disk_path(path);
    if (dp && hkfs_mounted()) {
        int ino = hkfs_lookup(dp);
        if (ino < 0)
            return ino;
        char n[HKFS_NAME_MAX + 1];
        int type;
        int r = hkfs_readdir((uint32_t)ino, index, n, &type);
        if (r <= 0)
            return r;
        *is_dir = type == HKFS_DIR;
        return copy_name(name, len, n);
    }
    const struct fs_node *dir = fs_lookup(path);
    if (!dir)
        return -ENOENT;
    if (!dir->is_dir)
        return -ENOTDIR;
    const struct fs_node *child = fs_child(dir, index);
    if (child) {
        *is_dir = child->is_dir;
        return copy_name(name, len, fs_basename(child));
    }
    /* The mount point is listed right after the ramdisk's own root entries,
       i.e. at the first index past them. */
    bool first_past_end = index == 0 || fs_child(dir, index - 1) != NULL;
    if (strcmp(dir->path, "/") == 0 && hkfs_mounted() && first_past_end) {
        *is_dir = true;
        return copy_name(name, len, VFS_MOUNT + 1);
    }
    return 0;
}

int vfs_readdir(const char *path, uint32_t index, char *name, size_t len, bool *is_dir)
{
    uint32_t irq = irq_save();
    int r = readdir_locked(path, index, name, len, is_dir);
    irq_restore(irq);
    return r;
}

int vfs_mkdir(const char *path)
{
    const char *dp = disk_path(path);
    if (!dp || !hkfs_mounted())
        return fs_lookup(path) ? -EEXIST : -EROFS;
    uint32_t irq = irq_save();
    int r = hkfs_create(dp, HKFS_DIR);
    irq_restore(irq);
    return r < 0 ? r : 0;
}

int vfs_unlink(const char *path)
{
    const char *dp = disk_path(path);
    if (!dp || !hkfs_mounted())
        return fs_lookup(path) ? -EROFS : -ENOENT;
    uint32_t irq = irq_save();
    int r = hkfs_unlink(dp);
    irq_restore(irq);
    return r;
}

int vfs_load(const char *path, const uint8_t **data, uint32_t *size, bool *allocated)
{
    *allocated = false;
    const char *dp = disk_path(path);
    if (!dp || !hkfs_mounted()) {
        const struct fs_node *node = fs_lookup(path);
        if (!node)
            return -ENOENT;
        if (node->is_dir)
            return -EISDIR;
        *data = node->data;
        *size = node->size;
        return 0;
    }
    struct vfs_file f;
    int err = vfs_open(path, O_RDONLY, &f);
    if (err)
        return err;
    bool is_dir;
    uint32_t len;
    err = vfs_stat(path, &is_dir, &len);
    if (err)
        return err;
    uint8_t *buf = kmalloc(len ? len : 1);
    if (!buf)
        return -ENOMEM;
    int n = vfs_read(&f, buf, len);
    if (n < 0 || (uint32_t)n != len) {
        kfree(buf);
        return n < 0 ? n : -EIO;
    }
    *data = buf;
    *size = len;
    *allocated = true;
    return 0;
}

const char *vfs_strerror(int err)
{
    switch (err < 0 ? -err : err) {
    case EPERM:
        return "operation not permitted";
    case ENOENT:
        return "no such file or directory";
    case ESRCH:
        return "no such process";
    case EIO:
        return "input/output error";
    case E2BIG:
        return "argument list too long";
    case ENOEXEC:
        return "exec format error";
    case EBADF:
        return "bad file descriptor";
    case ECHILD:
        return "no child processes";
    case ENOMEM:
        return "out of memory";
    case EFAULT:
        return "bad address";
    case EBUSY:
        return "device or resource busy";
    case EEXIST:
        return "file exists";
    case ENOTDIR:
        return "not a directory";
    case EISDIR:
        return "is a directory";
    case EINVAL:
        return "invalid argument";
    case EMFILE:
        return "too many open files";
    case EFBIG:
        return "file too large";
    case ENOSPC:
        return "no space left on device";
    case EROFS:
        return "read-only file system";
    case ERANGE:
        return "result too large";
    case ENAMETOOLONG:
        return "name too long";
    case ENOSYS:
        return "function not implemented";
    case ENOTEMPTY:
        return "directory not empty";
    default:
        return "unknown error";
    }
}

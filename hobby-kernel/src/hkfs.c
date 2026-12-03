#include "hkfs.h"

#include "errno.h"
#include "kstring.h"

#define INODE_SIZE 64
#define INODES_PER_BLOCK (HKFS_BLOCK / INODE_SIZE)
#define DIRENT_SIZE 32
#define BITS_PER_BLOCK (HKFS_BLOCK * 8)

struct dinode {
    uint16_t type;
    uint16_t reserved;
    uint32_t size;
    uint32_t direct[HKFS_NDIRECT];
    uint32_t indirect;
    uint32_t pad;
};

struct dirent {
    uint32_t ino;
    char name[HKFS_NAME_MAX + 1];
};

_Static_assert(sizeof(struct dinode) == INODE_SIZE, "inode size");
_Static_assert(sizeof(struct dirent) == DIRENT_SIZE, "dirent size");
_Static_assert(sizeof(struct hkfs_super) <= HKFS_BLOCK, "superblock fits a block");

static struct blockdev *dev;
static struct hkfs_super sb;
static bool mounted;

static bool rd(uint32_t block, void *buf)
{
    return block < sb.blocks && dev->read(block, buf);
}

static bool wr(uint32_t block, const void *buf)
{
    return block < sb.blocks && dev->write(block, buf);
}

static bool data_block_ok(uint32_t b)
{
    return b >= sb.data_start && b < sb.blocks;
}

/* ---- inodes ---- */

static int read_inode(uint32_t ino, struct dinode *out)
{
    if (ino == 0 || ino >= sb.inodes)
        return -EINVAL;
    uint8_t buf[HKFS_BLOCK];
    if (!rd(sb.inode_start + ino / INODES_PER_BLOCK, buf))
        return -EIO;
    memcpy(out, buf + (ino % INODES_PER_BLOCK) * INODE_SIZE, INODE_SIZE);
    return 0;
}

static int write_inode(uint32_t ino, const struct dinode *in)
{
    uint8_t buf[HKFS_BLOCK];
    uint32_t block = sb.inode_start + ino / INODES_PER_BLOCK;
    if (!rd(block, buf))
        return -EIO;
    memcpy(buf + (ino % INODES_PER_BLOCK) * INODE_SIZE, in, INODE_SIZE);
    return wr(block, buf) ? 0 : -EIO;
}

static int alloc_inode(int type)
{
    for (uint32_t ino = HKFS_ROOT + 1; ino < sb.inodes; ino++) {
        struct dinode d;
        int err = read_inode(ino, &d);
        if (err)
            return err;
        if (d.type == HKFS_FREE) {
            memset(&d, 0, sizeof(d));
            d.type = (uint16_t)type;
            err = write_inode(ino, &d);
            return err ? err : (int)ino;
        }
    }
    return -ENOSPC;
}

/* ---- block bitmap ---- */

static int set_bit(uint32_t block, bool used)
{
    uint8_t buf[HKFS_BLOCK];
    uint32_t bb = sb.bitmap_start + block / BITS_PER_BLOCK;
    uint32_t bit = block % BITS_PER_BLOCK;
    if (!rd(bb, buf))
        return -EIO;
    if (used)
        buf[bit / 8] |= (uint8_t)(1u << (bit % 8));
    else
        buf[bit / 8] &= (uint8_t)~(1u << (bit % 8));
    return wr(bb, buf) ? 0 : -EIO;
}

/* Returns a zeroed data block, or 0 when the disk is full (or on I/O error). */
static uint32_t alloc_block(void)
{
    uint8_t buf[HKFS_BLOCK];
    for (uint32_t i = 0; i < sb.bitmap_blocks; i++) {
        if (!rd(sb.bitmap_start + i, buf))
            return 0;
        for (uint32_t byte = 0; byte < HKFS_BLOCK; byte++) {
            if (buf[byte] == 0xFF)
                continue;
            for (uint32_t bit = 0; bit < 8; bit++) {
                uint32_t block = i * BITS_PER_BLOCK + byte * 8 + bit;
                if (block >= sb.blocks)
                    return 0;
                if (block < sb.data_start || (buf[byte] & (1u << bit)))
                    continue;
                buf[byte] |= (uint8_t)(1u << bit);
                if (!wr(sb.bitmap_start + i, buf))
                    return 0;
                uint8_t zero[HKFS_BLOCK];
                memset(zero, 0, sizeof(zero));
                if (!wr(block, zero)) {
                    set_bit(block, false);
                    return 0;
                }
                return block;
            }
        }
    }
    return 0;
}

static void free_block(uint32_t block)
{
    if (data_block_ok(block))
        set_bit(block, false);
}

/* Block number holding byte `index * 512` of the file; 0 if none. With
   alloc, missing blocks (and the indirect block) are allocated and the
   inode is updated in *d (the caller writes it). */
static uint32_t bmap(struct dinode *d, uint32_t index, bool alloc, bool *changed)
{
    if (index < HKFS_NDIRECT) {
        if (!d->direct[index] && alloc) {
            d->direct[index] = alloc_block();
            *changed = true;
        }
        return data_block_ok(d->direct[index]) ? d->direct[index] : 0;
    }
    index -= HKFS_NDIRECT;
    if (index >= HKFS_NINDIRECT)
        return 0;
    if (!d->indirect) {
        if (!alloc)
            return 0;
        d->indirect = alloc_block();
        *changed = true;
        if (!d->indirect)
            return 0;
    }
    if (!data_block_ok(d->indirect))
        return 0;
    uint32_t table[HKFS_NINDIRECT];
    if (!rd(d->indirect, table))
        return 0;
    if (!table[index] && alloc) {
        table[index] = alloc_block();
        if (!table[index] || !wr(d->indirect, table))
            return 0;
    }
    return data_block_ok(table[index]) ? table[index] : 0;
}

/* ---- file contents ---- */

static int read_data(struct dinode *d, uint32_t offset, void *buf, uint32_t len)
{
    if (offset >= d->size)
        return 0;
    if (len > d->size - offset)
        len = d->size - offset;
    uint8_t block[HKFS_BLOCK];
    uint32_t done = 0;
    bool changed = false;
    while (done < len) {
        uint32_t pos = offset + done;
        uint32_t in_block = pos % HKFS_BLOCK;
        uint32_t n = HKFS_BLOCK - in_block;
        if (n > len - done)
            n = len - done;
        uint32_t b = bmap(d, pos / HKFS_BLOCK, false, &changed);
        if (b) {
            if (!rd(b, block))
                return -EIO;
            memcpy((uint8_t *)buf + done, block + in_block, n);
        } else {
            memset((uint8_t *)buf + done, 0, n); /* hole */
        }
        done += n;
    }
    return (int)done;
}

static int write_data(uint32_t ino, struct dinode *d, uint32_t offset, const void *buf, uint32_t len)
{
    if (offset > HKFS_MAX_FILE)
        return -EFBIG;
    if (len > HKFS_MAX_FILE - offset)
        len = HKFS_MAX_FILE - offset;
    uint8_t block[HKFS_BLOCK];
    uint32_t done = 0;
    int err = 0;
    bool changed = false;
    while (done < len) {
        uint32_t pos = offset + done;
        uint32_t in_block = pos % HKFS_BLOCK;
        uint32_t n = HKFS_BLOCK - in_block;
        if (n > len - done)
            n = len - done;
        uint32_t b = bmap(d, pos / HKFS_BLOCK, true, &changed);
        if (!b) {
            err = -ENOSPC;
            break;
        }
        if (n < HKFS_BLOCK && !rd(b, block)) {
            err = -EIO;
            break;
        }
        memcpy(block + in_block, (const uint8_t *)buf + done, n);
        if (!wr(b, block)) {
            err = -EIO;
            break;
        }
        done += n;
        if (offset + done > d->size) {
            d->size = offset + done;
            changed = true;
        }
    }
    if (changed) {
        int werr = write_inode(ino, d);
        if (werr)
            return werr;
    }
    if (done == 0 && err)
        return err;
    return (int)done;
}

static void free_contents(struct dinode *d)
{
    for (int i = 0; i < HKFS_NDIRECT; i++) {
        free_block(d->direct[i]);
        d->direct[i] = 0;
    }
    if (data_block_ok(d->indirect)) {
        uint32_t table[HKFS_NINDIRECT];
        if (rd(d->indirect, table)) {
            for (int i = 0; i < HKFS_NINDIRECT; i++)
                free_block(table[i]);
        }
        free_block(d->indirect);
    }
    d->indirect = 0;
    d->size = 0;
}

/* ---- directories ---- */

/* Finds name in directory dir. Returns its inode and, if slot is given, the
   entry's byte offset; or -ENOENT. */
static int dir_find(struct dinode *dir, const char *name, uint32_t *slot)
{
    struct dirent de;
    for (uint32_t off = 0; off + DIRENT_SIZE <= dir->size; off += DIRENT_SIZE) {
        int n = read_data(dir, off, &de, DIRENT_SIZE);
        if (n < 0)
            return n;
        de.name[HKFS_NAME_MAX] = '\0';
        if (de.ino && strcmp(de.name, name) == 0) {
            if (slot)
                *slot = off;
            return (int)de.ino;
        }
    }
    return -ENOENT;
}

static int dir_add(uint32_t dir_ino, struct dinode *dir, const char *name, uint32_t ino)
{
    struct dirent de;
    uint32_t off;
    for (off = 0; off + DIRENT_SIZE <= dir->size; off += DIRENT_SIZE) {
        int n = read_data(dir, off, &de, DIRENT_SIZE);
        if (n < 0)
            return n;
        if (de.ino == 0)
            break; /* reuse a free slot */
    }
    memset(&de, 0, sizeof(de));
    de.ino = ino;
    memcpy(de.name, name, strlen(name));
    int n = write_data(dir_ino, dir, off, &de, DIRENT_SIZE);
    return n == DIRENT_SIZE ? 0 : (n < 0 ? n : -ENOSPC);
}

static bool dir_empty(struct dinode *dir)
{
    struct dirent de;
    for (uint32_t off = 0; off + DIRENT_SIZE <= dir->size; off += DIRENT_SIZE) {
        if (read_data(dir, off, &de, DIRENT_SIZE) == DIRENT_SIZE && de.ino)
            return false;
    }
    return true;
}

/* ---- paths ---- */

/* Copies the next path component into name; returns the rest of the path,
   or NULL when the component is too long. */
static const char *next_component(const char *path, char name[HKFS_NAME_MAX + 1])
{
    while (*path == '/')
        path++;
    size_t n = 0;
    while (path[n] && path[n] != '/')
        n++;
    if (n > HKFS_NAME_MAX)
        return NULL;
    memcpy(name, path, n);
    name[n] = '\0';
    return path + n;
}

int hkfs_lookup(const char *path)
{
    if (!mounted)
        return -ENOENT;
    uint32_t ino = HKFS_ROOT;
    char name[HKFS_NAME_MAX + 1];
    for (;;) {
        path = next_component(path, name);
        if (!path)
            return -ENAMETOOLONG;
        if (name[0] == '\0')
            return (int)ino;
        struct dinode d;
        int err = read_inode(ino, &d);
        if (err)
            return err;
        if (d.type != HKFS_DIR)
            return -ENOTDIR;
        int child = dir_find(&d, name, NULL);
        if (child < 0)
            return child;
        ino = (uint32_t)child;
    }
}

/* Splits path into its parent directory's inode and the last component. */
static int lookup_parent(const char *path, char name[HKFS_NAME_MAX + 1], struct dinode *parent)
{
    char dir[128];
    size_t len = strlen(path);
    while (len > 1 && path[len - 1] == '/')
        len--;
    size_t slash = len;
    while (slash > 0 && path[slash - 1] != '/')
        slash--;
    size_t name_len = len - slash;
    if (name_len == 0)
        return -EINVAL; /* the root itself */
    if (name_len > HKFS_NAME_MAX)
        return -ENAMETOOLONG;
    if (slash >= sizeof(dir))
        return -ENAMETOOLONG;
    memcpy(name, path + slash, name_len);
    name[name_len] = '\0';
    memcpy(dir, path, slash);
    dir[slash] = '\0';
    int ino = hkfs_lookup(dir);
    if (ino < 0)
        return ino;
    int err = read_inode((uint32_t)ino, parent);
    if (err)
        return err;
    return parent->type == HKFS_DIR ? ino : -ENOTDIR;
}

/* ---- public API ---- */

int hkfs_mount(struct blockdev *device)
{
    uint8_t buf[HKFS_BLOCK];
    mounted = false;
    if (!device->read(0, buf))
        return -EIO;
    memcpy(&sb, buf, sizeof(sb));
    dev = device;
    uint64_t inode_end = (uint64_t)sb.inode_start + sb.inode_blocks;
    if (sb.magic != HKFS_MAGIC || sb.version != HKFS_VERSION || sb.blocks > device->sectors ||
        sb.bitmap_start != 1 || (uint64_t)sb.bitmap_blocks * BITS_PER_BLOCK < sb.blocks ||
        sb.inode_start != sb.bitmap_start + sb.bitmap_blocks ||
        (uint64_t)sb.inode_blocks * INODES_PER_BLOCK < sb.inodes || sb.inodes <= HKFS_ROOT ||
        sb.data_start != inode_end || sb.data_start >= sb.blocks)
        return -EINVAL;
    struct dinode root;
    if (read_inode(HKFS_ROOT, &root) || root.type != HKFS_DIR)
        return -EINVAL;
    mounted = true;
    return 0;
}

bool hkfs_mounted(void)
{
    return mounted;
}

int hkfs_stat(uint32_t ino, int *type, uint32_t *size)
{
    struct dinode d;
    int err = read_inode(ino, &d);
    if (err)
        return err;
    *type = d.type;
    *size = d.size;
    return 0;
}

int hkfs_read(uint32_t ino, uint32_t offset, void *buf, uint32_t len)
{
    struct dinode d;
    int err = read_inode(ino, &d);
    if (err)
        return err;
    if (d.type == HKFS_DIR)
        return -EISDIR;
    return read_data(&d, offset, buf, len);
}

int hkfs_write(uint32_t ino, uint32_t offset, const void *buf, uint32_t len)
{
    struct dinode d;
    int err = read_inode(ino, &d);
    if (err)
        return err;
    if (d.type != HKFS_FILE)
        return -EISDIR;
    if (len == 0)
        return 0;
    if (offset >= HKFS_MAX_FILE)
        return -EFBIG;
    return write_data(ino, &d, offset, buf, len);
}

int hkfs_truncate(uint32_t ino)
{
    struct dinode d;
    int err = read_inode(ino, &d);
    if (err)
        return err;
    if (d.type != HKFS_FILE)
        return -EISDIR;
    free_contents(&d);
    return write_inode(ino, &d);
}

int hkfs_create(const char *path, int type)
{
    if (!mounted)
        return -ENOENT;
    char name[HKFS_NAME_MAX + 1];
    struct dinode parent;
    int parent_ino = lookup_parent(path, name, &parent);
    if (parent_ino < 0)
        return parent_ino;
    int existing = dir_find(&parent, name, NULL);
    if (existing >= 0)
        return -EEXIST;
    if (existing != -ENOENT)
        return existing;
    int ino = alloc_inode(type);
    if (ino < 0)
        return ino;
    int err = dir_add((uint32_t)parent_ino, &parent, name, (uint32_t)ino);
    if (err) {
        struct dinode d;
        memset(&d, 0, sizeof(d));
        write_inode((uint32_t)ino, &d);
        return err;
    }
    return ino;
}

int hkfs_unlink(const char *path)
{
    if (!mounted)
        return -ENOENT;
    char name[HKFS_NAME_MAX + 1];
    struct dinode parent;
    int parent_ino = lookup_parent(path, name, &parent);
    if (parent_ino < 0)
        return parent_ino == -EINVAL ? -EBUSY : parent_ino;
    uint32_t slot;
    int ino = dir_find(&parent, name, &slot);
    if (ino < 0)
        return ino;
    struct dinode d;
    int err = read_inode((uint32_t)ino, &d);
    if (err)
        return err;
    if (d.type == HKFS_DIR && !dir_empty(&d))
        return -ENOTEMPTY;

    struct dirent empty;
    memset(&empty, 0, sizeof(empty));
    int n = write_data((uint32_t)parent_ino, &parent, slot, &empty, DIRENT_SIZE);
    if (n != DIRENT_SIZE)
        return n < 0 ? n : -EIO;
    free_contents(&d);
    d.type = HKFS_FREE;
    return write_inode((uint32_t)ino, &d);
}

int hkfs_readdir(uint32_t dir, uint32_t index, char name[HKFS_NAME_MAX + 1], int *type)
{
    struct dinode d;
    int err = read_inode(dir, &d);
    if (err)
        return err;
    if (d.type != HKFS_DIR)
        return -ENOTDIR;
    struct dirent de;
    for (uint32_t off = 0; off + DIRENT_SIZE <= d.size; off += DIRENT_SIZE) {
        int n = read_data(&d, off, &de, DIRENT_SIZE);
        if (n < 0)
            return n;
        if (!de.ino || index-- > 0)
            continue;
        de.name[HKFS_NAME_MAX] = '\0';
        memcpy(name, de.name, HKFS_NAME_MAX + 1);
        struct dinode child;
        *type = read_inode(de.ino, &child) == 0 ? child.type : HKFS_FREE;
        return 1;
    }
    return 0;
}

void hkfs_statfs(uint32_t *total, uint32_t *free)
{
    *total = mounted ? sb.blocks - sb.data_start : 0;
    *free = 0;
    if (!mounted)
        return;
    uint8_t buf[HKFS_BLOCK];
    for (uint32_t block = sb.data_start; block < sb.blocks; block++) {
        uint32_t bit = block % BITS_PER_BLOCK;
        if (bit == 0 || block == sb.data_start) {
            if (!rd(sb.bitmap_start + block / BITS_PER_BLOCK, buf))
                return;
        }
        if (!(buf[bit / 8] & (1u << (bit % 8))))
            (*free)++;
    }
}

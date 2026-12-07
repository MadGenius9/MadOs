/* Host unit test for src/hkfs.c, on an in-memory copy of an image made by
   tools/hkfs.py mkfs. Writes the final image so the independent Python
   fsck can check what the C code left on disk:
       build/hkfs_test EMPTY.img OUT.img && tools/hkfs.py fsck OUT.img */

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "../src/hkfs.c"

static uint8_t *image;
static size_t image_sectors;

static bool mem_read(uint32_t lba, void *buf)
{
    if (lba >= image_sectors)
        return false;
    memcpy(buf, image + (size_t)lba * 512, 512);
    return true;
}

static bool mem_write(uint32_t lba, const void *buf)
{
    if (lba >= image_sectors)
        return false;
    memcpy(image + (size_t)lba * 512, buf, 512);
    return true;
}

static struct blockdev mem_dev = {0, mem_read, mem_write};

static int failures;
#define CHECK(cond)                                                                                                    \
    do {                                                                                                               \
        if (!(cond)) {                                                                                                 \
            fprintf(stderr, "%s:%d: CHECK failed: %s\n", __FILE__, __LINE__, #cond);                                   \
            failures++;                                                                                                \
        }                                                                                                              \
    } while (0)

static uint32_t free_blocks(void)
{
    uint32_t total, free;
    hkfs_statfs(&total, &free);
    return free;
}

static void pattern(uint8_t *buf, size_t len, unsigned seed)
{
    for (size_t i = 0; i < len; i++)
        buf[i] = (uint8_t)(seed * 31 + i * 7 + (i >> 9));
}

static int write_all(const char *path, const uint8_t *data, uint32_t len, uint32_t chunk)
{
    int ino = hkfs_lookup(path);
    if (ino < 0)
        return ino;
    uint32_t done = 0;
    while (done < len) {
        uint32_t n = len - done < chunk ? len - done : chunk;
        int w = hkfs_write((uint32_t)ino, done, data + done, n);
        if (w <= 0)
            return done ? (int)done : w;
        done += (uint32_t)w;
        if ((uint32_t)w < n)
            break;
    }
    return (int)done;
}

static void test_basics(void)
{
    uint32_t total, free0;
    hkfs_statfs(&total, &free0);
    CHECK(total > 400 && free0 == total);

    CHECK(hkfs_lookup("/") == HKFS_ROOT);
    int a = hkfs_create("/a.txt", HKFS_FILE);
    CHECK(a > HKFS_ROOT);
    CHECK(hkfs_create("/a.txt", HKFS_FILE) == -EEXIST);
    CHECK(hkfs_write((uint32_t)a, 0, "hello", 5) == 5);
    char buf[16] = {0};
    CHECK(hkfs_read((uint32_t)a, 0, buf, sizeof(buf)) == 5 && memcmp(buf, "hello", 5) == 0);
    CHECK(hkfs_write((uint32_t)a, 5, " world", 6) == 6); /* append within the block */
    int type;
    uint32_t size;
    CHECK(hkfs_stat((uint32_t)a, &type, &size) == 0 && type == HKFS_FILE && size == 11);
    CHECK(hkfs_read((uint32_t)a, 6, buf, 5) == 5 && memcmp(buf, "world", 5) == 0);
    CHECK(hkfs_read((uint32_t)a, 11, buf, 5) == 0); /* at the end */

    CHECK(hkfs_lookup("/nope") == -ENOENT);
    CHECK(hkfs_lookup("/a.txt/x") == -ENOTDIR);
    CHECK(hkfs_create("/nodir/x", HKFS_FILE) == -ENOENT);
    CHECK(hkfs_create("/a.txt/x", HKFS_FILE) == -ENOTDIR);
    CHECK(hkfs_create("/123456789012345678901234567", HKFS_FILE) > 0);  /* 27 chars: fits */
    CHECK(hkfs_create("/1234567890123456789012345678", HKFS_FILE) == -ENAMETOOLONG);
    CHECK(hkfs_unlink("/123456789012345678901234567") == 0);
    CHECK(hkfs_unlink("/") == -EBUSY);
    CHECK(hkfs_write(HKFS_ROOT, 0, "x", 1) == -EISDIR);
    CHECK(hkfs_read(HKFS_ROOT, 0, buf, 1) == -EISDIR);
}

static void test_big_file(void)
{
    uint32_t before = free_blocks();
    CHECK(hkfs_create("/big", HKFS_DIR) > 0);
    CHECK(hkfs_create("/big/file", HKFS_FILE) > 0);
    static uint8_t data[HKFS_MAX_FILE], back[HKFS_MAX_FILE];
    pattern(data, sizeof(data), 1);
    /* Odd chunk size: writes straddle block boundaries. */
    CHECK(write_all("/big/file", data, sizeof(data), 1000) == HKFS_MAX_FILE);
    int ino = hkfs_lookup("/big/file");
    CHECK(hkfs_write((uint32_t)ino, HKFS_MAX_FILE, "x", 1) == -EFBIG);
    CHECK(hkfs_read((uint32_t)ino, 0, back, sizeof(back)) == HKFS_MAX_FILE);
    CHECK(memcmp(data, back, sizeof(data)) == 0);
    /* 140 data blocks + 1 indirect block + 1 block for the /big directory
       + 1 block for the root's new entry block? (root already has one). */
    uint32_t used = before - free_blocks();
    CHECK(used == 140 + 1 + 1);
    CHECK(hkfs_unlink("/big") == -ENOTEMPTY);
    CHECK(hkfs_truncate((uint32_t)ino) == 0);
    int type;
    uint32_t size;
    CHECK(hkfs_stat((uint32_t)ino, &type, &size) == 0 && size == 0);
    CHECK(before - free_blocks() == 1); /* only /big's directory block */
    CHECK(hkfs_unlink("/big/file") == 0);
    CHECK(hkfs_unlink("/big") == 0);
    CHECK(free_blocks() == before);
}

static void test_fill_disk(void)
{
    uint32_t before = free_blocks();
    static uint8_t data[HKFS_MAX_FILE];
    pattern(data, sizeof(data), 2);
    char path[32];
    int n = 0;
    int last = 0;
    for (; n < 64; n++) {
        snprintf(path, sizeof(path), "/fill%d", n);
        if (hkfs_create(path, HKFS_FILE) < 0)
            break;
        last = write_all(path, data, sizeof(data), 4096);
        if (last < HKFS_MAX_FILE)
            break;
    }
    CHECK(n < 64);               /* the disk filled up */
    CHECK(last < HKFS_MAX_FILE); /* the last write was short */
    CHECK(free_blocks() == 0);
    int ino = hkfs_lookup(path);
    CHECK(ino > 0 && hkfs_write((uint32_t)ino, (uint32_t)last, "x", 1) == -ENOSPC);
    CHECK(hkfs_create("/dir-when-full", HKFS_DIR) > 0); /* inodes left, no blocks needed yet */
    CHECK(hkfs_create("/dir-when-full/x", HKFS_FILE) == -ENOSPC); /* its directory needs a block */
    CHECK(hkfs_unlink("/dir-when-full") == 0);
    /* Contents written before the disk filled are intact. */
    static uint8_t back[HKFS_MAX_FILE];
    CHECK(hkfs_read((uint32_t)hkfs_lookup("/fill0"), 0, back, sizeof(back)) == HKFS_MAX_FILE);
    CHECK(memcmp(back, data, sizeof(data)) == 0);
    for (int i = 0; i <= n; i++) {
        snprintf(path, sizeof(path), "/fill%d", i);
        if (hkfs_lookup(path) > 0)
            CHECK(hkfs_unlink(path) == 0);
    }
    CHECK(free_blocks() == before);
}

static void test_many_entries(void)
{
    CHECK(hkfs_create("/many", HKFS_DIR) > 0);
    char path[40];
    for (int i = 0; i < 40; i++) { /* 40 entries = 3 directory blocks */
        snprintf(path, sizeof(path), "/many/f%02d", i);
        CHECK(hkfs_create(path, HKFS_FILE) > 0);
    }
    int dir = hkfs_lookup("/many");
    int type;
    uint32_t size;
    CHECK(hkfs_stat((uint32_t)dir, &type, &size) == 0 && size == 40 * 32);
    for (int i = 0; i < 40; i += 2) {
        snprintf(path, sizeof(path), "/many/f%02d", i);
        CHECK(hkfs_unlink(path) == 0);
    }
    for (int i = 0; i < 20; i++) { /* new names reuse the freed slots */
        snprintf(path, sizeof(path), "/many/g%02d", i);
        CHECK(hkfs_create(path, HKFS_FILE) > 0);
    }
    CHECK(hkfs_stat((uint32_t)dir, &type, &size) == 0 && size == 40 * 32);
    char name[HKFS_NAME_MAX + 1];
    int count = 0;
    while (hkfs_readdir((uint32_t)dir, (uint32_t)count, name, &type) == 1)
        count++;
    CHECK(count == 40);
    CHECK(hkfs_readdir((uint32_t)hkfs_lookup("/a.txt"), 0, name, &type) == -ENOTDIR);
}

/* Leaves a known final state for the Python checker. */
static void leave_known_state(void)
{
    CHECK(hkfs_create("/keep", HKFS_DIR) > 0);
    CHECK(hkfs_create("/keep/sub", HKFS_DIR) > 0);
    CHECK(hkfs_create("/keep/data.bin", HKFS_FILE) > 0);
    static uint8_t data[9000]; /* 18 blocks: uses the indirect block */
    pattern(data, sizeof(data), 3);
    CHECK(write_all("/keep/data.bin", data, sizeof(data), 777) == (int)sizeof(data));
}

static void test_bad_superblock(const uint8_t *good)
{
    uint8_t saved[512];
    memcpy(saved, image, 512);
    image[0] ^= 0xFF;
    CHECK(hkfs_mount(&mem_dev) == -EINVAL);
    memcpy(image, good, 512);
    ((uint32_t *)image)[2] = (uint32_t)image_sectors + 1; /* more blocks than the disk */
    CHECK(hkfs_mount(&mem_dev) == -EINVAL);
    memcpy(image, saved, 512);
    CHECK(hkfs_mount(&mem_dev) == 0);
}

int main(int argc, char **argv)
{
    if (argc != 3) {
        fprintf(stderr, "usage: hkfs_test EMPTY.img OUT.img\n");
        return 2;
    }
    FILE *f = fopen(argv[1], "rb");
    if (!f) {
        perror(argv[1]);
        return 2;
    }
    fseek(f, 0, SEEK_END);
    size_t size = (size_t)ftell(f);
    fseek(f, 0, SEEK_SET);
    image = malloc(size);
    if (fread(image, 1, size, f) != size)
        return 2;
    fclose(f);
    image_sectors = size / 512;
    mem_dev.sectors = (uint32_t)image_sectors;

    uint8_t superblock[512];
    memcpy(superblock, image, 512);
    CHECK(hkfs_mount(&mem_dev) == 0);
    test_bad_superblock(superblock);
    test_basics();
    test_big_file();
    test_fill_disk();
    test_many_entries();
    leave_known_state();

    f = fopen(argv[2], "wb");
    if (!f || fwrite(image, 1, size, f) != size) {
        perror(argv[2]);
        return 2;
    }
    fclose(f);
    if (failures) {
        printf("hkfs_test: %d failure(s)\n", failures);
        return 1;
    }
    printf("hkfs_test: all tests passed\n");
    return 0;
}

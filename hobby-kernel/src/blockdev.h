#ifndef BLOCKDEV_H
#define BLOCKDEV_H

#include <stdbool.h>
#include <stdint.h>

#define SECTOR_SIZE 512

/* A disk of 512-byte sectors. The filesystem only sees this, so its host
   unit test can run it on a disk image in memory. */
struct blockdev {
    uint32_t sectors;
    bool (*read)(uint32_t lba, void *buf);
    bool (*write)(uint32_t lba, const void *buf);
};

#endif

#ifndef ATA_H
#define ATA_H

#include "blockdev.h"

/* ATA PIO driver for the primary master disk (ports 0x1F0-0x1F7, 0x3F6),
   28-bit LBA, one sector per command, polling with a timeout (IRQ 14 is
   left disabled). Writes are followed by a cache flush. Returns NULL if
   there is no ATA disk. */
struct blockdev *ata_init(void);

/* The model string reported by IDENTIFY (valid after ata_init). */
const char *ata_model(void);

#endif

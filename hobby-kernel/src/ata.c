#include "ata.h"

#include "io.h"
#include "kstring.h"

#define ATA_DATA 0x1F0
#define ATA_ERROR 0x1F1
#define ATA_SECCOUNT 0x1F2
#define ATA_LBA0 0x1F3
#define ATA_LBA1 0x1F4
#define ATA_LBA2 0x1F5
#define ATA_DRIVE 0x1F6
#define ATA_STATUS 0x1F7 /* read */
#define ATA_COMMAND 0x1F7 /* write */
#define ATA_CONTROL 0x3F6 /* write: device control; read: alternate status */

#define ST_ERR 0x01
#define ST_DRQ 0x08
#define ST_DF 0x20
#define ST_BSY 0x80

#define CMD_READ_SECTORS 0x20
#define CMD_WRITE_SECTORS 0x30
#define CMD_FLUSH_CACHE 0xE7
#define CMD_IDENTIFY 0xEC

#define CTRL_NIEN 0x02 /* no interrupts: this driver polls */
#define TIMEOUT 2000000

static struct blockdev disk;
static char model[41];

/* Reading the alternate status register four times takes ~400 ns, the time
   the drive needs to update its status after a command or drive select. */
static void delay_400ns(void)
{
    for (int i = 0; i < 4; i++)
        (void)inb(ATA_CONTROL);
}

static bool wait_not_busy(void)
{
    for (int i = 0; i < TIMEOUT; i++) {
        if (!(inb(ATA_STATUS) & ST_BSY))
            return true;
    }
    return false;
}

/* Waits until the drive wants data (DRQ) or reports an error. */
static bool wait_drq(void)
{
    for (int i = 0; i < TIMEOUT; i++) {
        uint8_t st = inb(ATA_STATUS);
        if (st & ST_BSY)
            continue;
        if (st & (ST_ERR | ST_DF))
            return false;
        if (st & ST_DRQ)
            return true;
    }
    return false;
}

static bool setup(uint32_t lba, uint8_t command)
{
    if (lba >= disk.sectors || !wait_not_busy())
        return false;
    outb(ATA_DRIVE, (uint8_t)(0xE0 | ((lba >> 24) & 0x0F))); /* master, LBA mode */
    delay_400ns();
    outb(ATA_SECCOUNT, 1);
    outb(ATA_LBA0, (uint8_t)lba);
    outb(ATA_LBA1, (uint8_t)(lba >> 8));
    outb(ATA_LBA2, (uint8_t)(lba >> 16));
    outb(ATA_COMMAND, command);
    delay_400ns();
    return true;
}

static bool ata_read(uint32_t lba, void *buf)
{
    if (!setup(lba, CMD_READ_SECTORS) || !wait_drq())
        return false;
    uint16_t *w = buf;
    for (int i = 0; i < SECTOR_SIZE / 2; i++)
        w[i] = inw(ATA_DATA);
    return true;
}

static bool ata_write(uint32_t lba, const void *buf)
{
    if (!setup(lba, CMD_WRITE_SECTORS) || !wait_drq())
        return false;
    const uint16_t *w = buf;
    for (int i = 0; i < SECTOR_SIZE / 2; i++)
        outw(ATA_DATA, w[i]);
    if (!wait_not_busy())
        return false;
    outb(ATA_COMMAND, CMD_FLUSH_CACHE);
    delay_400ns();
    return wait_not_busy() && !(inb(ATA_STATUS) & (ST_ERR | ST_DF));
}

struct blockdev *ata_init(void)
{
    outb(ATA_CONTROL, CTRL_NIEN);
    outb(ATA_DRIVE, 0xA0); /* select master */
    delay_400ns();
    if (inb(ATA_STATUS) == 0xFF) /* floating bus: no controller */
        return NULL;
    outb(ATA_SECCOUNT, 0);
    outb(ATA_LBA0, 0);
    outb(ATA_LBA1, 0);
    outb(ATA_LBA2, 0);
    outb(ATA_COMMAND, CMD_IDENTIFY);
    delay_400ns();
    if (inb(ATA_STATUS) == 0) /* no drive */
        return NULL;
    if (!wait_not_busy())
        return NULL;
    if (inb(ATA_LBA1) || inb(ATA_LBA2)) /* ATAPI (CD-ROM) or SATA signature */
        return NULL;
    if (!wait_drq())
        return NULL;
    uint16_t id[256];
    for (int i = 0; i < 256; i++)
        id[i] = inw(ATA_DATA);

    /* Words 27-46: model, two characters per word, high byte first. */
    for (int i = 0; i < 20; i++) {
        model[i * 2] = (char)(id[27 + i] >> 8);
        model[i * 2 + 1] = (char)(id[27 + i] & 0xFF);
    }
    model[40] = '\0';
    for (int i = 39; i >= 0 && model[i] == ' '; i--)
        model[i] = '\0';

    disk.sectors = (uint32_t)id[60] | (uint32_t)id[61] << 16; /* LBA28 sector count */
    if (disk.sectors == 0)
        return NULL;
    disk.read = ata_read;
    disk.write = ata_write;
    return &disk;
}

const char *ata_model(void)
{
    return model;
}

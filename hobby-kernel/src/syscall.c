#include "syscall.h"

#include <stdint.h>

#include "fs.h"
#include "heap.h"
#include "idt.h"
#include "keyboard.h"
#include "kprintf.h"
#include "kstring.h"
#include "paging.h"
#include "pmm.h"
#include "task.h"

static uint32_t sys_write(uint32_t buf, uint32_t len)
{
    if (len > SYS_WRITE_MAX)
        return (uint32_t)-EINVAL;
    /* Never trust a user pointer: it must be mapped, user-accessible memory
       inside the user range, or a process could make the kernel read
       (and print) kernel memory. */
    if (!paging_user_range_ok(buf, len))
        return (uint32_t)-EFAULT;
    const char *p = (const char *)(uintptr_t)buf;
    for (uint32_t i = 0; i < len; i++)
        kputc(p[i]);
    return len;
}

#define ERR(e) ((uint32_t)-(e))

/* Copies a NUL-terminated string from user memory, checking each page
   before touching it. Returns its length, or a negative errno. */
static int copy_user_string(uint32_t uaddr, char *out, size_t max)
{
    for (size_t i = 0; i < max; i++) {
        uint32_t a = uaddr + (uint32_t)i;
        if ((i == 0 || (a & (PAGE_SIZE - 1)) == 0) && !paging_user_range_ok(a, 1))
            return -EFAULT;
        out[i] = *(const char *)(uintptr_t)a;
        if (out[i] == '\0')
            return (int)i;
    }
    return -ENAMETOOLONG;
}

static struct open_file *get_file(uint32_t fd)
{
    struct task *t = task_current();
    if (fd >= TASK_MAX_FILES || !t->files[fd].node)
        return NULL;
    return &t->files[fd];
}

static uint32_t sys_open(uint32_t upath)
{
    char path[FS_PATH_MAX];
    int len = copy_user_string(upath, path, sizeof(path));
    if (len < 0)
        return (uint32_t)len;
    const struct fs_node *node = fs_lookup(path);
    if (!node)
        return ERR(ENOENT);
    if (node->is_dir)
        return ERR(EISDIR);
    struct task *t = task_current();
    for (uint32_t fd = 0; fd < TASK_MAX_FILES; fd++) {
        if (!t->files[fd].node) {
            t->files[fd].node = node;
            t->files[fd].offset = 0;
            return fd;
        }
    }
    return ERR(EMFILE);
}

static uint32_t sys_read(uint32_t fd, uint32_t buf, uint32_t len)
{
    struct open_file *f = get_file(fd);
    if (!f)
        return ERR(EBADF);
    if (!paging_user_range_ok(buf, len))
        return ERR(EFAULT);
    uint32_t left = f->node->size - f->offset;
    uint32_t n = len < left ? len : left;
    memcpy((void *)(uintptr_t)buf, f->node->data + f->offset, n);
    f->offset += n;
    return n;
}

static uint32_t sys_close(uint32_t fd)
{
    struct open_file *f = get_file(fd);
    if (!f)
        return ERR(EBADF);
    f->node = NULL;
    return 0;
}

static uint32_t sys_readdir(uint32_t upath, uint32_t index, uint32_t buf, uint32_t len)
{
    char path[FS_PATH_MAX];
    int plen = copy_user_string(upath, path, sizeof(path));
    if (plen < 0)
        return (uint32_t)plen;
    const struct fs_node *dir = fs_lookup(path);
    if (!dir)
        return ERR(ENOENT);
    if (!dir->is_dir)
        return ERR(ENOTDIR);
    const struct fs_node *child = fs_child(dir, index);
    if (!child)
        return 0;
    const char *name = fs_basename(child);
    size_t nlen = strlen(name);
    size_t need = nlen + (child->is_dir ? 1 : 0) + 1;
    if (len < need)
        return ERR(ERANGE);
    if (!paging_user_range_ok(buf, need))
        return ERR(EFAULT);
    char *out = (char *)(uintptr_t)buf;
    memcpy(out, name, nlen);
    if (child->is_dir)
        out[nlen++] = '/';
    out[nlen] = '\0';
    return (uint32_t)nlen;
}

/* spawn(path, argv): argv is a user array of user string pointers ending in
   NULL (or NULL for no arguments: argv[0] becomes the file name). */
static uint32_t sys_spawn(uint32_t upath, uint32_t uargv)
{
    char path[FS_PATH_MAX];
    int len = copy_user_string(upath, path, sizeof(path));
    if (len < 0)
        return (uint32_t)len;
    const struct fs_node *node = fs_lookup(path);
    if (!node)
        return ERR(ENOENT);
    if (node->is_dir)
        return ERR(EISDIR);

    char *strings = kmalloc(TASK_MAX_ARG_BYTES);
    if (!strings)
        return ERR(ENOMEM);
    const char *argv[TASK_MAX_ARGS];
    int argc = 0;
    size_t used = 0;
    uint32_t result = 0;
    for (; uargv; argc++) {
        uint32_t slot = uargv + (uint32_t)argc * 4;
        if (!paging_user_range_ok(slot, 4)) {
            result = ERR(EFAULT);
            break;
        }
        uint32_t uarg = *(const uint32_t *)(uintptr_t)slot;
        if (!uarg)
            break;
        if (argc == TASK_MAX_ARGS) {
            result = ERR(E2BIG);
            break;
        }
        int n = copy_user_string(uarg, strings + used, TASK_MAX_ARG_BYTES - used);
        if (n < 0) {
            result = n == -ENAMETOOLONG ? ERR(E2BIG) : (uint32_t)n;
            break;
        }
        argv[argc] = strings + used;
        used += (size_t)n + 1;
    }
    if (!result) {
        if (argc == 0)
            argv[argc++] = fs_basename(node);
        const char *error = NULL;
        struct task *t = task_create_user(fs_basename(node), node->data, node->size, argc, argv, &error);
        if (t) {
            t->parent = task_current(); /* interrupts are off: it cannot have run yet */
            result = t->pid;
        } else {
            result = strcmp(error, "out of memory") == 0 ? ERR(ENOMEM) : ERR(ENOEXEC);
        }
    }
    kfree(strings);
    return result;
}

static uint32_t sys_wait(uint32_t pid, uint32_t ustatus, uint32_t flags)
{
    if (ustatus && !paging_user_range_ok(ustatus, sizeof(int)))
        return ERR(EFAULT);
    bool nohang = flags & WNOHANG;
    /* While a shell waits for one program, that program owns Ctrl+C. */
    bool foreground = !nohang && (int32_t)pid != WAIT_ANY;
    uint32_t previous = foreground ? console_set_foreground(pid) : 0;
    int code = 0;
    int32_t r = task_wait((int32_t)pid, nohang, &code);
    if (foreground)
        console_set_foreground(previous);
    if (r < 0)
        return ERR(ECHILD);
    if (r > 0 && ustatus)
        *(int *)(uintptr_t)ustatus = code;
    return (uint32_t)r;
}

static uint32_t sys_kill(uint32_t pid)
{
    struct task *t = task_find(pid);
    if (!t || t->state == TASK_DEAD || t->state == TASK_ZOMBIE)
        return ERR(ESRCH);
    if (!t->user)
        return ERR(EPERM);
    return task_kill(pid) ? 0 : ERR(ESRCH);
}

static uint32_t sys_procinfo(uint32_t index, uint32_t ubuf)
{
    if (!paging_user_range_ok(ubuf, sizeof(struct procinfo)))
        return ERR(EFAULT);
    const struct task *t = task_at(index);
    if (!t)
        return 0;
    struct procinfo *info = (struct procinfo *)(uintptr_t)ubuf;
    info->pid = t->pid;
    info->ppid = t->parent ? t->parent->pid : 0xFFFFFFFFu;
    info->state = (uint32_t)t->state;
    info->cpu_ticks = t->cpu_ticks;
    info->user = t->user;
    memcpy(info->name, t->name, sizeof(info->name));
    return 1;
}

static void syscall_handler(struct regs *r)
{
    switch (r->eax) {
    case SYS_EXIT:
        task_exit((int)r->ebx);
    case SYS_WRITE:
        r->eax = sys_write(r->ebx, r->ecx);
        break;
    case SYS_GETPID:
        r->eax = task_current()->pid;
        break;
    case SYS_SLEEP:
        task_sleep_ms(r->ebx);
        r->eax = 0;
        break;
    case SYS_YIELD:
        task_yield();
        r->eax = 0;
        break;
    case SYS_OPEN:
        r->eax = sys_open(r->ebx);
        break;
    case SYS_READ:
        r->eax = sys_read(r->ebx, r->ecx, r->edx);
        break;
    case SYS_CLOSE:
        r->eax = sys_close(r->ebx);
        break;
    case SYS_READDIR:
        r->eax = sys_readdir(r->ebx, r->ecx, r->edx, r->esi);
        break;
    case SYS_SPAWN:
        r->eax = sys_spawn(r->ebx, r->ecx);
        break;
    case SYS_WAIT:
        r->eax = sys_wait(r->ebx, r->ecx, r->edx);
        break;
    case SYS_GETCHAR:
        r->eax = (uint8_t)keyboard_getchar();
        break;
    case SYS_KILL:
        r->eax = sys_kill(r->ebx);
        break;
    case SYS_PROCINFO:
        r->eax = sys_procinfo(r->ebx, r->ecx);
        break;
    default:
        r->eax = (uint32_t)-ENOSYS;
        break;
    }
}

void syscall_init(void)
{
    interrupt_register_handler(SYSCALL_VECTOR, syscall_handler);
}

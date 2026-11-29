#ifndef SYSCALL_H
#define SYSCALL_H

#include <stdint.h>

/* System calls: `int 0x80` with the number in EAX and arguments in EBX, ECX,
   EDX, ESI. The result comes back in EAX; negative values are errors. Keep in
   sync with user/syscalls.inc. */
#define SYS_EXIT 0   /* exit(code)                 never returns          */
#define SYS_WRITE 1  /* write(buf, len)            bytes written, -EFAULT */
#define SYS_GETPID 2 /* getpid()                   pid                    */
#define SYS_SLEEP 3  /* sleep(milliseconds)        0                      */
#define SYS_YIELD 4  /* yield()                    0                      */
#define SYS_OPEN 5   /* open(path)                 fd                     */
#define SYS_READ 6   /* read(fd, buf, len)         bytes read, 0 = end    */
#define SYS_CLOSE 7  /* close(fd)                  0                      */
#define SYS_READDIR 8 /* readdir(path, index, buf, len): name length,
                         0 = no more entries; directories end in '/'     */
#define SYS_SPAWN 9   /* spawn(path, argv)         child pid               */
#define SYS_WAIT 10   /* wait(pid or -1, &status, flags)  pid, 0 (WNOHANG) */
#define SYS_GETCHAR 11 /* getchar()                a key press (blocks)    */
#define SYS_KILL 12   /* kill(pid)                 0; user processes only  */
#define SYS_PROCINFO 13 /* procinfo(index, &info)  1, or 0 past the end    */

#define WNOHANG 1

/* Filled in by SYS_PROCINFO. */
struct procinfo {
    uint32_t pid;
    uint32_t ppid; /* 0xFFFFFFFF = none */
    uint32_t state; /* enum task_state */
    uint32_t cpu_ticks;
    uint32_t user;
    char name[16];
};

#define EPERM 1
#define ENOENT 2
#define ESRCH 3
#define E2BIG 7
#define ENOEXEC 8
#define EBADF 9
#define ECHILD 10
#define ENOMEM 12
#define EFAULT 14
#define ENOTDIR 20
#define EISDIR 21
#define EINVAL 22
#define EMFILE 24
#define ERANGE 34
#define ENAMETOOLONG 36
#define ENOSYS 38

#define SYS_WRITE_MAX 4096

void syscall_init(void);

#endif

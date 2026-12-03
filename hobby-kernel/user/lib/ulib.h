#ifndef ULIB_H
#define ULIB_H

/* A tiny C library for hobby-kernel user programs: system call wrappers,
   a few string functions and printf. System call numbers and error codes
   match the kernel's src/syscall.h. */

#include <stdarg.h>
#include <stddef.h>

#define EPERM 1
#define ENOENT 2
#define ESRCH 3
#define EIO 5
#define E2BIG 7
#define ENOEXEC 8
#define EBADF 9
#define ECHILD 10
#define ENOMEM 12
#define EFAULT 14
#define EBUSY 16
#define EEXIST 17
#define ENOTDIR 20
#define EISDIR 21
#define EINVAL 22
#define EMFILE 24
#define EFBIG 27
#define ENOSPC 28
#define EROFS 30
#define ERANGE 34
#define ENAMETOOLONG 36
#define ENOSYS 38
#define ENOTEMPTY 39

/* open() flags (Linux values). Files under /disk are writable; the rest of
   the tree is the read-only ramdisk. */
#define O_RDONLY 0
#define O_WRONLY 1
#define O_RDWR 2
#define O_CREAT 0x40
#define O_TRUNC 0x200
#define O_APPEND 0x400

/* System calls. Negative results are -errno. */
__attribute__((noreturn)) void exit(int code);
int write(const void *buf, size_t len); /* to stdout: the console, or a file if redirected */
int getpid(void);
int sleep_ms(unsigned ms);
int yield(void);
int open(const char *path, int flags);
int read(int fd, void *buf, size_t len);
int writefd(int fd, const void *buf, size_t len);
int mkdir(const char *path);
int unlink(const char *path); /* a file or an empty directory */
int close(int fd);
/* Name of the index-th entry of a directory (directories end in '/');
   returns the name length, 0 after the last entry. */
int readdir(const char *path, unsigned index, char *buf, size_t len);

/* Processes. spawn runs a program file with a NULL-terminated argv and
   returns the child's pid. wait returns the pid of a finished child (pid or
   -1 for any) and stores its exit code; with WNOHANG it returns 0 if none
   has finished yet. Killed processes exit with code -1. */
#define WNOHANG 1
int spawn(const char *path, char *const argv[]);
/* Like spawn, but the child's stdout goes to the open file fd. */
int spawn_redirect(const char *path, char *const argv[], int fd);
int wait(int pid, int *status, int flags);
int getchar(void); /* blocks for one key press; Ctrl+C arrives as 3 */
int kill(int pid);

struct procinfo {
    unsigned pid;
    unsigned ppid; /* 0xFFFFFFFF = none */
    unsigned state; /* index into proc_state_names */
    unsigned cpu_ticks;
    unsigned user;
    char name[16];
};
extern const char *const proc_state_names[6];
/* Fills info for the index-th process; returns 1, or 0 past the end. */
int procinfo(unsigned index, struct procinfo *info);

/* Strings and memory. */
size_t strlen(const char *s);
int strcmp(const char *a, const char *b);
int atoi(const char *s); /* decimal; stops at the first non-digit */
void *memset(void *dst, int value, size_t n);
void *memcpy(void *dst, const void *src, size_t n);
const char *strerror(int err); /* accepts err or -err */

/* Output. printf supports %c %s %d %u %x %% with '-', '0' and a width. */
int puts(const char *s); /* adds a newline */
int printf(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
int vsnprintf(char *buf, size_t size, const char *fmt, va_list ap);

#endif

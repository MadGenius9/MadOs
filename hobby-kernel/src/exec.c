#include "exec.h"

#include "errno.h"
#include "heap.h"
#include "kstring.h"
#include "vfs.h"

static const char *basename(const char *path)
{
    const char *base = path;
    for (const char *p = path; *p; p++) {
        if (*p == '/' && p[1])
            base = p + 1;
    }
    return base;
}

struct task *exec_spawn(const char *path, int argc, const char *const *argv, int *err)
{
    const uint8_t *data;
    uint32_t size;
    bool allocated;
    int e = vfs_load(path, &data, &size, &allocated);
    if (e) {
        *err = e;
        return NULL;
    }
    const char *name = basename(path);
    const char *default_argv[1] = {name};
    if (argc == 0) {
        argc = 1;
        argv = default_argv;
    }
    const char *message = NULL;
    struct task *t = task_create_user(name, data, size, argc, argv, &message);
    if (allocated)
        kfree((void *)data); /* the loader copied what it needed */
    if (!t) {
        if (strcmp(message, "out of memory") == 0)
            *err = -ENOMEM;
        else if (strcmp(message, "too many or too long arguments") == 0)
            *err = -E2BIG;
        else
            *err = -ENOEXEC;
    }
    return t;
}

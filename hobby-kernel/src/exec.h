#ifndef EXEC_H
#define EXEC_H

#include "task.h"

/* Starts the ELF program at `path` (ramdisk or disk) as a user process.
   With argc == 0, argv[0] becomes the file name. Returns NULL and sets
   *err to a negative errno on failure. */
struct task *exec_spawn(const char *path, int argc, const char *const *argv, int *err);

#endif

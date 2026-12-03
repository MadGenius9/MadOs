/* rm - remove files and empty directories (on /disk). */
#include "ulib.h"

int main(int argc, char **argv)
{
    if (argc < 2) {
        puts("usage: rm PATH...");
        return 2;
    }
    int status = 0;
    for (int i = 1; i < argc; i++) {
        int err = unlink(argv[i]);
        if (err < 0) {
            printf("rm: %s: %s\n", argv[i], strerror(err));
            status = 1;
        }
    }
    return status;
}

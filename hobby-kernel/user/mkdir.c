/* mkdir - create directories (on /disk). */
#include "ulib.h"

int main(int argc, char **argv)
{
    if (argc < 2) {
        puts("usage: mkdir DIR...");
        return 2;
    }
    int status = 0;
    for (int i = 1; i < argc; i++) {
        int err = mkdir(argv[i]);
        if (err < 0) {
            printf("mkdir: %s: %s\n", argv[i], strerror(err));
            status = 1;
        }
    }
    return status;
}

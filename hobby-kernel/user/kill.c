/* kill - stop user processes by pid. */
#include "ulib.h"

int main(int argc, char **argv)
{
    if (argc < 2) {
        puts("usage: kill PID...");
        return 2;
    }
    int status = 0;
    for (int i = 1; i < argc; i++) {
        int err = kill(atoi(argv[i]));
        if (err < 0) {
            printf("kill: %s: %s\n", argv[i], strerror(err));
            status = 1;
        }
    }
    return status;
}

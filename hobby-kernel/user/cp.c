/* cp - copy a file, e.g. from the ramdisk to /disk. */
#include "ulib.h"

int main(int argc, char **argv)
{
    if (argc != 3) {
        puts("usage: cp SOURCE DEST");
        return 2;
    }
    int in = open(argv[1], O_RDONLY);
    if (in < 0) {
        printf("cp: %s: %s\n", argv[1], strerror(in));
        return 1;
    }
    int out = open(argv[2], O_WRONLY | O_CREAT | O_TRUNC);
    if (out < 0) {
        printf("cp: %s: %s\n", argv[2], strerror(out));
        close(in);
        return 1;
    }
    char buf[512];
    int n, total = 0, status = 0;
    while ((n = read(in, buf, sizeof(buf))) > 0) {
        int w = writefd(out, buf, (size_t)n);
        if (w != n) {
            printf("cp: %s: %s\n", argv[2], w < 0 ? strerror(w) : "short write");
            status = 1;
            break;
        }
        total += n;
    }
    if (n < 0) {
        printf("cp: %s: %s\n", argv[1], strerror(n));
        status = 1;
    }
    close(in);
    close(out);
    return status;
}

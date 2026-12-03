/* sh - the user-mode shell. Runs programs from /bin with spawn + wait,
   in the background with a trailing '&', with stdout sent to a file by
   "> FILE" (replace) or ">> FILE" (append). Finished background jobs are
   collected before each prompt so they do not linger as zombies. */
#include "ulib.h"

#define LINE_MAX 128
#define MAX_ARGS 16
#define PATH_MAX 128

/* Reads a line with echo and backspace. Returns -1 if Ctrl+C cancels it. */
static int read_line(char *buf, int max)
{
    int len = 0;
    for (;;) {
        int c = getchar();
        if (c == '\n') {
            write("\n", 1);
            buf[len] = '\0';
            return len;
        }
        if (c == '\b') {
            if (len > 0) {
                len--;
                write("\b", 1);
            }
            continue;
        }
        if (c == 3) {
            write("^C\n", 3);
            return -1;
        }
        if (c < 32 || c == 127)
            continue;
        if (len < max - 1) {
            char ch = (char)c;
            buf[len++] = ch;
            write(&ch, 1);
        }
    }
}

/* Splits at spaces in place; returns the word count or -1 if too many. */
static int split(char *line, char **words, int max)
{
    int n = 0;
    while (*line) {
        while (*line == ' ')
            *line++ = '\0';
        if (!*line)
            break;
        if (n == max)
            return -1;
        words[n++] = line;
        while (*line && *line != ' ')
            line++;
    }
    return n;
}

static void reap_background(void)
{
    int status, pid;
    while ((pid = wait(-1, &status, WNOHANG)) > 0)
        printf("[%d] done (exit code %d)\n", pid, status);
}

static void help(void)
{
    puts("Built-in commands:\n"
         "  help           this text\n"
         "  exit [CODE]    leave the shell\n"
         "Anything else runs /bin/NAME (or a path) with arguments; a final '&'\n"
         "runs it in the background, '> FILE' or '>> FILE' sends its output to a\n"
         "file (on /disk). Ctrl+C stops the program in the foreground.\n"
         "Programs: cat, cp, echo, hello, kill, ls, mkdir, ps, rm, sh, counter,\n"
         "spin, badptr, priv");
}

static void run(int argc, char **argv, int background, const char *out_path, int append)
{
    char path[PATH_MAX];
    size_t len = strlen(argv[0]);
    int absolute = argv[0][0] == '/';
    if (len + 6 > sizeof(path)) {
        printf("sh: %s: name too long\n", argv[0]);
        return;
    }
    if (absolute) {
        memcpy(path, argv[0], len + 1);
    } else {
        memcpy(path, "/bin/", 5);
        memcpy(path + 5, argv[0], len + 1);
    }
    argv[argc] = 0;
    int out = -1;
    if (out_path) {
        out = open(out_path, O_WRONLY | O_CREAT | (append ? O_APPEND : O_TRUNC));
        if (out < 0) {
            printf("sh: %s: %s\n", out_path, strerror(out));
            return;
        }
    }
    int pid = out >= 0 ? spawn_redirect(path, argv, out) : spawn(path, argv);
    if (out >= 0)
        close(out); /* the child has its own copy */
    if (pid < 0) {
        printf("sh: %s: %s\n", argv[0], strerror(pid));
        return;
    }
    if (background) {
        printf("[%d] %s\n", pid, argv[0]);
        return;
    }
    int status;
    if (wait(pid, &status, 0) < 0)
        printf("sh: wait for %d failed\n", pid);
}

int main(void)
{
    char line[LINE_MAX];
    char *argv[MAX_ARGS + 1];
    printf("hobby-kernel user shell (pid %d). Type 'help'.\n", getpid());
    for (;;) {
        reap_background();
        write("sh$ ", 4);
        if (read_line(line, sizeof(line)) < 0)
            continue;
        int background = 0;
        int len = (int)strlen(line);
        while (len && line[len - 1] == ' ')
            line[--len] = '\0';
        if (len && line[len - 1] == '&') {
            background = 1;
            line[--len] = '\0';
        }
        int argc = split(line, argv, MAX_ARGS);
        if (argc < 0) {
            puts("sh: too many arguments");
            continue;
        }
        /* "> FILE" or ">> FILE" at the end redirects stdout. */
        const char *out_path = 0;
        int append = 0;
        if (argc >= 2 && (strcmp(argv[argc - 2], ">") == 0 || strcmp(argv[argc - 2], ">>") == 0)) {
            append = argv[argc - 2][1] == '>';
            out_path = argv[argc - 1];
            argc -= 2;
        }
        if (argc == 0) {
            if (out_path)
                puts("sh: missing command before redirection");
            continue;
        }
        if (strcmp(argv[0], "exit") == 0)
            return argc > 1 ? atoi(argv[1]) : 0;
        if (strcmp(argv[0], "help") == 0) {
            help();
            continue;
        }
        run(argc, argv, background, out_path, append);
    }
}

/* ps - list processes with the procinfo system call. */
#include "ulib.h"

int main(void)
{
    puts("  PID  PPID  STATE     TYPE    TICKS  NAME");
    struct procinfo info;
    for (unsigned i = 0; procinfo(i, &info) == 1; i++) {
        const char *state = info.state < 6 ? proc_state_names[info.state] : "?";
        if (info.ppid == 0xFFFFFFFFu)
            printf("%5u      -  %-8s  %-6s  %5u  %s\n", info.pid, state, info.user ? "user" : "kernel",
                   info.cpu_ticks, info.name);
        else
            printf("%5u  %5u  %-8s  %-6s  %5u  %s\n", info.pid, info.ppid, state, info.user ? "user" : "kernel",
                   info.cpu_ticks, info.name);
    }
    return 0;
}

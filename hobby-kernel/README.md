# hobby-kernel

A small 32-bit x86 kernel written from scratch in freestanding C and NASM,
booted by GRUB via Multiboot2 (or directly by QEMU via Multiboot1). It is an educational project and is **not
part of the MadOS product**: the MadOS image is built from Fedora Kinoite
(see the top-level `README.md`). Nothing in `image/` or `system/` uses this
directory.

## What it does

At boot it brings up, in order (each line is printed with `[ OK ]`):

| Phase | Component | Files |
|---|---|---|
| 2 | Multiboot2 header (plus a Multiboot1 header for `qemu -kernel`), 16 KiB stack, entry point; kernel linked at 1 MiB | `src/boot.asm`, `linker.ld`, `src/multiboot1.c` |
| 3 | `kernel_main`, Makefile, GRUB ISO | `src/kernel.c`, `Makefile`, `grub.cfg` |
| 4 | VGA text driver (0xB8000, colours, scrolling, hardware cursor), `kprintf`, panic; output mirrored to COM1 | `src/vga.c`, `src/kprintf.c`, `src/serial.c` |
| 5 | GDT (flat ring 0/3 segments); IDT with all 32 CPU exceptions and a register dump | `src/gdt.c`, `src/gdt.asm`, `src/idt.c`, `src/isr.asm` |
| 6 | 8259 PIC remapped to vectors 32–47 (spurious IRQ aware); PIT at 100 Hz; PS/2 keyboard (scancode set 1, US layout, Shift/Caps/Ctrl) | `src/pic.c`, `src/pit.c`, `src/keyboard.c` |
| 7 | Bitmap physical memory manager from the Multiboot2 memory map; paging (identity map of 0–8 MiB with page 0 unmapped to catch NULL, recursive page directory, page-fault handler); kernel heap at 0xD0000000 with `kmalloc`/`kcalloc`/`kfree` that grows by mapping PMM frames | `src/pmm.c`, `src/paging.c`, `src/heap.c` |
| 8 | Preemptive multitasking: per-task kernel stacks, context switch by returning a different interrupt frame, round-robin scheduler with 50 ms time slices, sleep, blocking keyboard reads, idle task, kernel threads | `src/task.c`, `src/isr.asm`, `src/sync.h` |
| 9 | User mode: TSS, ring-3 processes with their own page directory (kernel half shared), `int 0x80` system calls with checked user pointers, faults in ring 3 kill only the process | `src/syscall.c`, `src/gdt.c`, `src/paging.c` |
| 10 | Filesystem: initial ramdisk (a tar archive loaded as a boot module, mapped read-only), ELF loader with full header validation, programs run from `/bin` with `argc`/`argv`, `open`/`read`/`close`/`readdir` system calls, a small C library so programs can be written in C | `src/fs.c`, `src/elf.c`, `src/syscall.c`, `user/`, `initrd/`, `tools/mkinitrd.py` |
| 11 | User-mode shell: `/bin/sh` starts at boot; `spawn`/`wait` system calls, parent/child links, zombies kept until the parent collects the exit code, orphans cleaned up, `getchar`, `kill`, `procinfo`; Ctrl+C goes to the foreground program unless a task is reading the keyboard | `user/sh.c`, `src/task.c`, `src/syscall.c`, `src/keyboard.c` |
| 12 | Writable storage: ATA PIO disk driver, hkfs (own on-disk format: superblock, block bitmap, inode table, 12 direct + 1 indirect block per file) mounted at `/disk` through a small VFS, `open` flags, `writefd`/`mkdir`/`unlink`, `>`/`>>` redirection in `sh`, programs runnable from disk | `src/ata.c`, `src/hkfs.c`, `src/vfs.c`, `src/exec.c`, `tools/hkfs.py` |

Then it starts `/bin/sh`, a shell that runs in user mode: type a program
name with arguments (`ls /bin`, `cat /etc/motd`, `ps`), end a line with `&`
to run it in the background, `> FILE` or `>> FILE` to send its output to a
file, `kill PID` to stop one, Ctrl+C for the one in the foreground, `help`,
and `exit [CODE]`.

Everything under `/disk` is on the disk and writable; the rest of the tree
is the read-only ramdisk. For example:

```
sh$ mkdir /disk/notes
sh$ echo hello > /disk/notes/a.txt
sh$ ls /bin >> /disk/notes/a.txt
sh$ cp /bin/hello /disk/hello
sh$ /disk/hello
```

Leaving `sh` drops into the **kernel monitor**, a debug shell built into the
kernel: `help`, `clear`, `echo`, `mem`, `heap`, `memtest`, `uptime`,
`ls [PATH]`, `cat FILE`, `ps`, `run NAME [ARGS...] [&]` (`run sh` starts the
user shell again), `kill PID`, `spawn ticker`, `crash null`, `crash div`,
`reboot`.

## User programs and system calls

Programs are ELF executables in `/bin` of the initial ramdisk, built from
`user/` (C programs link against `user/lib`: `crt0.asm` plus `ulib.c` with
system call wrappers, string functions and `printf`). The ramdisk is
`build/initrd.tar`: `tools/mkinitrd.py` packs `initrd/` (e.g. `/etc/motd`)
and the built programs. GRUB loads it with `module2`, QEMU with `-initrd`.
`run` with no argument lists `/bin`:

| Program | What it shows |
|---|---|
| `sh` | (C) the user-mode shell: `spawn` + `wait`, background jobs, `>`/`>>` redirection, collects finished jobs before each prompt |
| `cp SRC DST` | (C) copies a file, e.g. from the ramdisk to `/disk` |
| `mkdir DIR...`, `rm PATH...` | (C) create directories, remove files and empty directories on `/disk` |
| `ps` | (C) lists processes with `procinfo`, including parent pids and zombies |
| `kill PID...` | (C) stops user processes; kernel tasks are refused (`EPERM`) |
| `cat FILE...` | (C) reads files with `open`/`read`; errors such as a missing file are reported |
| `ls [DIR...]` | (C) lists directories with `readdir` |
| `echo ARGS...` | (C) prints its arguments: `argc`/`argv` passing |
| `hello` | runs in ring 3, calls `getpid` and `write`, exits with code 0 |
| `counter` | prints five lines with `sleep` in between; run two with `&` to see them interleave |
| `spin` | an endless loop with no system calls: the timer still preempts it |
| `badptr` | `write()` and `open()` with a kernel pointer are refused (`-EFAULT`); writing kernel memory directly gets the process killed |
| `priv` | `cli` in ring 3 raises a general protection fault; the process is killed |

System calls use `int 0x80` with the number in EAX and arguments in EBX,
ECX, EDX, ESI (see `src/syscall.h`, `user/syscalls.inc`, `user/lib/ulib.h`):
`exit(code)`, `write(buf, len)`, `getpid()`, `sleep(ms)`, `yield()`,
`open(path)`, `read(fd, buf, len)`, `close(fd)`,
`readdir(path, index, buf, len)`, `spawn(path, argv, stdout_fd)`,
`wait(pid, &status, flags)`, `getchar()`, `kill(pid)`,
`procinfo(index, &info)`, `writefd(fd, buf, len)`, `mkdir(path)`,
`unlink(path)`. `open(path, flags)` takes Linux's `O_RDONLY`, `O_WRONLY`,
`O_RDWR`, `O_CREAT`, `O_TRUNC` and `O_APPEND`. Every pointer and path from user space is
checked against the caller's page tables before the kernel touches it.

## Build and run (Ubuntu / WSL2)

Prerequisites: the `i686-elf` cross-compiler in `PATH` (Phase 1), plus

```sh
sudo apt install nasm grub-pc-bin grub-common xorriso mtools qemu-system-x86
```

```sh
make            # build/kernel.elf and build/initrd.tar
make test       # host unit tests (PMM, heap, tar filesystem, ELF loader) + header checks
make iso        # build/hobby-kernel.iso
make run        # boot in QEMU; serial log appears in this terminal
make run-curses # VGA text in the terminal (WSL2 on Windows 10, SSH, ...)
make run-kernel # boot build/kernel.elf directly, no GRUB/ISO needed
make disk       # build/disk.img, a 4 MiB hkfs disk (run targets create it too)
make smoke      # headless boot test that types into the shell (see below)
```

`make smoke` (`tools/smoke_test.py`) boots QEMU without a window, waits for
`BOOT_OK` on the serial port, then types commands as PS/2 key presses via
the QEMU monitor and checks every answer, over seven boots (the first four
leave `/bin/sh` with `exit` and drive the kernel monitor):

1. `echo` with Shift, an unknown command, `mem`, `memtest`, `heap`,
   `uptime` (compared with the wall clock), `crash null` (page-fault handler).
2. `crash div` (CPU exception handler).
3. Processes: `ps`, a kernel thread ticking while the shell answers, every
   user program above, two background processes at once, a ring-3 busy loop
   that is preempted, listed, killed with `kill` and with Ctrl+C, and leak
   checks (free frames and heap use return to their earlier values).
4. Filesystem: the ramdisk at boot, `ls`/`cat` built in and as C programs,
   `argv` passing, error paths (missing file, directory vs file, unknown
   program, a non-ELF file given to the loader) and a leak check.
5. User shell: built-ins, programs with arguments, `spawn` errors, `ps`
   with parent pids, a background job that is a zombie until the shell
   collects it, `/bin/kill`, Ctrl+C on a foreground program versus at the
   prompt, the exit code reaching the kernel, and a leak check over a whole
   shell session.
6. Disk (on a fresh image): the mount at boot, `mkdir`, `>` and `>>`,
   program output into a file, copying programs to the disk and running
   them, a nested shell loaded from a file that needs the indirect block,
   and the error paths (read-only ramdisk, existing name, non-empty
   directory, missing file).
7. Persistence: after a reboot the files are still there and still run.
   Then, on the host, `tools/hkfs.py fsck` checks the image the kernel
   wrote, and the programs copied to the disk are compared byte for byte
   with the originals.

It saves the VGA screen as `build/screen.png`.
`make smoke-iso` runs the same test against the GRUB ISO.

`make TOOLCHAIN=host` builds with the system `gcc -m32` instead of
`i686-elf-gcc`, which is useful when no cross-compiler is installed.

The ISO boots through GRUB's BIOS (i386-pc) path, which is what QEMU uses by
default. VGA text mode does not exist under UEFI, so a UEFI-only boot would
need a framebuffer console instead.

A successful boot ends with `BOOT_OK` on the serial port, followed by the
shell prompt.

## The disk and hkfs

`build/disk.img` is attached as the primary IDE disk. `make disk` (or any
run target) creates it once and never overwrites it, so files survive
rebuilds and reboots; delete it to start over. `tools/hkfs.py` is a second,
independent implementation of the format: `mkfs`, `ls`, `cat` and `fsck`
(which checks every block pointer, the bitmap against the blocks actually
in use, file sizes, directory entries and inode reachability). hkfs writes
every change straight to the disk, with no cache and no journal, so an
unclean stop in the middle of an operation can leave it inconsistent;
`fsck` will say so.

## Status

- Compiles warning-free with `-Wall -Wextra -Werror` (cross and host
  toolchains). `make test` passes: the PMM, heap, tar filesystem, ELF
  loader and hkfs run on the host under AddressSanitizer/UBSan (the loader
  test feeds it 12 corrupted executables, each of which must be rejected for
  its own reason before anything is mapped; the hkfs test fills the disk,
  writes maximum-size files and checks exact block accounting, then the
  Python `fsck` checks the image it leaves behind), and the Multiboot
  headers are checked.
- **Boots in QEMU 9.2** (`qemu-system-i386 -kernel`, Multiboot1 path) and
  `make smoke` passes all 97 steps.
- **Not yet tested: the GRUB ISO path** (`make iso`, `make run`,
  `make smoke-iso`), because the build environment had no GRUB or xorriso.
  It differs from the tested path only in the loader and in reading the
  Multiboot2 info directly instead of converting Multiboot1 info. Also
  untested on real hardware.

## Memory layout

| Virtual address | What |
|---|---|
| 0x00000000 | unmapped (NULL guard page) |
| 0x00001000–0x007FFFFF | identity map: BIOS area, VGA at 0xB8000, kernel from 0x00100000 (kernel only) |
| 0x40000000–0xBFFFFFFF | user process: ELF segments from 0x40000000, 16 KiB stack (with argv) ending at 0xC0000000 |
| 0xD0000000–0xDFFFFFFF | kernel heap, mapped on demand (kernel only) |
| 0xE0000000–0xEFFFFFFF | initial ramdisk, read-only (kernel only) |
| 0xFFBFF000 | scratch page for editing a page directory that is not loaded |
| 0xFFC00000–0xFFFFFFFF | recursive mapping: page tables, page directory at 0xFFFFF000 |

Every process has its own page directory. The kernel entries are copied
from the kernel's directory and point at the same page tables (the heap's
are created at boot), so kernel mappings are identical everywhere.

The Multiboot2 information structure is read before paging is enabled,
because GRUB may place it above 8 MiB.

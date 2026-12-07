#ifndef KEYBOARD_H
#define KEYBOARD_H

#include <stdbool.h>
#include <stdint.h>

#define CONSOLE_NO_FOREGROUND 0xFFFFFFFFu

/* PS/2 keyboard on IRQ 1, scancode set 1, US layout. Key presses are turned
   into ASCII and queued; Ctrl+letter yields the control code (Ctrl+C = 3). */
void keyboard_init(void);

/* Blocks the calling task until a character arrives. */
char keyboard_getchar(void);

/* Non-blocking: returns true and stores a character if one is queued. */
bool keyboard_trygetchar(char *c);

/* The process a shell is waiting for. Ctrl+C kills it, unless some task is
   blocked reading the keyboard: then that reader gets Ctrl+C (character 3)
   as input, so a shell at its prompt is not killed. Returns the previous
   foreground pid so nested shells can restore it. */
uint32_t console_set_foreground(uint32_t pid);

#endif

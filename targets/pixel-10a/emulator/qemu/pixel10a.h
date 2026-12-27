/*
 * SPDX-License-Identifier: GPL-2.0-or-later
 *
 * Between the Pixel 10a's model, its sound and its window.
 */
#ifndef HW_ARM_PIXEL10A_H
#define HW_ARM_PIXEL10A_H

#include <stdbool.h>
#include <stdint.h>

/* The sound card's control page; its rings follow. Called a hundred times a second. */
void pixel_sound(volatile uint32_t *card);

/* Started as the app: the words to start with, which the app itself makes. */
void pixel_app(int *argc, char ***argv);

/* For the window's title. */
extern bool pixel_headphones;
extern void (*pixel_title_changed)(void);

#endif

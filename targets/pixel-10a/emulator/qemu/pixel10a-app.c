/*
 * SPDX-License-Identifier: GPL-2.0-or-later
 *
 * The app "VioletOS Pixel 10a": its program is this one, so that the window, the Dock and macOS' question about the
 * microphone are the app's own. Beside it, Resources/start.py makes the phone's files, says with which words to start,
 * and carries the phone's connections until this program is gone.
 */
#include "qemu/osdep.h"
#include <CoreFoundation/CoreFoundation.h>
#include <crt_externs.h>
#include <mach-o/dyld.h>
#include <spawn.h>
#include <sys/file.h>
#include "pixel10a.h"

static G_NORETURN void refuse(const char *why)
{
    fprintf(stderr, "%s\n", why);
    if (!getenv("PIXEL_QUIET")) {
        CFStringRef text = CFStringCreateWithCString(NULL, why, kCFStringEncodingUTF8);
        CFUserNotificationDisplayAlert(0, kCFUserNotificationStopAlertLevel, NULL, NULL, NULL, CFSTR("VioletOS Pixel 10a"),
                                       text, NULL, NULL, NULL, NULL);
    }
    exit(1);
}

void pixel_app(int *argc, char ***argv)
{
    char at[PATH_MAX], me[PATH_MAX];
    uint32_t size = sizeof(at);
    if (_NSGetExecutablePath(at, &size) || !realpath(at, me)) {
        return;
    }
    g_autofree char *macos = g_path_get_dirname(me), *contents = g_path_get_dirname(macos);
    g_autofree char *script = g_build_filename(contents, "Resources", "start.py", NULL);
    if (!g_str_has_suffix(macos, ".app/Contents/MacOS") || access(script, R_OK)) {
        return;
    }

    /* What it says comes through the first pipe; the second one ends with this program, however it ends. */
    int words[2], alive[2];
    if (pipe(words) || pipe(alive) || fcntl(words[0], F_SETFD, FD_CLOEXEC) || fcntl(alive[1], F_SETFD, FD_CLOEXEC)) {
        refuse("macOS has no room for another program.");
    }
    g_autofree char *to = g_strdup_printf("%d", words[1]), *from = g_strdup_printf("%d", alive[0]);
    g_autofree char **helper = g_new0(char *, *argc + 4);
    helper[0] = (char *)"/usr/bin/python3";
    helper[1] = script;
    helper[2] = to;
    helper[3] = from;
    memcpy(helper + 4, *argv + 1, (*argc - 1) * sizeof(char *));
    pid_t pid;
    if (posix_spawn(&pid, helper[0], NULL, NULL, helper, *_NSGetEnviron())) {
        refuse("It needs Python 3, which comes with Apple's command line tools: xcode-select --install");
    }
    close(words[1]);
    close(alive[0]);
    GByteArray *said = g_byte_array_new();
    uint8_t part[4096];
    for (ssize_t n; (n = read(words[0], part, sizeof(part))) > 0 || (n < 0 && errno == EINTR);) {
        g_byte_array_append(said, part, MAX(n, 0));
    }
    close(words[0]);
    g_byte_array_append(said, (const uint8_t *)"\0", 1);

    /* The log, the disk, then QEMU's words, each ended by a zero; or one sentence that says why not. */
    GPtrArray *all = g_ptr_array_new();
    for (char *w = (char *)said->data, *end = w + said->len; w < end; w += strlen(w) + 1) {
        g_ptr_array_add(all, w);
    }
    if (all->len < 4) {
        const char *why = g_ptr_array_index(all, 0);
        refuse(*why ? why : "Its helper, start.py, did not start.");
    }
    int log = open(g_ptr_array_index(all, 0), O_WRONLY | O_APPEND);
    if (log >= 0) {
        dup2(log, 1);
        dup2(log, 2);
        close(log);
    }
    /* One phone, one disk: this stays open, and with it the lock, if the helper should end first. */
    int disk = open(g_ptr_array_index(all, 1), O_RDONLY | O_CLOEXEC);
    if (disk < 0 || flock(disk, LOCK_SH | LOCK_NB)) {
        refuse("The emulator is already open.");
    }
    g_ptr_array_remove_range(all, 0, 1);
    g_ptr_array_index(all, 0) = g_strdup(me);
    *argc = all->len - 1; /* the last one is what came after the last zero */
    g_ptr_array_index(all, all->len - 1) = NULL;
    *argv = (char **)all->pdata;
}

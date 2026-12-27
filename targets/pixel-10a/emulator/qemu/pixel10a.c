/*
 * SPDX-License-Identifier: GPL-2.0-or-later
 *
 * A model of a Google Pixel 10a (Tensor G4): only what VioletOS touches, written against the published register facts.
 * What the port has no driver for yet (Wi-Fi, sound, storage) is virtual here and reached through memory it shares with
 * the Mac (../violetos.patch).
 */
#include "qemu/osdep.h"
#include "qemu/error-report.h"
#include "qemu/timer.h"
#include "qemu/units.h"
#include "qapi/error.h"
#include "system/address-spaces.h"
#include "system/reset.h"
#include "system/runstate.h"
#include "system/system.h"
#include "hw/arm/bsa.h"
#include "hw/core/boards.h"
#include "hw/core/irq.h"
#include "hw/core/sysbus.h"
#include "hw/core/qdev-properties.h"
#include "hw/intc/arm_gicv3_common.h"
#include "qobject/qlist.h"
#include "qom/object.h"
#include "target/arm/cpu.h"
#include "target/arm/cpu-qom.h"
#include "target/arm/gtimer.h"
#include "ui/console.h"
#include "ui/input.h"
#include "standard-headers/linux/input.h"
#include "pixel10a.h"

#define TYPE_PIXEL MACHINE_TYPE_NAME("pixel10a")
OBJECT_DECLARE_SIMPLE_TYPE(PixelState, PIXEL)

#define CORES 8
#define NIRQ 960
#define PANEL_W 1080
#define PANEL_H 2424
#define SPLASH 0xfac00000ull
#define CONSOLE 0xfd3ff000ull

/*
 * What no phone has, for the system's network, sound and disk (../violetos.patch, ../start.py): with the property
 * "pages" the memory services share is a file on the Mac, and so are 256 KiB more, which start with Radio's page and
 * the sound card's; with "disk" the disk is one too, so that it is as it was at the next start.
 */
#define SHARED 0xc4000000ull
#define SHARED_SIZE (16 * MiB)
#define EXTRA 0x60000000ull
#define EXTRA_SIZE (256 * KiB)
#define CARD 0x1000
#define DISK 0x900000000ull
#define DISK_SIZE (512 * MiB)

typedef struct Block {
    PixelState *s;
    const char *name;
    uint32_t base, size;
    uint32_t *reg;
    MemoryRegion mr;
} Block;

enum { DECON, DPP, DSIM, ALIVE, CUSTOM, PERIC0, CMU_HSI0, SYSREG_HSI0, SPI, MAILBOX, SRAM, WDT0, WDT1, CMU_PERIC0, I2C, PMU, BLOCKS };

struct PixelState {
    MachineState parent;
    DeviceState *gic;
    MemoryRegion alias[8], mac[3];
    char *pages, *disk;
    volatile uint32_t *card;
    QEMUTimer *sound;
    Block block[BLOCKS];
    hwaddr entry, tree;
    /* display */
    QemuConsole *con;
    QEMUTimer *frame, *done, *log;
    int64_t next_frame;
    uint32_t live[0x100];
    uint32_t brightness, fifo[64], fifo_n;
    uint32_t *glass;
    /* what changed on it since it was last drawn, in rows, and the light it was drawn with */
    unsigned from, to;
    uint32_t drawn_brightness;
    /* touch: the port's two queues, and the transfer the controller is in */
    uint8_t tx[64], rx[64], frame_in[256], frame_out[256];
    unsigned tx_n, rx_r, rx_n, pos;
    bool selected, reset_high, telling, report;
    int64_t alive_at, unselected_at;
    QEMUTimer *scan;
    /* what the hand did and the controller has not told yet, in its order; and the finger as it was last told */
    struct { enum { MOVES, COMES, GOES } what; int x, y; } hand[64];
    unsigned hand_r, hand_n;
    bool finger;
    int finger_x, finger_y;
    int px, py;
    uint8_t point[90];
    /* power chip */
    uint8_t pmic[0x300];
    /* battery */
    uint8_t i2c_out[32], i2c_reg;
    unsigned i2c_n, i2c_r, i2c_send;
    /* set over QMP (qom-set /machine battery-percent 12): thousandths of a degree, good inputs, state */
    uint32_t bat_percent, bat_warmth, bat_inputs, bat_charger;
    /* console */
    uint32_t log_at;
    char line[1024];
    unsigned line_n;
    bool hang;
};

static void note(const char *fmt, ...) G_GNUC_PRINTF(1, 2);
static void note(const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    fprintf(stderr, "[%8.3f] machine: ", qemu_clock_get_ns(QEMU_CLOCK_VIRTUAL) / 1e9);
    vfprintf(stderr, fmt, ap);
    fputc('\n', stderr);
    va_end(ap);
}

static uint32_t *R(PixelState *s, int b, uint32_t off)
{
    return &s->block[b].reg[off / 4];
}
static void line(PixelState *s, int intid, bool on)
{
    qemu_set_irq(qdev_get_gpio_in(s->gic, intid - 32), on);
}
static void hang(PixelState *s, const char *what, uint32_t at)
{
    if (!s->hang) {
        note("HANG: %s at %x, a real phone would stop here", what, at);
        s->hang = true;
        qemu_system_vmstop_request_prepare();
        qemu_system_vmstop_request(RUN_STATE_DEBUG);
    }
}

/* ---- display ---- */
static void decon_irq(PixelState *s)
{
    uint32_t on = *R(s, DECON, 0x60), pend = *R(s, DECON, 0x70);
    line(s, 275, (on & 1) && (on & pend & (1 << 12)));
    line(s, 274, (on & 1) && (on & pend & (1 << 13)));
}
static void take_picture(PixelState *s)
{
    uint32_t base = s->live[0x40 / 4], width = s->live[0x10 / 4] & 0xffffff, size = s->live[0x1c / 4];
    unsigned w = size & 0x3fff, h = size >> 16 & 0x3fff;
    if (w != PANEL_W || h != PANEL_H || width < w) {
        note("the picture's size is wrong: %u x %u, %u a row", w, h, width);
        return;
    }
    for (unsigned y = 0; y < h; y++) {
        uint32_t row[PANEL_W];
        if (address_space_read(&address_space_memory, base + (hwaddr)y * width * 4, MEMTXATTRS_UNSPECIFIED,
                               row, sizeof(row)) != MEMTX_OK) {
            note("the picture is not in memory: %x, row %u", base, y);
            return;
        }
        if (memcmp(s->glass + y * PANEL_W, row, sizeof(row))) {
            memcpy(s->glass + y * PANEL_W, row, sizeof(row));
            s->from = MIN(s->from, y);
            s->to = MAX(s->to, y + 1);
        }
    }
}
static void frame_tick(void *opaque)
{
    PixelState *s = opaque;
    s->next_frame = MAX(s->next_frame + 16666667, qemu_clock_get_ns(QEMU_CLOCK_VIRTUAL) + 1000000);
    timer_mod(s->frame, s->next_frame);
    uint32_t trig = *R(s, DECON, 0x30);
    if ((*R(s, DECON, 0x20) & 0x103) != 0x103 || !(trig & 1) || (trig & 0x10)) {
        return;
    }
    uint32_t *up = R(s, DECON, 0x50);
    if ((*up & (1u << 31)) && (*up & 0x3fff)) {
        memcpy(s->live, s->block[DPP].reg, sizeof(s->live));
        *up = 0;
    }
    ++*R(s, DECON, 4);
    *R(s, DECON, 0x70) |= 1 << 12;
    decon_irq(s);
    take_picture(s);
    timer_mod(s->done, qemu_clock_get_ns(QEMU_CLOCK_VIRTUAL) + 8000000);
}
static void done_tick(void *opaque)
{
    PixelState *s = opaque;
    *R(s, DECON, 0x70) |= 1 << 13;
    decon_irq(s);
}
static bool gfx_update(void *opaque)
{
    PixelState *s = opaque;
    DisplaySurface *surface = qemu_console_surface(s->con);
    if (surface_width(surface) != PANEL_W || surface_height(surface) != PANEL_H) {
        qemu_console_resize(s->con, PANEL_W, PANEL_H);
        surface = qemu_console_surface(s->con);
        s->drawn_brightness = ~0u;
    }
    if (s->drawn_brightness != s->brightness) {
        s->drawn_brightness = s->brightness;
        s->from = 0;
        s->to = PANEL_H;
    }
    if (s->from >= s->to) {
        return true;
    }
    for (unsigned y = s->from; y < s->to; y++) {
        uint32_t *to = (uint32_t *)((uint8_t *)surface_data(surface) + y * surface_stride(surface));
        for (unsigned x = 0; x < PANEL_W; x++) {
            uint32_t p = s->glass[y * PANEL_W + x] & 0xffffff;
            /* as it is from the brightness VioletOS starts with; half as light at none, so it stays readable */
            uint32_t k = 128 + 128 * MIN(s->brightness, 1870) / 1870;
            to[x] = ((p >> 16 & 255) * k >> 8) << 16 | ((p >> 8 & 255) * k >> 8) << 8 | ((p & 255) * k >> 8);
        }
    }
    qemu_console_update(s->con, 0, s->from, PANEL_W, s->to - s->from);
    s->from = PANEL_H;
    s->to = 0;
    return true;
}
static void gfx_invalidate(void *opaque)
{
    ((PixelState *)opaque)->drawn_brightness = ~0u;
}
static const GraphicHwOps gfx_ops = { .invalidate = gfx_invalidate, .gfx_update = gfx_update };

static void dsim_header(PixelState *s, uint32_t v)
{
    uint8_t bytes[64 * 4];
    unsigned n = v >> 8 & 0xffff;
    for (unsigned i = 0; i < s->fifo_n; i++) {
        stl_le_p(bytes + 4 * i, s->fifo[i]);
    }
    if ((v & 0x3f) == 0x39 && n == 3 && s->fifo_n == 1 && bytes[0] == 0x51) {
        s->brightness = bytes[1] << 8 | bytes[2];
        note("panel brightness %u", s->brightness);
    } else {
        note("panel command %08x with %u words, first %08x", v, s->fifo_n, s->fifo_n ? s->fifo[0] : 0);
    }
    s->fifo_n = 0;
}

/* ---- touch controller, behind the SPI port ---- */
static bool touch_powered(PixelState *s)
{
    return (s->pmic[0x12e] & 0x80) && (s->pmic[0x143] & 0x80);
}
static bool touch_awake(PixelState *s)
{
    return touch_powered(s) && s->reset_high && qemu_clock_get_ns(QEMU_CLOCK_VIRTUAL) >= s->alive_at;
}
static void eint(PixelState *s)
{
    bool pend = *R(s, CUSTOM, 0xa00) & 1, masked = *R(s, CUSTOM, 0x900) & 1;
    line(s, 32, pend && !masked);
}
static void touch_line(PixelState *s, bool report)
{
    if (report && !s->report && (*R(s, CUSTOM, 0x700) & 7) == 2) {
        *R(s, CUSTOM, 0xa00) |= 1;
    }
    s->report = report;
    eint(s);
}
static uint16_t crc(const uint8_t *p, unsigned n)
{
    uint16_t c = 0xffff;
    while (n--) {
        c ^= *p++;
        for (int i = 0; i < 8; i++) {
            c = c & 1 ? c >> 1 ^ 0x8408 : c >> 1;
        }
    }
    return c;
}
static uint8_t touch_reg(PixelState *s, uint8_t r)
{
    switch (r) {
    case 0xa3: return 0x56;
    case 0x9f: return 0x72;
    case 0xa6: return 0x11;
    case 0xeb: return s->telling;
    default: return 0;
    }
}
static uint8_t touch_byte(PixelState *s, uint8_t in)
{
    unsigned at = s->pos;
    if (at < sizeof(s->frame_in)) {
        s->frame_in[at] = in;
    }
    s->pos++;
    if (!touch_awake(s)) {
        return 0xff;
    }
    if (at == 3) {
        uint8_t cmd = s->frame_in[1];
        unsigned n = s->frame_in[2] << 8 | in;
        memset(s->frame_out, 0, sizeof(s->frame_out));
        if (cmd == 0xa0 && n + 9 <= sizeof(s->frame_out)) {
            for (unsigned i = 0; i < n; i++) {
                s->frame_out[7 + i] = s->frame_in[0] == 0x01 ? (i < 90 ? s->point[i] : 0) : touch_reg(s, s->frame_in[0] + i);
            }
            stw_le_p(s->frame_out + 7 + n, crc(s->frame_out + 7, n));
        }
        return 0;
    }
    return at < sizeof(s->frame_out) ? s->frame_out[at] : 0;
}
static void touch_select(PixelState *s, bool on)
{
    int64_t now = qemu_clock_get_ns(QEMU_CLOCK_VIRTUAL);
    if (on == s->selected) {
        return;
    }
    s->selected = on;
    if (on) {
        if (now - s->unselected_at < 100000) {
            note("touch: selected again after only %d us", (int)((now - s->unselected_at) / 1000));
        }
        s->pos = 0;
        return;
    }
    s->unselected_at = now;
    if (!touch_awake(s) || s->pos < 8) {
        return;
    }
    if (s->frame_in[1] == 0 && s->frame_in[0] == 0xeb) {
        s->telling = s->frame_in[7];
        note("touch: tells of touches: %d", s->telling);
    } else if (s->frame_in[1] == 0xa0 && s->frame_in[0] == 0x01) {
        touch_line(s, false);
    }
}
static bool spi_clocked(PixelState *s, uint32_t off)
{
    const uint32_t gates[] = { 0x2120, 0x20bc, 0x20fc, 0x2100 };
    for (int i = 0; i < 4; i++) {
        if (!(*R(s, CMU_HSI0, gates[i]) & (1 << 21))) {
            hang(s, "the touch port with a closed clock gate", 0x111d0000 + off);
            return false;
        }
    }
    return true;
}
static void spi_go(PixelState *s)
{
    uint32_t ch = *R(s, SPI, 0);
    if ((ch & 3) != 3 || !s->selected || !s->tx_n) {
        return;
    }
    uint32_t mux = *R(s, CMU_HSI0, 0x101c), div = *R(s, CMU_HSI0, 0x181c) & 0xf;
    double hz = (mux & 1 ? 24.576e6 : 400e6) / (div + 1) / 4;
    static double said;
    if (hz != said) {
        note("touch bus at %.2f MHz%s", hz / 1e6, hz > 20e6 ? ", TOO FAST" : "");
        said = hz;
    }
    if (*R(s, SYSREG_HSI0, 0x1c) != 2) {
        note("the port is not in SPI mode (%x)", *R(s, SYSREG_HSI0, 0x1c));
        return;
    }
    for (unsigned i = 0; i < s->tx_n && s->rx_n < 64; i++) {
        s->rx[(s->rx_r + s->rx_n++) % 64] = touch_byte(s, s->tx[i]);
    }
    s->tx_n = 0;
}
/*
 * The controller looks at the glass 120 times a second. A report that nobody has read yet is not replaced, as it would
 * be on the phone: a Mac that is busy elsewhere may keep the system waiting, and a tap must not get lost in that.
 */
static void scan_tick(void *opaque)
{
    PixelState *s = opaque;
    timer_mod(s->scan, qemu_clock_get_ns(QEMU_CLOCK_VIRTUAL) + 8333333);
    if (!touch_awake(s) || !s->telling) {
        s->hand_n = 0;
        s->finger = false;
        return;
    }
    if (s->report) {
        return;
    }
    int event = s->finger ? 2 : -1;
    for (bool moved = false, told = false; s->hand_n && !told;) {
        int what = s->hand[s->hand_r].what, x = s->hand[s->hand_r].x, y = s->hand[s->hand_r].y;
        if (what == GOES && moved) {
            break; /* where it went first, then that it left */
        }
        s->hand_r = (s->hand_r + 1) % ARRAY_SIZE(s->hand);
        s->hand_n--;
        if (what == COMES || s->finger) {
            told = what != MOVES;
            moved = true;
            event = what == COMES ? 0 : what == GOES ? 1 : 2;
            s->finger = what != GOES;
            s->finger_x = x;
            s->finger_y = y;
        }
    }
    if (event < 0) {
        return;
    }
    int x = s->finger_x, y = s->finger_y;
    if (getenv("PIXEL_TOUCHES")) {
        note("told: finger %s at %d, %d", event == 0 ? "down" : event == 1 ? "up" : "stays", x, y);
    }
    uint8_t p[90] = { 0, 0x21, 0, 0, event << 6 | (x >> 8 & 15), x, y >> 8 & 15, y, 0x37, 9, 9 };
    stl_be_p(p + 84, qemu_clock_get_ms(QEMU_CLOCK_VIRTUAL) * 10);
    memcpy(s->point, p, sizeof(p));
    touch_line(s, true);
}
static void the_hand(PixelState *s, int what)
{
    unsigned at = s->hand_r + s->hand_n - 1;
    if (what != MOVES || !s->hand_n || s->hand[at % ARRAY_SIZE(s->hand)].what != MOVES) {
        if (s->hand_n == ARRAY_SIZE(s->hand)) {
            return;
        }
        s->hand_n++;
        at++;
    }
    at %= ARRAY_SIZE(s->hand);
    s->hand[at].what = what;
    s->hand[at].x = s->px;
    s->hand[at].y = s->py;
}
static void pin_level(PixelState *s, int block, unsigned bank, unsigned pin, bool high)
{
    uint32_t *dat = R(s, block, bank + 4);
    *dat = (*dat & ~(1u << pin)) | (uint32_t)high << pin;
}
static void on_input(DeviceState *dev, QemuConsole *src, QemuInputEvent *e)
{
    PixelState *s = PIXEL(qdev_get_machine());
    if (e->type == INPUT_EVENT_KIND_ABS) {
        int v = e->abs.value;
        if (e->abs.axis == INPUT_AXIS_X) {
            s->px = (int64_t)v * PANEL_W / 0x8000;
        } else {
            s->py = (int64_t)v * PANEL_H / 0x8000;
        }
        the_hand(s, MOVES);
    } else if (e->type == INPUT_EVENT_KIND_BTN && e->btn.button == INPUT_BUTTON_LEFT) {
        if (getenv("PIXEL_TOUCHES")) {
            note("finger %s at %d, %d", e->btn.down ? "down" : "up", (int)s->px, (int)s->py);
        }
        the_hand(s, e->btn.down ? COMES : GOES);
    }
}
static const QemuInputHandler glass_handler = {
    .name = "Pixel glass", .mask = INPUT_EVENT_MASK_ABS | INPUT_EVENT_MASK_BTN, .event = on_input,
};

/*
 * The keys are machine properties, so that a test sets them by name: power, volume-down, volume-up, headphones.
 * The volume keys are pins, as on the phone, and in the sound card's word, where this system looks for them.
 */
static void key_power(Object *o, bool held, Error **e)
{
    pin_level(PIXEL(o), ALIVE, 0x80, 0, !held);
}
static void card_bit(PixelState *s, int word, uint32_t bit, bool on)
{
    s->card[word] = on ? s->card[word] | bit : s->card[word] & ~bit;
}
static void key_down(Object *o, bool held, Error **e)
{
    pin_level(PIXEL(o), ALIVE, 0x80, 1, !held);
    card_bit(PIXEL(o), 0, 2, held);
}
static void key_up(Object *o, bool held, Error **e)
{
    pin_level(PIXEL(o), ALIVE, 0xa0, 2, !held);
    card_bit(PIXEL(o), 0, 1, held);
}
bool pixel_headphones;
void (*pixel_title_changed)(void);
static void set_headphones(Object *o, bool in, Error **e)
{
    card_bit(PIXEL(o), 1, 1, in);
    pixel_headphones = in;
    if (pixel_title_changed) {
        pixel_title_changed();
    }
}
static void sound_tick(void *opaque)
{
    PixelState *s = opaque;
    timer_mod(s->sound, qemu_clock_get_ms(QEMU_CLOCK_REALTIME) + 10);
    pixel_sound(s->card);
}

/*
 * In a window, as in VioletOS' own emulator: P is the power key, the arrows up and down are the volume keys, and H
 * plugs headphones in or out.
 */
static void on_key(DeviceState *dev, QemuConsole *src, QemuInputEvent *e)
{
    Object *s = qdev_get_machine();
    if (getenv("PIXEL_TOUCHES")) {
        note("key %u %s", e->key.key, e->key.down ? "down" : "up");
    }
    switch (e->key.key) {
    case KEY_P:
    case KEY_POWER:
        key_power(s, e->key.down, NULL);
        break;
    case KEY_DOWN:
    case KEY_MINUS:
    case KEY_KPMINUS:
    case KEY_VOLUMEDOWN:
        key_down(s, e->key.down, NULL);
        break;
    case KEY_UP:
    case KEY_EQUAL:
    case KEY_KPPLUS:
    case KEY_VOLUMEUP:
        key_up(s, e->key.down, NULL);
        break;
    case KEY_H:
        if (e->key.down) {
            set_headphones(s, !pixel_headphones, NULL);
        }
        break;
    }
}
static const QemuInputHandler key_handler = {
    .name = "Pixel keys", .mask = INPUT_EVENT_MASK_KEY, .event = on_key,
};

/* ---- the power controller ---- */
static void acpm(PixelState *s, uint32_t bell)
{
    uint32_t *m = s->block[SRAM].reg;
    if (bell != 1 << 2) {
        note("acpm: a doorbell nobody hears: %x", bell);
        return;
    }
    uint32_t *d = m + 0xb000 / 4 + 2 * 18;
    uint32_t *rx_rear = m + d[4] / 4, *rx_front = m + d[5] / 4, *tx_rear = m + d[10] / 4, *tx_front = m + d[11] / 4;
    unsigned len = d[13], size = d[14];
    (void)tx_rear;
    while (*rx_rear != *rx_front) {
        uint32_t *in = m + (d[6] + *rx_rear * size) / 4, *out = m + (d[12] + *tx_front * size) / 4;
        uint8_t type = in[0] >> 8 & 15, chip = in[0] >> 12 & 15, func = in[1] & 15, error = 0, value = 0;
        unsigned reg = in[0] & 0xfff;
        bool clock = reg == 0x200 || reg == 0x201 || (reg >= 0x206 && reg <= 0x20c);
        if (chip != 0 || (!clock && reg != 0x12e && reg != 0x143) || (clock && func && reg != 0x201)) {
            note("acpm: chip %u, page %u, register %03x is none of ours", chip, type, reg);
            error = 1;
        } else if (func == 0) {
            value = s->pmic[reg];
        } else if (func == 2) {
            uint8_t v = in[1] >> 8, mask = in[1] >> 16;
            uint8_t was = s->pmic[reg];
            s->pmic[reg] = (was & ~mask) | (v & mask);
            if (!clock) {
                note("acpm: supply %03x is now %02x", reg, s->pmic[reg]);
            } else if (s->pmic[reg] & ~was & 1) {
                time_t now = time(NULL);
                struct tm t;
                gmtime_r(&now, &t);
                uint8_t time[] = { t.tm_sec, t.tm_min, t.tm_hour, 1 << t.tm_wday, t.tm_mday, t.tm_mon + 1, t.tm_year - 100 };
                memcpy(s->pmic + 0x206, time, sizeof(time));
            }
        } else {
            note("acpm: function %u", func);
            error = 2;
        }
        out[0] = in[0];
        out[1] = value << 8 | (uint32_t)error << 24 | func;
        out[2] = out[3] = 0;
        *rx_rear = (*rx_rear + 1) % len;
        *tx_front = (*tx_front + 1) % len;
    }
}

/* ---- the battery's bus ---- */
static bool i2c_clocked(PixelState *s, uint32_t off)
{
    const uint32_t gates[] = { 0x2098, 0x209c, 0x20e4 };
    for (int i = 0; i < 3; i++) {
        if (!(*R(s, CMU_PERIC0, gates[i]) & (1 << 21))) {
            hang(s, "the battery's bus with a closed clock gate", 0x108d0000 + off);
            return false;
        }
    }
    return true;
}
static uint16_t gauge(PixelState *s, uint8_t reg)
{
    switch (reg) {
    case 0x00: return 0;
    case 0x07: return s->bat_percent << 8 | 0x80;
    case 0x1b: return (uint16_t)(int16_t)((int)s->bat_warmth * 256 / 1000);
    case 0x21: return 0x6243;
    case 0x3d: return 0;
    }
    note("i2c: gauge register %02x", reg);
    return 0xffff;
}
static void i2c_run(PixelState *s, uint32_t run)
{
    unsigned chip = *R(s, I2C, 0x70) >> 10 & 0x7f, n = run & 0xffff;
    uint32_t ctl = *R(s, I2C, 0);
    if (!(run & 1u << 31)) {
        return;
    }
    if (!(*R(s, I2C, 0x40) & 1u << 31) || (ctl & 9) != 9 || (*R(s, I2C, 4) & 3) != 3) {
        note("i2c: a transfer without automatic mode, or the queues off");
    }
    if (chip != 0x36 && chip != 0x66 && chip != 0x69) {
        *R(s, I2C, 0x24) |= 1 << 10;
        return;
    }
    if (!(run & 1 << 16)) {
        if (n != 1 || !(ctl & 1 << 7)) {
            note("i2c: WRITES %u bytes to chip %x", n, chip);
        }
        s->i2c_send = n;
        return;
    }
    if (!(ctl & 1 << 6) || !(run & 1 << 17) || n > sizeof(s->i2c_out)) {
        note("i2c: a read of %u bytes without the receiver or a stop", n);
        return;
    }
    for (unsigned i = 0; i < n; i++) {
        uint8_t b = 0xff, reg = s->i2c_reg + i;
        if (chip == 0x36) {
            b = gauge(s, s->i2c_reg + i / 2) >> (i & 1 ? 8 : 0);
        } else if (chip == 0x66) {
            b = reg == 0x62 ? 1 : reg == 0x63 ? 18 : 0xff;
        } else {
            b = reg == 0xb6 ? s->bat_inputs : reg == 0xb8 ? 0x30 | s->bat_charger : 0xff;
        }
        s->i2c_out[i] = b;
    }
    s->i2c_r = 0;
    s->i2c_n = n;
    *R(s, I2C, 0x24) |= 1 << 7;
}

/* ---- registers ---- */
static void needs_power(PixelState *s, Block *b, hwaddr off)
{
    int i = b - s->block, status = i == DPP ? 0x1d84 : i == DECON || i == DSIM ? 0x1d04 :
        i == CMU_HSI0 || i == SYSREG_HSI0 || i == SPI ? 0x2a84 : 0;
    if (status && !*R(s, PMU, status)) {
        note("%s: %x touched without power: the phone would hang here", b->name, (unsigned)off);
    }
}

static uint64_t mmio_read(void *opaque, hwaddr off, unsigned size)
{
    Block *b = opaque;
    PixelState *s = b->s;
    needs_power(s, b, off);
    uint32_t v = b->reg[off / 4];
    switch (b - s->block) {
    case DPP:
        if (off >= 0x400 && off < 0x800) {
            v = s->live[(off - 0x400) / 4];
        }
        break;
    case DSIM:
        if (off == 0x68) {
            v = 1 << 10 | (s->fifo_n ? 0 : 1 << 8);
        }
        break;
    case CUSTOM:
        if (off == 4) {
            v = (v & ~1u) | !s->report;
        }
        break;
    case SPI:
        if (!spi_clocked(s, off)) {
            return 0;
        }
        if (off == 0x14) {
            v = 1 << 25 | s->rx_n << 15 | s->tx_n << 6;
        } else if (off == 0x1c) {
            v = 0;
            if (s->rx_n) {
                v = s->rx[s->rx_r];
                s->rx_r = (s->rx_r + 1) % 64;
                s->rx_n--;
            } else {
                note("spi: read from an empty queue");
            }
        }
        break;
    case I2C:
        if (!i2c_clocked(s, off)) {
            return 0;
        }
        if (off == 0x30) {
            v = s->i2c_n ? s->i2c_n << 16 : 1 << 24;
        } else if (off == 0x38) {
            v = 0;
            if (s->i2c_n) {
                v = s->i2c_out[s->i2c_r++];
                s->i2c_n--;
            } else {
                note("i2c: read from an empty queue");
            }
        }
        break;
    }
    return v;
}
static void mmio_write(void *opaque, hwaddr off, uint64_t value, unsigned size)
{
    Block *b = opaque;
    PixelState *s = b->s;
    uint32_t v = value, was = b->reg[off / 4];
    needs_power(s, b, off);
    if (size != 4) {
        note("%s: a write of %u bytes at %x", b->name, size, (unsigned)off);
    }
    b->reg[off / 4] = v;
    switch (b - s->block) {
    case DECON:
        if (off == 0x70) {
            b->reg[off / 4] = was & ~v;
        } else if (off == 0x20 && v != was) {
            note("decon: global control %x -> %x", was, v);
        } else if (off == 0x30 && v != was) {
            note("decon: trigger %x -> %x", was, v);
        }
        decon_irq(s);
        break;
    case DSIM:
        if (off == 0x5c && s->fifo_n < 64) {
            s->fifo[s->fifo_n++] = v;
        } else if (off == 0x58) {
            dsim_header(s, v);
        }
        break;
    case ALIVE:
        if (off == 0x84 || off == 0xa4) {
            b->reg[off / 4] = was; /* inputs */
        }
        break;
    case CUSTOM:
        if (off == 0xa00) {
            b->reg[off / 4] = was & ~v;
        }
        eint(s);
        break;
    case PERIC0:
        if (off == 0x24 || off == 0x20) {
            bool high = (b->reg[0x20 / 4] >> 4 & 15) == 1 && (b->reg[0x24 / 4] >> 1 & 1);
            if (high && !s->reset_high) {
                s->alive_at = qemu_clock_get_ns(QEMU_CLOCK_VIRTUAL) + 200 * SCALE_MS;
                s->telling = false;
                note("touch: out of reset%s", touch_powered(s) ? "" : ", WITHOUT POWER");
            }
            s->reset_high = high;
        }
        break;
    case CMU_HSI0:
        if (v != was) {
            note("cmu_hsi0 +%x: %x -> %x", (unsigned)off, was, v);
        }
        break;
    case SPI:
        if (!spi_clocked(s, off)) {
            return;
        }
        if (off == 0 && (v & 1 << 5)) {
            s->tx_n = s->rx_n = s->rx_r = 0;
        } else if (off == 0xc) {
            touch_select(s, !(v & 1));
        } else if (off == 0x18) {
            if (s->tx_n == 64) {
                note("spi: the send queue is full");
            } else {
                s->tx[s->tx_n++] = v;
            }
        }
        spi_go(s);
        break;
    case MAILBOX:
        if (off == 0x40) {
            acpm(s, v);
        }
        break;
    case CMU_PERIC0:
        if (v != was) {
            note("cmu_peric0 +%x: %x -> %x", (unsigned)off, was, v);
        }
        break;
    case I2C:
        if (!i2c_clocked(s, off)) {
            return;
        }
        if (off == 0x24) {
            *R(s, I2C, 0x24) = was & ~v;
        } else if (off == 0x44) {
            i2c_run(s, v);
        } else if (off == 0x34 && s->i2c_send) {
            s->i2c_reg = v;
            if (!--s->i2c_send) {
                *R(s, I2C, 0x24) |= 1 << 7;
            }
        } else if (off == 0x60 || off == 0x64 || off == 0x68) {
            note("i2c: the bus's timing changed");
        }
        break;
    case WDT0:
    case WDT1:
        if (off == 0 && v != was) {
            note("%s: %x -> %x", b->name, was, v);
        }
        break;
    }
}
static const MemoryRegionOps mmio_ops = {
    .read = mmio_read, .write = mmio_write, .endianness = DEVICE_LITTLE_ENDIAN,
    .valid = { .min_access_size = 1, .max_access_size = 4 }, .impl = { .min_access_size = 1, .max_access_size = 4 },
};

/* What the RAM console holds, as it is written. */
static void log_tick(void *opaque)
{
    PixelState *s = opaque;
    uint32_t head[3];
    timer_mod(s->log, qemu_clock_get_ns(QEMU_CLOCK_VIRTUAL) + 5 * SCALE_MS);
    address_space_read(&address_space_memory, CONSOLE, MEMTXATTRS_UNSPECIFIED, head, 12);
    unsigned room = 0x10000 - 12;
    if (head[0] != 0x43474244 || head[1] > room) {
        return;
    }
    while (s->log_at != head[1]) {
        char c;
        if (s->log_at >= room) {
            s->log_at = 0;
            continue;
        }
        address_space_read(&address_space_memory, CONSOLE + 12 + s->log_at++, MEMTXATTRS_UNSPECIFIED, &c, 1);
        if (c == '\n' || s->line_n == sizeof(s->line) - 1) {
            s->line[s->line_n] = 0;
            fprintf(stderr, "[%8.3f] %s\n", qemu_clock_get_ns(QEMU_CLOCK_VIRTUAL) / 1e9, s->line);
            s->line_n = 0;
        } else if (c != '\r') {
            s->line[s->line_n++] = c;
        }
    }
}

static PixelState *the_phone;
static void last_words(Notifier *n, void *data)
{
    log_tick(the_phone);
    fprintf(stderr, "[%8.3f] machine: %s\n", qemu_clock_get_ns(QEMU_CLOCK_VIRTUAL) / 1e9, "switched off");
}
static Notifier at_the_end = { .notify = last_words };

static void put(hwaddr at, const void *p, size_t n)
{
    address_space_write(&address_space_memory, at, MEMTXATTRS_UNSPECIFIED, p, n);
}

/* What the bootloader does: the picture, the image, the device tree, then the first processor. */
static void pixel_reset(void *opaque)
{
    PixelState *s = opaque;
    MachineState *ms = MACHINE(s);
    g_autofree char *boot = NULL, *tree = NULL;
    gsize n, tn;
    CPUState *cs;

    CPU_FOREACH(cs) {
        cpu_reset(cs);
    }
    if (!ms->kernel_filename || !g_file_get_contents(ms->kernel_filename, &boot, &n, NULL)) {
        error_report("-kernel boot.img");
        exit(1);
    }
    if (n < 4096 || memcmp(boot, "ANDROID!", 8) || ldl_le_p(boot + 40) != 4) {
        error_report("not a boot image of version 4");
        exit(1);
    }
    uint32_t size = ldl_le_p(boot + 8);
    if (size + 4096 > n || ldl_le_p(boot + 12) || memcmp(boot + 4096 + 56, "ARM\x64", 4)) {
        error_report("the boot image does not hold one arm64 kernel");
        exit(1);
    }
    g_autofree uint8_t *dirt = g_malloc(64 * MiB);
    memset(dirt, 0xa5, 64 * MiB); /* memory is never empty after a restart */
    for (hwaddr at = 0x80000000; at < 0xb6000000; at += 64 * MiB) {
        put(at, dirt, MIN(64 * MiB, 0xb6000000 - at));
    }
    put(0xc0000000, dirt, 64 * MiB);
    put(0xd0000000, dirt, 64 * MiB);
    memset(dirt, 0, 12);
    put(CONSOLE, dirt, 12); /* its last words were told already */
    memset(dirt, 0xa5, 12);
    s->log_at = s->line_n = 0;
    s->card[0] = 0;
    put(s->entry, boot + 4096, size);
    put(s->entry + 0x17f0000, dirt, 0x50000); /* seen on a Pixel: something writes here */
    if (!ms->dtb || !g_file_get_contents(ms->dtb, &tree, &tn, NULL)) {
        error_report("-dtb phone.dtb");
        exit(1);
    }
    put(s->tree, tree, tn);
    for (unsigned y = 0; y < PANEL_H; y++) {
        uint32_t row[PANEL_W];
        for (unsigned x = 0; x < PANEL_W; x++) {
            row[x] = 0xff000000 | (x * 40 / PANEL_W) << 16 | (y * 60 / PANEL_H) << 8 | 40;
        }
        put(SPLASH + y * sizeof(row), row, sizeof(row));
    }

    for (int i = 0; i < BLOCKS; i++) {
        memset(s->block[i].reg, 0, s->block[i].size);
    }
    /* Which parts of the chip the bootloader left on: all, or without those PIXEL_OFF names (d, h). */
    const char *off = getenv("PIXEL_OFF") ? getenv("PIXEL_OFF") : "";
    *R(s, PMU, 0x1d04) = *R(s, PMU, 0x1d84) = !strchr(off, 'd');
    *R(s, PMU, 0x2a84) = !strchr(off, 'h');
    *R(s, DECON, 0x20) = 0x133;
    *R(s, DECON, 0x30) = 0x3070;
    *R(s, DPP, 0x08) = 4 << 8 | 1;
    *R(s, DPP, 0x10) = PANEL_W;
    *R(s, DPP, 0x14) = PANEL_H;
    *R(s, DPP, 0x1c) = PANEL_H << 16 | PANEL_W;
    *R(s, DPP, 0x40) = SPLASH;
    memcpy(s->live, s->block[DPP].reg, sizeof(s->live));
    s->brightness = 1870;
    take_picture(s);
    *R(s, ALIVE, 0x84) = 3;
    *R(s, ALIVE, 0xa4) = 4;
    *R(s, CUSTOM, 0x900) = 0xff;
    *R(s, CUSTOM, 0) = 0xf; /* as the last start left it */
    *R(s, CMU_HSI0, 0x181c) = 7;
    *R(s, SYSREG_HSI0, 0x1c) = 0;
    *R(s, SPI, 0xc4) = 1;
    s->pmic[0x12e] = 0x3c;
    s->pmic[0x143] = 0x2c;
    s->pmic[0x200] = 2;
    s->pmic[0x201] = 0x10;
    *R(s, I2C, 0) = 0x49;
    *R(s, I2C, 0xc4) = 0;
    uint32_t *m = s->block[SRAM].reg;
    m[0xa000 / 4 + 2] = 0xb000;
    m[0xa000 / 4 + 6] = 12;
    for (unsigned c = 0; c < 12; c++) {
        uint32_t *d = m + 0xb000 / 4 + c * 18, at = 0x10000 + c * 0x1000;
        d[0] = c;
        d[4] = at;
        d[5] = at + 4;
        d[6] = at + 0x100;
        d[10] = at + 8;
        d[11] = at + 12;
        d[12] = at + 0x800;
        d[13] = 16;
        d[14] = 16;
    }
    s->reset_high = s->telling = s->report = s->selected = false;
    s->unselected_at = -SCALE_MS;
    s->hand_n = 0;
    s->finger = false;
    s->fifo_n = s->rx_n = s->rx_r = s->tx_n = 0;
    s->next_frame = qemu_clock_get_ns(QEMU_CLOCK_VIRTUAL) + 16666667;
    timer_mod(s->frame, s->next_frame);
    timer_mod(s->scan, qemu_clock_get_ns(QEMU_CLOCK_VIRTUAL) + 8333333);
    timer_mod(s->log, qemu_clock_get_ns(QEMU_CLOCK_VIRTUAL) + SCALE_MS);

    ARMCPU *cpu = ARM_CPU(first_cpu);
    cpu_set_pc(CPU(cpu), s->entry);
    cpu->env.xregs[0] = s->tree;
    arm_rebuild_hflags(&cpu->env);
    note("bootloader: image at %" PRIx64 ", tree at %" PRIx64 "", s->entry, s->tree);
}

static void from_mac(PixelState *s, int i, const char *name, hwaddr at, uint64_t size, const char *path, uint64_t offset)
{
    MemoryRegion *mr = &s->mac[i];
    if (path) {
        memory_region_init_ram_from_file(mr, OBJECT(s), name, size, 0, RAM_SHARED, path, offset, &error_fatal);
    } else if (at == EXTRA) {
        memory_region_init_ram(mr, OBJECT(s), name, size, &error_fatal);
    } else {
        return; /* the phone's own memory is there */
    }
    memory_region_add_subregion_overlap(get_system_memory(), at, mr, 1);
}

static void make_gic(PixelState *s)
{
    QList *regions = qlist_new();
    s->gic = qdev_new(gicv3_class_name());
    qdev_prop_set_uint32(s->gic, "revision", 3);
    qdev_prop_set_uint32(s->gic, "num-cpu", CORES);
    qdev_prop_set_uint32(s->gic, "num-irq", NIRQ + 32);
    qdev_prop_set_bit(s->gic, "has-security-extensions", false);
    qlist_append_int(regions, CORES);
    qdev_prop_set_array(s->gic, "redist-region-count", regions);
    object_property_set_link(OBJECT(s->gic), "sysmem", OBJECT(get_system_memory()), &error_fatal);
    qdev_prop_set_bit(s->gic, "has-lpi", true);
    SysBusDevice *bus = SYS_BUS_DEVICE(s->gic);
    sysbus_realize_and_unref(bus, &error_fatal);
    sysbus_mmio_map(bus, 0, 0x10400000);
    sysbus_mmio_map(bus, 1, 0x10440000);
    for (int i = 0; i < CORES; i++) {
        DeviceState *cpu = DEVICE(qemu_get_cpu(i));
        int base = NIRQ + i * 32;
        const int timers[] = {
            [GTIMER_PHYS] = 30, [GTIMER_VIRT] = 27, [GTIMER_HYP] = 26, [GTIMER_SEC] = 29, [GTIMER_HYPVIRT] = 28,
        };
        for (int t = 0; t < ARRAY_SIZE(timers); t++) {
            qdev_connect_gpio_out(cpu, t, qdev_get_gpio_in(s->gic, base + timers[t]));
        }
        sysbus_connect_irq(bus, i, qdev_get_gpio_in(cpu, ARM_CPU_IRQ));
        sysbus_connect_irq(bus, i + CORES, qdev_get_gpio_in(cpu, ARM_CPU_FIQ));
        sysbus_connect_irq(bus, i + 2 * CORES, qdev_get_gpio_in(cpu, ARM_CPU_VIRQ));
        sysbus_connect_irq(bus, i + 3 * CORES, qdev_get_gpio_in(cpu, ARM_CPU_VFIQ));
    }
}

static void pixel_init(MachineState *ms)
{
    PixelState *s = PIXEL(ms);
    MemoryRegion *mem = get_system_memory();
    static const struct { uint32_t base, size; const char *name; } blocks[BLOCKS] = {
        [DECON] = { 0x19470000, 0x10000, "decon" }, [DPP] = { 0x19900000, 0x10000, "dpp" },
        [DSIM] = { 0x19440000, 0x10000, "dsim" }, [ALIVE] = { 0x154d0000, 0x1000, "gpio_alive" },
        [CUSTOM] = { 0x15060000, 0x1000, "gpio_custom" }, [PERIC0] = { 0x10840000, 0x1000, "gpio_peric0" },
        [CMU_HSI0] = { 0x11000000, 0x8000, "cmu_hsi0" }, [SYSREG_HSI0] = { 0x11021000, 0x1000, "sysreg_hsi0" },
        [SPI] = { 0x111d0000, 0x1000, "spi" }, [MAILBOX] = { 0x15110000, 0x1000, "mailbox" },
        [SRAM] = { 0x15700000, 0x58000, "acpm" }, [WDT0] = { 0x10060000, 0x1000, "watchdog0" },
        [WDT1] = { 0x10070000, 0x1000, "watchdog1" },
        [CMU_PERIC0] = { 0x10800000, 0x8000, "cmu_peric0" }, [I2C] = { 0x108d0000, 0x1000, "i2c6" },
        [PMU] = { 0x15460000, 0x10000, "pmu" },
    };
    /* RAM as the phone has it: 2 GiB at 0x80000000 without the pieces no one may touch, and 6 GiB high up. */
    static const struct { hwaddr at, size; } ram[] = {
        { 0x80000000, 0x36200000 }, { 0xc0000000, 0x20000000 }, { 0xe3800000, 0x1c800000 }, { 0x880000000, 0x180000000 },
    };

    if (ms->smp.cpus != CORES) {
        error_report("-smp 8");
        exit(1);
    }
    s->entry = 0x80000000;
    s->tree = 0x8a000000;
    for (int i = 0; i < CORES; i++) {
        Object *cpu = object_new(ms->cpu_type);
        CPU(cpu)->cpu_index = i;
        object_property_set_int(cpu, "mp-affinity", (uint64_t)i << 8, &error_fatal);
        if (object_property_find(cpu, "cntfrq")) {
            object_property_set_int(cpu, "cntfrq", 24576000, &error_fatal);
        }
        if (object_property_find(cpu, "has_el3")) {
            object_property_set_bool(cpu, "has_el3", false, &error_fatal);
        }
        object_property_set_int(cpu, "psci-conduit", QEMU_PSCI_CONDUIT_SMC, &error_fatal);
        object_property_set_bool(cpu, "start-powered-off", i != 0, &error_fatal);
        object_property_set_link(cpu, "memory", OBJECT(mem), &error_fatal);
        qdev_realize(DEVICE(cpu), NULL, &error_fatal);
        object_unref(cpu);
    }
    for (int i = 0; i < ARRAY_SIZE(ram); i++) {
        hwaddr from = ram[i].at < 0x100000000ull ? ram[i].at - 0x80000000 : ram[i].at - 0x880000000ull + 2 * GiB;
        memory_region_init_alias(&s->alias[i], OBJECT(s), "ram", ms->ram, from, ram[i].size);
        memory_region_add_subregion(mem, ram[i].at, &s->alias[i]);
    }
    from_mac(s, 0, "shared", SHARED, SHARED_SIZE, s->pages, 0);
    from_mac(s, 1, "extra", EXTRA, EXTRA_SIZE, s->pages, SHARED_SIZE);
    from_mac(s, 2, "disk", DISK, DISK_SIZE, s->disk, 0);
    s->card = memory_region_get_ram_ptr(&s->mac[1]) + CARD;
    make_gic(s);
    for (int i = 0; i < BLOCKS; i++) {
        Block *b = &s->block[i];
        *b = (Block){ .s = s, .name = blocks[i].name, .base = blocks[i].base, .size = blocks[i].size };
        b->reg = g_malloc0(b->size);
        memory_region_init_io(&b->mr, OBJECT(s), &mmio_ops, b, b->name, b->size);
        memory_region_add_subregion(mem, b->base, &b->mr);
    }
    s->glass = g_malloc0(PANEL_W * PANEL_H * 4);
    s->con = qemu_graphic_console_create(NULL, 0, &gfx_ops, s);
    qemu_console_resize(s->con, PANEL_W, PANEL_H);
    s->frame = timer_new_ns(QEMU_CLOCK_VIRTUAL, frame_tick, s);
    s->done = timer_new_ns(QEMU_CLOCK_VIRTUAL, done_tick, s);
    s->scan = timer_new_ns(QEMU_CLOCK_VIRTUAL, scan_tick, s);
    s->log = timer_new_ns(QEMU_CLOCK_VIRTUAL, log_tick, s);
    qemu_input_handler_activate(qemu_input_handler_register(NULL, &glass_handler));
    qemu_input_handler_activate(qemu_input_handler_register(NULL, &key_handler));
    s->sound = timer_new_ms(QEMU_CLOCK_REALTIME, sound_tick, s);
    timer_mod(s->sound, qemu_clock_get_ms(QEMU_CLOCK_REALTIME) + 10);
    qemu_register_reset(pixel_reset, s);
    the_phone = s;
    qemu_register_shutdown_notifier(&at_the_end);
}

static void pixel_instance_init(Object *o)
{
    PixelState *s = PIXEL(o);
    s->bat_percent = 73;
    s->bat_warmth = 27500;
    s->bat_inputs = 0x40;
    s->bat_charger = 1;
}
#define PATH(name) \
    static char *get_##name(Object *o, Error **e) { return g_strdup(PIXEL(o)->name); } \
    static void set_##name(Object *o, const char *v, Error **e) { g_free(PIXEL(o)->name); PIXEL(o)->name = g_strdup(v); }
PATH(pages)
PATH(disk)
static void pixel_class_init(ObjectClass *oc, const void *data)
{
    MachineClass *mc = MACHINE_CLASS(oc);
    mc->init = pixel_init;
    mc->desc = "Google Pixel 10a, as far as VioletOS uses it";
    mc->default_cpu_type = ARM_CPU_TYPE_NAME("cortex-a710");
    mc->default_ram_size = 8 * GiB;
    mc->default_ram_id = "ram";
    mc->default_cpus = mc->min_cpus = mc->max_cpus = CORES;
    object_class_property_add_bool(oc, "power", NULL, key_power);
    object_class_property_add_bool(oc, "volume-down", NULL, key_down);
    object_class_property_add_bool(oc, "volume-up", NULL, key_up);
    object_class_property_add_bool(oc, "headphones", NULL, set_headphones);
    object_class_property_add_str(oc, "pages", get_pages, set_pages);
    object_class_property_add_str(oc, "disk", get_disk, set_disk);
    object_class_property_add_uint32_ptr(oc, "battery-percent", offsetof(PixelState, bat_percent), OBJ_PROP_FLAG_READWRITE);
    object_class_property_add_uint32_ptr(oc, "battery-warmth", offsetof(PixelState, bat_warmth), OBJ_PROP_FLAG_READWRITE);
    object_class_property_add_uint32_ptr(oc, "battery-inputs", offsetof(PixelState, bat_inputs), OBJ_PROP_FLAG_READWRITE);
    object_class_property_add_uint32_ptr(oc, "battery-charger", offsetof(PixelState, bat_charger), OBJ_PROP_FLAG_READWRITE);
}
static const TypeInfo pixel_info = {
    .name = TYPE_PIXEL, .parent = TYPE_MACHINE, .instance_size = sizeof(PixelState),
    .instance_init = pixel_instance_init, .class_init = pixel_class_init,
};
static void pixel_register(void)
{
    type_register_static(&pixel_info);
}
type_init(pixel_register);

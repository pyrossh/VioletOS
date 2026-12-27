/*
 * SPDX-License-Identifier: GPL-2.0-or-later
 *
 * The sound card of VioletOS' QEMU target (targets/qemu/audio.rs), played and recorded by the Mac: the system writes
 * 48 kHz stereo into one ring and reads 16 kHz mono from another.
 *
 * For tests: PIXEL_QUIET plays without a sound, PIXEL_SOUND=FILE keeps what was played (raw 16-bit samples), and
 * PIXEL_MIC=tone records 440 Hz in place of the microphone.
 */
#import <AVFoundation/AVFoundation.h>
#import <AudioToolbox/AudioToolbox.h>
#include "pixel10a.h"

/* The control page's words; the first two are the Mac's to write, and RECORDED and HEARD. */
enum { MAGIC = 2, OUTPUT = 3, WRITTEN = 5, RING = 7, RECORD = 12, RECORDED = 13, HEARD = 17 };
enum { FRAMES = 480, BUFFERS = 4, MIC_SAMPLES = 4096, MIC_RATE = 16000 };
/* The app this runs in (Info.plist): only it has told macOS what the microphone is for. */
#define APP "local.violetos.pixel10a"

static volatile uint32_t *card;
static AudioQueueRef out, in;
static bool out_on, ready;
static CFAbsoluteTime called; /* when the Mac last asked for sound */
static uint32_t heard, quiet_for;
/* Since the sound went on: frames the system wrote, frames of silence after them, and those it still went on after. */
static unsigned played, waited, late;
static FILE *copy;

static const AudioStreamBasicDescription stereo = {
    .mSampleRate = 48000, .mFormatID = kAudioFormatLinearPCM,
    .mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
    .mBytesPerPacket = 4, .mFramesPerPacket = 1, .mBytesPerFrame = 4, .mChannelsPerFrame = 2, .mBitsPerChannel = 16,
};
static const AudioStreamBasicDescription mono = {
    .mSampleRate = MIC_RATE, .mFormatID = kAudioFormatLinearPCM,
    .mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
    .mBytesPerPacket = 2, .mFramesPerPacket = 1, .mBytesPerFrame = 2, .mChannelsPerFrame = 1, .mBitsPerChannel = 16,
};

static bool playing(void)
{
    return card[MAGIC] == 0x31445541 && (card[OUTPUT] & 1);
}

/* Played up to here: the system stays 60 ms ahead of it. */
static void hear(uint32_t at)
{
    __atomic_store_n(&heard, at, __ATOMIC_RELAXED);
    __atomic_store_n(&card[HEARD], at, __ATOMIC_RELEASE);
}

static void play(void *unused, AudioQueueRef queue, AudioQueueBufferRef buffer)
{
    int16_t *to = buffer->mAudioData;
    const volatile int16_t *ring = (const volatile int16_t *)(card + 1024);
    static CFAbsoluteTime since;
    CFAbsoluteTime now = CFAbsoluteTimeGetCurrent();
    uint32_t size = playing() && card[RING] <= 8192 ? card[RING] : 0;
    uint32_t written = __atomic_load_n(&card[WRITTEN], __ATOMIC_ACQUIRE);
    uint32_t at = __atomic_load_n(&heard, __ATOMIC_RELAXED);
    if (size && written - at > size) {
        at = written - size / 4; /* a stall: go on with what is new */
    }
    /*
     * Some apps write their sound just in time, 20 ms and then the next 20: it starts, and goes on after a gap,
     * with 50 ms in hand, or 50 ms after its beginning when it is shorter than that.
     */
    if (!ready && size && at != written) {
        since = since ?: now;
        ready = written - at >= 5 * FRAMES || now - since > 0.05;
    }
    for (int i = 0; i < FRAMES; i++) {
        bool some = ready && size && at != written;
        to[2 * i] = some ? ring[2 * (at % size)] : 0;
        to[2 * i + 1] = some ? ring[2 * (at % size) + 1] : 0;
        at += some;
        if (some && played) { late += waited; }
        waited = some ? 0 : waited + 1;
        played += some;
    }
    if (!size || at == written) {
        ready = false;
        since = 0;
    }
    if (size) {
        hear(at);
    }
    called = now;
    if (copy) {
        fwrite(to, 4, FRAMES, copy);
        fflush(copy);
    }
    buffer->mAudioDataByteSize = FRAMES * 4;
    AudioQueueEnqueueBuffer(queue, buffer, 0, NULL);
}

static void speaker(void)
{
    static bool failed;
    uint32_t written = __atomic_load_n(&card[WRITTEN], __ATOMIC_ACQUIRE);
    bool wanted = playing();
    if (!wanted) {
        hear(written);
    } else if (failed || (out_on && CFAbsoluteTimeGetCurrent() - called > 0.5)) {
        hear(heard + MIN(written - heard, FRAMES)); /* a Mac that plays nothing: the system goes on in time */
    }
    if (!wanted && !out_on) {
        return;
    }
    if (wanted && !out_on && !failed) {
        OSStatus error = 0;
        if (!out) {
            const char *path = getenv("PIXEL_SOUND");
            copy = path ? fopen(path, "wb") : NULL;
            error = AudioQueueNewOutput(&stereo, play, NULL, NULL, NULL, 0, &out);
            if (!error && getenv("PIXEL_QUIET")) {
                AudioQueueSetParameter(out, kAudioQueueParam_Volume, 0);
            }
            for (int i = 0; !error && i < BUFFERS; i++) {
                AudioQueueBufferRef buffer;
                error = AudioQueueAllocateBuffer(out, FRAMES * 4, &buffer);
                if (!error) {
                    play(NULL, out, buffer);
                }
            }
        }
        error = error ?: AudioQueueStart(out, NULL);
        failed = error;
        out_on = !error;
        called = CFAbsoluteTimeGetCurrent();
        fprintf(stderr, "sound: %s\n", error ? "this Mac plays none" : "on");
    } else if (out_on) {
        quiet_for = wanted ? 0 : quiet_for + 1;
        if (quiet_for > 30) {
            quiet_for = 0;
            out_on = false;
            AudioQueuePause(out);
            fprintf(stderr, "sound: off, after %u ms with %u ms of gaps\n", played / 48, late / 48);
            played = waited = late = 0;
        }
    }
}

static void put(const int16_t *samples, unsigned n)
{
    volatile int16_t *ring = (volatile int16_t *)(card + 9 * 1024);
    uint32_t at = card[RECORDED];
    for (unsigned i = 0; i < n; i++) {
        ring[at++ % MIC_SAMPLES] = samples ? samples[i] : 0;
    }
    __atomic_store_n(&card[RECORDED], at, __ATOMIC_RELEASE);
}
static void record(void *unused, AudioQueueRef queue, AudioQueueBufferRef buffer, const AudioTimeStamp *when, UInt32 n,
                   const AudioStreamPacketDescription *none)
{
    put(buffer->mAudioData, buffer->mAudioDataByteSize / 2);
    AudioQueueEnqueueBuffer(queue, buffer, 0, NULL);
}

static void microphone(void)
{
    static enum { UNASKED, ASKED, ALLOWED, REFUSED } answer;
    static double told; /* in samples, for the stand-ins */
    static CFAbsoluteTime since;
    if (!(card[RECORD] & 1)) {
        if (in) {
            AudioQueueDispose(in, true);
            in = NULL;
            fprintf(stderr, "microphone: off\n");
        }
        since = 0;
        return;
    }
    if (in) {
        return;
    }
    const char *stand_in = getenv("PIXEL_MIC"), *app = getenv("__CFBundleIdentifier");
    if (answer == UNASKED && !stand_in) {
        /* macOS ends a program that asks and whose app does not say what for. */
        if (!app || strcmp(app, APP)) {
            answer = REFUSED;
            fprintf(stderr, "microphone: silence, for this was not started as an app\n");
        } else {
            answer = ASKED;
            [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio completionHandler:^(BOOL yes) {
                answer = yes ? ALLOWED : REFUSED;
                fprintf(stderr, "microphone: %s\n", yes ? "allowed" : "not allowed, so silence");
            }];
        }
    }
    if (answer == ALLOWED) {
        OSStatus error = AudioQueueNewInput(&mono, record, NULL, NULL, NULL, 0, &in);
        for (int i = 0; !error && i < BUFFERS; i++) {
            AudioQueueBufferRef buffer;
            error = AudioQueueAllocateBuffer(in, MIC_RATE / 50 * 2, &buffer) ?: AudioQueueEnqueueBuffer(in, buffer, 0, NULL);
        }
        error = error ?: AudioQueueStart(in, NULL);
        fprintf(stderr, "microphone: %s\n", error ? "this Mac has none" : "on");
        if (!error) {
            return;
        }
        answer = REFUSED;
        if (in) {
            AudioQueueDispose(in, true);
            in = NULL;
        }
    }
    /* Until it is allowed, or without one: silence, or a tone for tests, at the pace of a microphone. */
    CFAbsoluteTime now = CFAbsoluteTimeGetCurrent();
    if (!since) {
        since = now;
        told = 0;
    }
    int16_t some[MIC_RATE / 10];
    unsigned n = MIN((now - since) * MIC_RATE - told, MIC_RATE / 10);
    for (unsigned i = 0; i < n; i++) {
        some[i] = stand_in ? 8000 * sin(2 * M_PI * 440 * (told + i) / MIC_RATE) : 0;
    }
    told += n;
    put(some, n);
}

void pixel_sound(volatile uint32_t *page)
{
    card = page;
    speaker();
    microphone();
}

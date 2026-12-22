#pragma once

#include <limits.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>
#include <time.h>

#ifdef __linux__
#include <linux/futex.h>
#include <sys/syscall.h>
#include <unistd.h>
#endif

// Single producer (decoder), single consumer (AAudio callback), interleaved PCM16.
typedef struct {
    int16_t* samples;
    uint32_t capacity, capacityMask, channels;
    atomic_uint readFrames, writtenFrames, targetFrames, underruns;
    atomic_uint waiters, wakeSeq;
    // Consumer only. Zero restart limit waits for the full target, as at startup.
    // After an early restart remember how much actually built up, until the target is reached.
    uint32_t restartLimitFrames, shortFillFrames;
    bool primed;
} AudioQueue;

static inline uint32_t audioQueueWrap(const AudioQueue* queue, uint32_t index) {
    return queue->capacityMask ? (index & queue->capacityMask) : (index % queue->capacity);
}

static inline void audioQueueInitChannels(AudioQueue* queue, int16_t* samples, uint32_t capacity, uint32_t target,
        uint32_t channels) {
    queue->samples = samples;
    queue->capacity = capacity;
    queue->capacityMask = (capacity > 1 && (capacity & (capacity - 1)) == 0) ? (capacity - 1) : 0;
    queue->channels = channels;
    queue->restartLimitFrames = queue->shortFillFrames = 0;
    queue->primed = false;
    atomic_init(&queue->readFrames, 0);
    atomic_init(&queue->writtenFrames, 0);
    atomic_init(&queue->targetFrames, target < capacity ? target : capacity);
    atomic_init(&queue->underruns, 0);
    atomic_init(&queue->waiters, 0);
    atomic_init(&queue->wakeSeq, 0);
}

static inline void audioQueueInit(AudioQueue* queue, int16_t* samples, uint32_t capacity, uint32_t target) {
    audioQueueInitChannels(queue, samples, capacity, target, 2);
}

static inline void audioQueueWake(AudioQueue* queue) {
    atomic_fetch_add_explicit(&queue->wakeSeq, 1, memory_order_seq_cst);
    if (atomic_load_explicit(&queue->waiters, memory_order_seq_cst) > 0) {
#ifdef __linux__
        syscall(SYS_futex, &queue->wakeSeq, FUTEX_WAKE | FUTEX_PRIVATE_FLAG, INT_MAX, NULL, NULL, 0);
#endif
    }
}

static inline void audioQueueWait(AudioQueue* queue, uint32_t seq, uint64_t timeoutNs) {
#ifdef __linux__
    struct timespec rel = {
        (time_t)(timeoutNs / 1000000000ull),
        (long)(timeoutNs % 1000000000ull)
    };
    syscall(SYS_futex, &queue->wakeSeq, FUTEX_WAIT | FUTEX_PRIVATE_FLAG, (int)seq, &rel, NULL, 0);
#else
    struct timespec rel = {0, timeoutNs > 1000000ull ? 1000000L : (long)timeoutNs};
    nanosleep(&rel, NULL);
#endif
}

static inline uint32_t audioQueueWrite(AudioQueue* queue, const int16_t* samples, uint32_t frames) {
    uint32_t written = atomic_load_explicit(&queue->writtenFrames, memory_order_relaxed);
    uint32_t read = atomic_load_explicit(&queue->readFrames, memory_order_acquire);
    uint32_t queued = written - read;
    // Allow writing up to the full ring capacity; targetFrames is only the priming reserve
    // and drift-trim target, while AndroidAudioRenderer enforces the network + ring queue cap.
    uint32_t freeFrames = queued < queue->capacity ? queue->capacity - queued : 0;
    uint32_t count = frames < freeFrames ? frames : freeFrames;
    if (!count) return 0;
    uint32_t offset = audioQueueWrap(queue, written);
    uint32_t first = count < queue->capacity - offset ? count : queue->capacity - offset;
    uint32_t channels = queue->channels;
    memcpy(queue->samples + (size_t)offset * channels, samples, (size_t)first * channels * sizeof(int16_t));
    if (count > first) {
        memcpy(queue->samples, samples + (size_t)first * channels, (size_t)(count - first) * channels * sizeof(int16_t));
    }
    atomic_store_explicit(&queue->writtenFrames, written + count, memory_order_release);
    return count;
}

// Fills samples with frames frames, silence where the queue has none; returns the queued frames played.
static inline uint32_t audioQueueRead(AudioQueue* queue, int16_t* samples, uint32_t frames) {
    uint32_t read = atomic_load_explicit(&queue->readFrames, memory_order_relaxed);
    uint32_t written = atomic_load_explicit(&queue->writtenFrames, memory_order_acquire);
    uint32_t available = written - read;
    uint32_t channels = queue->channels;
    if (!queue->primed) {
        // The target must be a reserve, not just a limit on the writer. Consuming
        // the first packet immediately leaves burst/packet timing differences as
        // recurring gaps, even after the underrun policy increases the target.
        uint32_t target = atomic_load_explicit(&queue->targetFrames, memory_order_relaxed);
        // If a short refill ran dry again, rebuild the full reserve. Never take the shortcut
        // with less than one complete callback, including on variable-size drivers.
        bool earlyRestart = queue->restartLimitFrames && !queue->shortFillFrames &&
                available >= queue->restartLimitFrames && available >= frames;
        if (available < target && !earlyRestart) {
            memset(samples, 0, (size_t)frames * channels * sizeof(int16_t));
            return 0;
        }
        queue->shortFillFrames = available < target ? available : 0;
        queue->primed = true;
    } else if (queue->shortFillFrames) {
        uint32_t target = atomic_load_explicit(&queue->targetFrames, memory_order_relaxed);
        if (available >= target) queue->shortFillFrames = 0;
        else if (available > queue->shortFillFrames) queue->shortFillFrames = available;
    }
    uint32_t count = available < frames ? available : frames;
    uint32_t offset = audioQueueWrap(queue, read);
    uint32_t first = count < queue->capacity - offset ? count : queue->capacity - offset;
    memcpy(samples, queue->samples + (size_t)offset * channels, (size_t)first * channels * sizeof(int16_t));
    if (count > first) {
        memcpy(samples + (size_t)first * channels, queue->samples, (size_t)(count - first) * channels * sizeof(int16_t));
    }
    if (count < frames) {
        memset(samples + (size_t)count * channels, 0, (size_t)(frames - count) * channels * sizeof(int16_t));
        // Count a starvation once, then wait for a usable reserve before resuming.
        // Counting every silent callback would inflate the adaptive buffer size.
        atomic_fetch_add_explicit(&queue->underruns, 1, memory_order_relaxed);
        queue->primed = false;
    }
    if (count > 0) {
        // Dekker pair with writeAudioFrames(): seq_cst store of readFrames followed by seq_cst
        // load of waiters guarantees either the blocked writer observes the freed space or this
        // callback observes waiters > 0 and wakes it, while avoiding a dirtying atomic RMW on
        // wakeSeq in the common waiters == 0 real-time callback path.
        atomic_store_explicit(&queue->readFrames, read + count, memory_order_seq_cst);
        if (atomic_load_explicit(&queue->waiters, memory_order_seq_cst) > 0) {
            audioQueueWake(queue);
        }
    } else {
        atomic_store_explicit(&queue->readFrames, read, memory_order_release);
    }
    return count;
}

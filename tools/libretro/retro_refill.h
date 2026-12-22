#pragma once

#include <chrono>
#include <cstddef>
#include <cstdint>
#include <vector>

enum class RefillTrigger { event, poll, batch };

// One per core frame. Remember the first callback that would lose
// samples, even when polling is disabled or playback hasn't started.
struct BatchTiming {
    size_t frames = 0, free_before = 0, submitted = 0;
    std::chrono::steady_clock::time_point start, finish;
    bool polled = false, ready = false;

    bool first_overflow(size_t incoming, size_t available) {
        if (frames || incoming <= available) return false;
        frames = incoming;
        free_before = available;
        return true;
    }
};

// A gap ends when the padding query returns. The refill that follows
// belongs to the next gap, even when a frame snapshot falls in between.
struct RefillTiming {
    std::chrono::steady_clock::time_point checked;
    int64_t gap_ns = 0, previous_refill_ns = 0;
    int64_t wait_ns = 0, last_wait_ns = 0, padding_ns = 0, refill_ns = 0;
    int64_t pump_ns = 0, core_ns = 0;
    uint64_t waits = 0;
    uint32_t padding = 0, queued_before = 0, submitted = 0, silence = 0;
    RefillTrigger trigger = RefillTrigger::event;

    int64_t other_ns() const { return gap_ns - previous_refill_ns - wait_ns - padding_ns; }
};

class RefillLog {
public:
    explicit RefillLog(std::size_t frames) { rows_.reserve(frames * 4); }

    // Include timer wakes and unsuccessful polls between audio events.
    void waited(std::chrono::nanoseconds elapsed) {
        ++pending_.waits;
        pending_.last_wait_ns = elapsed.count();
        pending_.wait_ns += elapsed.count();
    }

    // These are parts of other_ns(). Several frames can pass between checks.
    void ran_frame(std::chrono::nanoseconds pump, std::chrono::nanoseconds core) {
        pending_.pump_ns += pump.count();
        pending_.core_ns += core.count();
    }

    RefillTiming& pending() { return pending_; }

    void finish(std::chrono::nanoseconds refill_time) {
        // Bound memory even if a device repeatedly signals a full buffer.
        if (rows_.size() == 1'000'000) return;
        pending_.refill_ns = refill_time.count();
        rows_.push_back(pending_);
        pending_ = {};
        pending_.previous_refill_ns = refill_time.count();
    }

    const std::vector<RefillTiming>& rows() const { return rows_; }

private:
    RefillTiming pending_;
    std::vector<RefillTiming> rows_;
};

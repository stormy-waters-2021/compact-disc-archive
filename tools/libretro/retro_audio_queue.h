#pragma once

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <vector>

// All sizes count stereo frames.
class PreviewAudioQueue {
public:
    static constexpr unsigned default_prebuffer_ms = 40;
    static constexpr unsigned capacity_ms = 80;
    static constexpr size_t channels = 2;

    PreviewAudioQueue(size_t endpoint, unsigned rate, unsigned prebuffer_ms)
        : startup_(endpoint + rate * prebuffer_ms / 1000),
          limit_(endpoint + rate * capacity_ms / 1000) {
        samples_.reserve(limit_ * channels);
    }

    bool ready() const { return size() >= startup_; }
    size_t size() const { return samples_.size() / channels; }
    size_t free_frames() const { return limit_ - size(); }
    const int16_t* data() const { return samples_.data(); }
    uint64_t dropped() const { return dropped_; }

    void push(const int16_t* samples, size_t frames) {
        if (!samples || !frames) return;
        const size_t accepted = std::min(frames, free_frames());
        samples_.insert(samples_.end(), samples, samples + accepted * channels);
        dropped_ += frames - accepted;
    }

    // Only consume frames after Windows accepts the buffer.
    void consume(size_t frames) {
        samples_.erase(samples_.begin(), samples_.begin() + static_cast<ptrdiff_t>(frames * channels));
    }

private:
    size_t startup_, limit_;
    std::vector<int16_t> samples_;
    uint64_t dropped_ = 0;
};

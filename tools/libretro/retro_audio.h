#pragma once

#include "retro_audio_queue.h"
#include "retro_refill.h"
#include <windows.h>
#include <audioclient.h>
#include <wrl/client.h>
#include <chrono>
#include <cstdint>
#include <optional>

struct AudioSnapshot {
    uint64_t submitted = 0, silent = 0, dropped = 0, queued = 0;
    uint64_t render_checks = 0, empty_checks = 0;
    int64_t max_render_gap_ns = 0;
    uint64_t position = 0, qpc_100ns = 0;
    bool clock_valid = false;
};

// The preview thread owns the stream, including any in-callback refill.
class PreviewAudio {
public:
    PreviewAudio() = default;
    ~PreviewAudio();
    PreviewAudio(const PreviewAudio&) = delete;
    PreviewAudio& operator=(const PreviewAudio&) = delete;

    bool open(double sample_rate, bool measure, unsigned prebuffer_ms);
    void push(const int16_t* samples, size_t frames) { queue_->push(samples, frames); }
    size_t free_frames() const { return queue_->free_frames(); }
    bool can_refill_without_silence() const { return started_ && queue_->size() >= buffer_frames_; }
    bool start_if_ready();
    HANDLE event() const { return started_ ? ready_ : nullptr; }
    bool render(RefillLog* refills, RefillTrigger trigger);
    bool poll(RefillLog* refills, RefillTrigger trigger, bool& ready);
    bool snapshot(AudioSnapshot& result);
    uint64_t clock_frequency() const { return frequency_; }
    UINT32 buffer_frames() const { return buffer_frames_; }
    std::chrono::steady_clock::time_point start_time() const { return start_time_; }
    void report() const;

private:
    bool submit(UINT32 frames);

    bool initialized_com_ = false;
    bool started_ = false;
    HANDLE ready_ = nullptr;
    Microsoft::WRL::ComPtr<IAudioClient> client_;
    Microsoft::WRL::ComPtr<IAudioRenderClient> renderer_;
    Microsoft::WRL::ComPtr<IAudioClock> clock_;
    uint64_t frequency_ = 0;
    std::chrono::steady_clock::time_point start_time_, last_render_;
    int64_t max_render_gap_ns_ = 0;
    UINT32 buffer_frames_ = 0;
    std::optional<PreviewAudioQueue> queue_;
    uint64_t submitted_ = 0;
    uint64_t silent_ = 0;
    uint64_t empty_checks_ = 0;
    uint64_t render_checks_ = 0;
};

#define NOMINMAX
#include "retro_audio.h"
#include <mmdeviceapi.h>
#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>

static constexpr size_t channels = PreviewAudioQueue::channels;
static constexpr size_t frame_bytes = channels * sizeof(int16_t);

static bool audio_ok(HRESULT result, const char* action) {
    if (SUCCEEDED(result)) return true;
    std::fprintf(stderr, "Cannot %s (WASAPI error 0x%08lX)\n", action,
                 static_cast<unsigned long>(result));
    return false;
}

PreviewAudio::~PreviewAudio() {
    if (started_) client_->Stop();
    clock_.Reset();
    renderer_.Reset();
    client_.Reset();
    if (ready_) CloseHandle(ready_);
    if (initialized_com_) CoUninitialize();
}

bool PreviewAudio::open(double sample_rate, bool measure, unsigned prebuffer_ms) {
    if (!std::isfinite(sample_rate) || sample_rate < 8000 || sample_rate > 192000) {
        std::fprintf(stderr, "Invalid core audio sample rate: %g\n", sample_rate);
        return false;
    }
    const auto rate = static_cast<DWORD>(std::lround(sample_rate));
    if (!audio_ok(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED), "initialize audio COM")) {
        return false;
    }
    initialized_com_ = true;

    Microsoft::WRL::ComPtr<IMMDeviceEnumerator> enumerator;
    Microsoft::WRL::ComPtr<IMMDevice> device;
    if (!audio_ok(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_INPROC_SERVER,
                                   IID_PPV_ARGS(enumerator.GetAddressOf())), "open audio enumerator") ||
        !audio_ok(enumerator->GetDefaultAudioEndpoint(eRender, eConsole, device.GetAddressOf()),
                  "find default audio output") ||
        !audio_ok(device->Activate(__uuidof(IAudioClient), CLSCTX_INPROC_SERVER, nullptr,
                                  reinterpret_cast<void**>(client_.GetAddressOf())), "open audio output")) {
        return false;
    }

    WAVEFORMATEX pcm{};
    pcm.wFormatTag = WAVE_FORMAT_PCM;
    pcm.nChannels = channels;
    pcm.nSamplesPerSec = rate;
    pcm.wBitsPerSample = 16;
    pcm.nBlockAlign = frame_bytes;
    pcm.nAvgBytesPerSec = rate * pcm.nBlockAlign;
    // Let the shared audio engine convert the core's PCM to the endpoint mix format.
    constexpr DWORD flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK |
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    ready_ = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    if (!ready_) {
        std::fprintf(stderr, "Cannot create audio event (Windows error %lu)\n", GetLastError());
        return false;
    }
    if (!audio_ok(client_->Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, &pcm, nullptr),
                  "initialize shared audio output") ||
        !audio_ok(client_->SetEventHandle(ready_), "set audio event") ||
        !audio_ok(client_->GetBufferSize(&buffer_frames_), "get audio buffer size") ||
        !audio_ok(client_->GetService(IID_PPV_ARGS(renderer_.GetAddressOf())), "get audio renderer")) {
        return false;
    }

    if (measure) {
        if (!audio_ok(client_->GetService(IID_PPV_ARGS(clock_.GetAddressOf())), "get audio clock") ||
            !audio_ok(clock_->GetFrequency(&frequency_), "get audio clock frequency")) return false;
        if (!frequency_) {
            std::fputs("Invalid audio clock frequency\n", stderr);
            return false;
        }
    }

    queue_.emplace(buffer_frames_, rate, prebuffer_ms);
    std::fprintf(stderr, "WASAPI stereo at %lu Hz, %u-frame endpoint buffer, %u ms extra prebuffer\n",
                 rate, buffer_frames_, prebuffer_ms);
    return true;
}

bool PreviewAudio::start_if_ready() {
    if (started_ || !queue_->ready()) return true;
    if (!submit(buffer_frames_) || !audio_ok(client_->Start(), "start audio output")) return false;
    if (clock_) start_time_ = last_render_ = std::chrono::steady_clock::now();
    started_ = true;
    return true;
}

bool PreviewAudio::poll(RefillLog* refills, RefillTrigger trigger, bool& ready) {
    using Clock = std::chrono::steady_clock;
    const auto begin = refills ? Clock::now() : Clock::time_point{};
    const auto result = WaitForSingleObject(ready_, 0);
    if (result == WAIT_FAILED) {
        std::fprintf(stderr, "Audio event wait failed (Windows error %lu)\n", GetLastError());
        return false;
    }
    if (refills) refills->waited(Clock::now() - begin);
    ready = result == WAIT_OBJECT_0;
    return ready ? render(refills, trigger) : result == WAIT_TIMEOUT;
}

bool PreviewAudio::render(RefillLog* refills, RefillTrigger trigger) {
    using Clock = std::chrono::steady_clock;
    const auto begin = refills ? Clock::now() : Clock::time_point{};
    UINT32 padding = 0;
    if (!audio_ok(client_->GetCurrentPadding(&padding), "get audio buffer padding")) return false;
    std::chrono::nanoseconds gap{};
    if (clock_) {
        const auto now = Clock::now();
        gap = now - last_render_;
        max_render_gap_ns_ = std::max(max_render_gap_ns_, gap.count());
        last_render_ = now;
    }
    ++render_checks_;
    if (!padding) ++empty_checks_;
    const auto requested = buffer_frames_ - padding;
    if (!refills) return !requested || submit(requested);

    const auto queued = static_cast<UINT32>(queue_->size());
    if (requested && !submit(requested)) return false;
    const auto elapsed = requested ? Clock::now() - last_render_ : Clock::duration::zero();
    auto& check = refills->pending();
    check.checked = last_render_;
    check.gap_ns = gap.count();
    check.trigger = trigger;
    check.padding_ns = std::chrono::nanoseconds(last_render_ - begin).count();
    check.padding = padding;
    check.queued_before = queued;
    check.submitted = queued - static_cast<UINT32>(queue_->size());
    check.silence = requested - check.submitted;
    refills->finish(elapsed);
    return true;
}

bool PreviewAudio::submit(UINT32 frames) {
    BYTE* buffer = nullptr;
    if (!audio_ok(renderer_->GetBuffer(frames, &buffer), "get render buffer")) return false;
    const size_t available = std::min<size_t>(frames, queue_->size());
    if (available) {
        std::memcpy(buffer, queue_->data(), available * frame_bytes);
        if (available < frames) {
            std::memset(buffer + available * frame_bytes, 0, (frames - available) * frame_bytes);
        }
    }
    const DWORD flags = available ? 0 : AUDCLNT_BUFFERFLAGS_SILENT;
    if (!audio_ok(renderer_->ReleaseBuffer(frames, flags), "submit render buffer")) return false;
    queue_->consume(available);
    submitted_ += available;
    silent_ += frames - available;
    return true;
}

bool PreviewAudio::snapshot(AudioSnapshot& result) {
    result = {submitted_, silent_, queue_->dropped(), queue_->size(),
              render_checks_, empty_checks_, max_render_gap_ns_};
    max_render_gap_ns_ = 0;
    if (!started_) return true;
    // WASAPI pairs the stream position with its own timestamp. A delayed
    // S_FALSE reading is unsuitable for estimating the rate.
    const auto status = clock_->GetPosition(&result.position, &result.qpc_100ns);
    result.clock_valid = status == S_OK;
    return audio_ok(status, "read audio clock");
}

void PreviewAudio::report() const {
    if (!started_) std::fputs("Audio ended before the playback buffer filled\n", stderr);
    std::fprintf(stderr, "WASAPI sample frames: %llu submitted, %llu silence, %llu dropped, "
                         "%zu queued at exit\n", submitted_, silent_, queue_->dropped(), queue_->size());
    std::fprintf(stderr, "WASAPI endpoint buffer empty at %llu/%llu render checks\n",
                 empty_checks_, render_checks_);
}

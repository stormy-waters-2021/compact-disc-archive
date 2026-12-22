// Windows x64 research frontend for the PCSX-ReARMed Libretro core.
// Read-only CDLA playback, extracted playlist checks and core comparisons.
#define NOMINMAX
#include "retro_audio.h"
#include "retro_window.h"
#include <algorithm>
#include <atomic>
#include <charconv>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <io.h>
#include <iterator>
#include <memory>
#include <sstream>
#include <string>
#include <string_view>
#include <thread>
#include <vector>

static int64_t (*cdla_size)(const char*);
static int64_t (*cdla_read)(const char*, uint64_t, void*, size_t);
static int64_t (*cdla_read_stats)(uint64_t*);
static int64_t (*cdla_finish)(const char*);
static int64_t (*cdla_close)();
static std::atomic<bool> bin_read_failed{false};
static const char* chd_path;
static uint32_t (*core_crc32)(uint32_t, const void*, size_t);
static unsigned pixel_bytes = 2;
using Clock = std::chrono::steady_clock;

struct BinTiming {
    uint64_t calls = 0, bytes = 0;
    std::chrono::nanoseconds elapsed{};
};

// Only synchronous reads belong inside the preview thread's core duration.
// A core worker can use the VFS concurrently without touching the frame log.
static thread_local BinTiming* preview_reads;

struct retro_vfs_file_handle {
    std::string path;
    int64_t size;
    int64_t pos = 0;
    std::FILE* chd = nullptr;
};
using File = retro_vfs_file_handle;

static const char* member(const char* path) {
    return path[0] == '.' && (path[1] == '/' || path[1] == '\\') ? path + 2 : path;
}

static retro_vfs_interface filesystem() {
    retro_vfs_interface v{};
    v.open = [](const char* path, unsigned mode, unsigned) -> File* {
        if (!path || mode != RETRO_VFS_FILE_ACCESS_READ) return nullptr;
        if (chd_path) {
            if (std::string_view(member(path)) != "disc.chd") return nullptr;
            std::FILE* in = nullptr;
            if (fopen_s(&in, chd_path, "rb")) return nullptr;
            const auto length = _filelengthi64(_fileno(in));
            if (length <= 0) { std::fclose(in); return nullptr; }
            return new File{path, length, 0, in};
        }
        auto size = cdla_size(member(path));
        return size < 0 ? nullptr : new File{path, size};
    };
    v.close = [](File* f) {
        const int result = f->chd ? std::fclose(f->chd) : 0;
        delete f;
        return result;
    };
    v.get_path = [](File* f) { return f->path.c_str(); };
    v.size = [](File* f) { return f->size; };
    v.tell = [](File* f) { return f->pos; };
    v.seek = [](File* f, int64_t off, int origin) -> int64_t {
        int64_t base;
        switch (origin) {
        case RETRO_VFS_SEEK_POSITION_START: base = 0; break;
        case RETRO_VFS_SEEK_POSITION_CURRENT: base = f->pos; break;
        case RETRO_VFS_SEEK_POSITION_END: base = f->size; break;
        default: return -1;
        }
        if (off < -base || off > f->size - base) return -1;
        if (f->chd && _fseeki64(f->chd, base + off, SEEK_SET)) return -1;
        return f->pos = base + off;
    };
    v.read = [](File* f, void* buffer, uint64_t len) -> int64_t {
        len = std::min<uint64_t>(len, f->size - f->pos);
        if (!len) return 0;
        if (!buffer) return -1;
        if (f->chd) {
            if (std::fread(buffer, 1, len, f->chd) != len) {
                bin_read_failed = true;
                return -1;
            }
            f->pos += len;
            return static_cast<int64_t>(len);
        }
        const auto* name = member(f->path.c_str());
        const bool measure = preview_reads && std::string_view(name) != "disc.cue";
        const auto start = measure ? Clock::now() : Clock::time_point{};
        auto n = cdla_read(name, f->pos, buffer, len);
        if (measure && n >= 0) {
            preview_reads->elapsed += Clock::now() - start;
            ++preview_reads->calls;
            preview_reads->bytes += static_cast<uint64_t>(n);
        }
        if (n >= 0) f->pos += n;
        else bin_read_failed.store(true, std::memory_order_relaxed);
        return n;
    };
    v.stat = [](const char* path, int32_t* size) {
        if (!path) return 0;
        int64_t n;
        if (chd_path) {
            if (std::string_view(member(path)) != "disc.chd") return 0;
            std::error_code error;
            n = std::filesystem::file_size(chd_path, error);
            if (error) return 0;
        } else n = cdla_size(member(path));
        if (n < 0 || n > INT32_MAX) return 0;
        if (size) *size = static_cast<int32_t>(n);
        return RETRO_VFS_STAT_IS_VALID;
    };
    v.write = [](File*, const void*, uint64_t) -> int64_t { return -1; };
    v.truncate = [](File*, int64_t) -> int64_t { return -1; };
    v.remove = [](const char*) { return -1; };
    v.rename = [](const char*, const char*) { return -1; };
    v.mkdir = [](const char*) { return -1; };
    v.flush = [](File*) { return 0; };
    v.opendir = [](const char*, bool) -> retro_vfs_dir_handle* { return nullptr; };
    v.readdir = [](retro_vfs_dir_handle*) { return false; };
    v.dirent_get_name = [](retro_vfs_dir_handle*) -> const char* { return nullptr; };
    v.dirent_is_dir = [](retro_vfs_dir_handle*) { return false; };
    v.closedir = [](retro_vfs_dir_handle*) { return -1; };
    return v;
}

static bool connected, stopped;
static unsigned video_frames;
static uint64_t audio_frames;
static bool scripted_input;
static uint16_t joypad_mask;
static PreviewWindow* preview;
static PreviewAudio* preview_audio;
static bool preview_frame_failed;

struct CaptureOptions {
    const char* core_log = nullptr;
    bool check_av = false;
    long frames = 0;
    const char* timings_path = nullptr;
    const char* audio_log = nullptr;
    const char* refill_log = nullptr;
    const char* input_path = nullptr;
    long save_frame = -1, restore_frame = -1;
    unsigned prebuffer_ms = PreviewAudioQueue::default_prebuffer_ms;
    bool high_resolution = false;
    bool playing = false;
    bool muted = false;
    bool refill_before_batch = false;
};

static bool parse_frame_count(const char* value, long& frames) {
    char* end = nullptr;
    frames = std::strtol(value, &end, 10);
    return frames >= 1 && frames <= 36000 && !*end;
}

static bool is_argument_value(std::string_view value) {
    return !value.empty() && value.substr(0, 2) != "--";
}

static bool parse_preview(int argc, char** argv, CaptureOptions& options) {
    if (argc == 4 && std::string_view(argv[3]) == "--mute") {
        options.muted = true;
        return true;
    }
    bool prebuffer_set = false;
    for (int i = 3; i < argc;) {
        const std::string_view flag = argv[i++];
        if (flag == "--refill-before-batch" && !options.refill_before_batch) {
            options.refill_before_batch = true;
            continue;
        }
        if (i == argc || !is_argument_value(argv[i])) return false;
        const char* value = argv[i++];
        if (!prebuffer_set && flag == "--prebuffer-ms") {
            const auto end = value + std::string_view(value).size();
            const auto parsed = std::from_chars(value, end, options.prebuffer_ms);
            if (parsed.ec != std::errc{} || parsed.ptr != end ||
                options.prebuffer_ms > PreviewAudioQueue::capacity_ms) return false;
            prebuffer_set = true;
        } else if (!options.audio_log && flag == "--audio-log" && i < argc) {
            options.audio_log = value;
            if (!parse_frame_count(argv[i++], options.frames)) return false;
        } else if (!options.refill_log && flag == "--refill-log") {
            options.refill_log = value;
        } else if (!options.input_path && flag == "--input") {
            options.input_path = value;
        } else {
            return false;
        }
    }
    return options.audio_log || (!options.input_path && !options.refill_log && !options.refill_before_batch);
}

static bool parse_options(int argc, char** argv, CaptureOptions& options) {
    if (argc < 3) return false;
    if (std::string_view(argv[2]) == "--core-log") {
        if (argc < 5 || !is_argument_value(argv[3]) || !parse_frame_count(argv[4], options.frames))
            return false;
        options.core_log = argv[3];
        for (int i = 5; i < argc; ++i) {
            const std::string_view flag = argv[i];
            if (flag == "--input" && !options.input_path && ++i < argc && is_argument_value(argv[i]))
                options.input_path = argv[i];
            else if (flag == "--check-av" && !options.check_av && !options.high_resolution)
                options.check_av = true;
            else if (flag == "--paced-hires" && !options.check_av && !options.high_resolution)
                options.high_resolution = true;
            else return false;
        }
        return true;
    }
    options.playing = std::string_view(argv[2]) == "--play";
    if (options.playing) return parse_preview(argc, argv, options);
    if (argc < 4 || (argc - 4) % 2 != 0 || !is_argument_value(argv[2]) ||
        !parse_frame_count(argv[3], options.frames)) return false;
    for (int i = 4; i < argc; i += 2) {
        const std::string_view flag = argv[i];
        if (!is_argument_value(argv[i + 1])) return false;
        if (!options.input_path && flag == "--input") {
            options.input_path = argv[i + 1];
        } else if (options.save_frame < 0 && flag == "--rewind") {
            const std::string_view pair = argv[i + 1];
            const auto end = pair.data() + pair.size();
            const auto save = std::from_chars(pair.data(), end, options.save_frame);
            if (save.ec != std::errc{} || save.ptr == end || *save.ptr != ',') return false;
            const auto restore = std::from_chars(save.ptr + 1, end, options.restore_frame);
            if (restore.ec != std::errc{} || restore.ptr != end || options.save_frame < 0 ||
                options.save_frame >= options.restore_frame || options.restore_frame >= options.frames)
                return false;
        } else if (!options.timings_path && (flag == "--paced" || flag == "--paced-hires")) {
            options.timings_path = argv[i + 1];
            options.high_resolution = flag == "--paced-hires";
        } else {
            return false;
        }
    }
    return true;
}

static bool parse_input_change(std::istringstream& fields, const std::string& frame_field,
                               long next_frame, long frames, long& frame, uint16_t& mask) {
    const auto* end = frame_field.data() + frame_field.size();
    const auto parsed = std::from_chars(frame_field.data(), end, frame);
    if (parsed.ec != std::errc{} || parsed.ptr != end || frame < next_frame || frame >= frames) {
        return false;
    }

    struct Button {
        std::string_view name;
        unsigned id;
    };
    // RetroPad face-button positions map to the corresponding PS1 symbols.
    static constexpr Button buttons[] = {
        {"Cross", RETRO_DEVICE_ID_JOYPAD_B}, {"Circle", RETRO_DEVICE_ID_JOYPAD_A},
        {"Square", RETRO_DEVICE_ID_JOYPAD_Y}, {"Triangle", RETRO_DEVICE_ID_JOYPAD_X},
        {"Select", RETRO_DEVICE_ID_JOYPAD_SELECT}, {"Start", RETRO_DEVICE_ID_JOYPAD_START},
        {"Up", RETRO_DEVICE_ID_JOYPAD_UP}, {"Down", RETRO_DEVICE_ID_JOYPAD_DOWN},
        {"Left", RETRO_DEVICE_ID_JOYPAD_LEFT}, {"Right", RETRO_DEVICE_ID_JOYPAD_RIGHT},
        {"L1", RETRO_DEVICE_ID_JOYPAD_L}, {"R1", RETRO_DEVICE_ID_JOYPAD_R},
        {"L2", RETRO_DEVICE_ID_JOYPAD_L2}, {"R2", RETRO_DEVICE_ID_JOYPAD_R2},
    };
    mask = 0;
    std::string button;
    while (fields >> button) {
        const auto* pressed = std::find_if(std::begin(buttons), std::end(buttons),
            [&button](const Button& candidate) { return candidate.name == button; });
        if (pressed == std::end(buttons)) return false;
        const auto bit = static_cast<uint16_t>(1u << pressed->id);
        if (mask & bit) return false;
        mask |= bit;
    }
    return true;
}

static bool load_input(const char* path, long frames, std::vector<uint16_t>& input) {
    std::ifstream file(path, std::ios::binary);
    if (!file) {
        std::fprintf(stderr, "Cannot open input script: %s\n", path);
        return false;
    }
    input.resize(frames);
    uint16_t held = 0;
    long next_frame = 0;
    size_t line_number = 0;
    std::string line;
    while (std::getline(file, line)) {
        ++line_number;
        std::istringstream fields(line.substr(0, line.find('#')));
        std::string frame_field;
        if (!(fields >> frame_field)) continue;

        long frame = 0;
        uint16_t mask = 0;
        if (!parse_input_change(fields, frame_field, next_frame, frames, frame, mask)) {
            std::fprintf(stderr, "Invalid input change in %s at line %zu\n", path, line_number);
            return false;
        }
        std::fill(input.begin() + next_frame, input.begin() + frame, held);
        held = mask;
        // Store this frame now so the next change must be on a later frame.
        input[frame] = held;
        next_frame = frame + 1;
    }
    if (file.bad() || !file.eof()) {
        std::fprintf(stderr, "Cannot read complete input script: %s\n", path);
        return false;
    }
    std::fill(input.begin() + next_frame, input.end(), held);
    return true;
}

struct FrameTiming {
    unsigned video_buffers = 0, width = 0, height = 0;
    uint32_t video_crc = 0, audio_crc = 0;
    Clock::time_point scheduled_start, start, deadline, finish;
    uint64_t audio_frames = 0;
    uint64_t late_audio_frames = 0;
    int64_t trace_begin = 0;
    int64_t trace_run_begin = 0;
    int64_t trace_end = 0;
    uint64_t bin_read_ns = 0;
    uint16_t joypad_mask = 0;
    bool joypad_queried = false;
};

// The core calls the input and audio callbacks synchronously during retro_run.
static FrameTiming* current_frame;

static int16_t input_state(unsigned port, unsigned device, unsigned index, unsigned id) {
    if (port != 0 || device != RETRO_DEVICE_JOYPAD || index != 0) return 0;
    if (id > RETRO_DEVICE_ID_JOYPAD_R2 && id != RETRO_DEVICE_ID_JOYPAD_MASK) return 0;
    if (current_frame) current_frame->joypad_queried = true;
    if (id == RETRO_DEVICE_ID_JOYPAD_MASK) return static_cast<int16_t>(joypad_mask);
    return (joypad_mask & (1u << id)) != 0;
}

static void count_audio(size_t frames) {
    audio_frames += frames;
    if (current_frame && frames) {
        current_frame->audio_frames += frames;
        if (Clock::now() > current_frame->deadline) current_frame->late_audio_frames += frames;
    }
}

static bool wait_for_frame(Clock::time_point start, HANDLE timer, PreviewAudio* audio = nullptr,
                           RefillLog* refills = nullptr) {
    if (!timer) {
        std::this_thread::sleep_until(start);
        return true;
    }
    using TimerTicks = std::chrono::duration<LONGLONG, std::ratio<1, 10000000>>;
    const HANDLE event = audio ? audio->event() : nullptr;
    const HANDLE handles[] = {timer, event};
    const auto wait = [&]() {
        const auto begin = refills ? Clock::now() : Clock::time_point{};
        const auto result = WaitForMultipleObjects(2, handles, FALSE, INFINITE);
        if (refills && result != WAIT_FAILED) refills->waited(Clock::now() - begin);
        return result;
    };
    auto remaining = start - Clock::now();
    while (remaining > Clock::duration::zero()) {
        LARGE_INTEGER due{};
        // Win32 uses negative counts of 100 ns for relative waits.
        due.QuadPart = -std::chrono::ceil<TimerTicks>(remaining).count();
        if (!SetWaitableTimer(timer, &due, 0, nullptr, nullptr, FALSE)) {
            const auto error = GetLastError();
            std::fprintf(stderr, "Cannot arm high-resolution timer (Windows error %lu)\n", error);
            return false;
        }
        auto result = event ? wait() : WaitForSingleObject(timer, INFINITE);
        while (result == WAIT_OBJECT_0 + 1) {
            if (!audio->render(refills, RefillTrigger::event)) return false;
            result = wait();
        }
        if (result != WAIT_OBJECT_0) {
            const auto error = result == WAIT_FAILED ? GetLastError() : result;
            std::fprintf(stderr, "High-resolution timer wait failed (code %lu)\n", error);
            return false;
        }
        remaining = start - Clock::now();
    }
    // Give audio a chance to refill even when a slow core frame uses the whole period.
    bool ready = false;
    return !event || audio->poll(refills, RefillTrigger::poll, ready);
}

using WaitableTimer = std::unique_ptr<void, decltype(&CloseHandle)>;

static WaitableTimer frame_timer(bool high_resolution) {
    const auto handle = high_resolution ? CreateWaitableTimerExW(nullptr, nullptr,
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_MODIFY_STATE | SYNCHRONIZE) : nullptr;
    if (high_resolution && !handle) {
        std::fprintf(stderr, "Cannot create high-resolution timer (Windows error %lu)\n", GetLastError());
    }
    return WaitableTimer(handle, CloseHandle);
}

struct PreviewTiming {
    Clock::time_point scheduled, start, finish, snapshot;
    MessageTiming pump;
    BinTiming bin;
    BatchTiming batch;
    uint64_t produced = 0;
    uint16_t buttons = 0;
    AudioSnapshot audio;
};

struct PreviewLog {
    std::vector<PreviewTiming> rows;
    std::optional<RefillLog> refills;
    uint64_t frequency = 0;
    long sample_rate = 0;
    unsigned prebuffer_ms = 0, endpoint_frames = 0;
    bool refill_before_batch = false;
    Clock::time_point stream_start;

    bool save(const char* path) const;
    bool save_refills(const char* path) const;
};

static thread_local PreviewLog* active_log;

static bool before_batch(PreviewAudio& audio, PreviewLog& log, size_t frames) {
    auto& row = log.rows.back();
    auto& batch = row.batch;
    if (!batch.first_overflow(frames, audio.free_frames())) return true;
    // A large burst can overflow even an empty queue. Avoid draining
    // a short queue and submitting silence just before new PCM arrives.
    if (!log.refill_before_batch || !audio.can_refill_without_silence()) return true;

    auto* refills = log.refills ? &*log.refills : nullptr;
    batch.polled = true;
    batch.start = Clock::now();
    if (refills) refills->ran_frame(row.pump.finish - row.pump.start, batch.start - row.start);
    if (!audio.poll(refills, RefillTrigger::batch, batch.ready)) return false;
    batch.finish = Clock::now();
    batch.submitted = audio.free_frames() - batch.free_before;
    return true;
}

static void push_audio(const int16_t* samples, size_t frames) {
    if (!preview_audio || preview_frame_failed) return;
    if (active_log && samples && !before_batch(*preview_audio, *active_log, frames)) {
        preview_frame_failed = true;
        return;
    }
    preview_audio->push(samples, frames);
}

bool PreviewLog::save(const char* path) const {
    if (rows.empty()) {
        std::fputs("No preview frames to log\n", stderr);
        return false;
    }
    for (const auto& row : rows) {
        const auto& audio = row.audio;
        if (row.produced != audio.submitted + audio.dropped + audio.queued) {
            std::fputs("Core callback counts disagree with the audio queue\n", stderr);
            return false;
        }
    }
    std::FILE* out = nullptr;
    if (fopen_s(&out, path, "wx") != 0) {
        std::fprintf(stderr, "Cannot create audio log: %s\n", path);
        return false;
    }
    std::fputs("frame,scheduled_start_ns,start_ns,finish_ns,joypad_mask,produced,submitted,"
               "silence,dropped,queued,render_checks,empty_checks,max_render_gap_ns,"
               "sample_rate,clock_frequency,clock_position,qpc_100ns,"
               "prebuffer_ms,endpoint_frames,stream_start_ns,snapshot_ns,"
               "pump_start_ns,pump_end_ns,messages,paints,paint_ns,"
               "bin_reads,bin_bytes,bin_read_ns,overflow_batch,free_before_batch,"
               "batch_poll,batch_start_ns,batch_end_ns,batch_submitted\n", out);
    const auto elapsed = [origin = rows.front().scheduled](Clock::time_point point) {
        return std::chrono::duration_cast<std::chrono::nanoseconds>(point - origin).count();
    };
    for (size_t i = 0; i < rows.size(); ++i) {
        const auto& row = rows[i];
        const auto& audio = row.audio;
        std::fprintf(out, "%zu,%lld,%lld,%lld,%u,%llu,%llu,%llu,%llu,%llu,%llu,%llu,%lld,%ld,%llu,",
                     i, elapsed(row.scheduled), elapsed(row.start), elapsed(row.finish),
                     static_cast<unsigned>(row.buttons), row.produced, audio.submitted,
                     audio.silent, audio.dropped, audio.queued, audio.render_checks,
                     audio.empty_checks, audio.max_render_gap_ns, sample_rate, frequency);
        if (audio.clock_valid) std::fprintf(out, "%llu,%llu", audio.position, audio.qpc_100ns);
        else std::fputc(',', out);
        std::fprintf(out, ",%u,%u,", prebuffer_ms, endpoint_frames);
        if (audio.submitted) std::fprintf(out, "%lld", elapsed(stream_start));
        std::fprintf(out, ",%lld,%lld,%lld,%llu,%llu,%lld,%llu,%llu,%lld,", elapsed(row.snapshot),
                     elapsed(row.pump.start), elapsed(row.pump.finish), row.pump.messages,
                     row.pump.paints, row.pump.paint_time.count(), row.bin.calls, row.bin.bytes,
                     row.bin.elapsed.count());
        const auto& batch = row.batch;
        std::fprintf(out, "%zu,%zu,", batch.frames, batch.free_before);
        if (batch.polled) {
            std::fprintf(out, "%s,%lld,%lld,%zu\n", batch.ready ? "ready" : "miss",
                         elapsed(batch.start), elapsed(batch.finish), batch.submitted);
        } else {
            std::fprintf(out, "%s,,,0\n", refill_before_batch ? "skipped" : "off");
        }
    }
    const auto write_failed = std::ferror(out);
    if (std::fclose(out) != 0 || write_failed) {
        std::fprintf(stderr, "Cannot write complete audio log: %s\n", path);
        return false;
    }
    std::fprintf(stderr, "Logged %zu preview frames\n", rows.size());
    return true;
}

bool PreviewLog::save_refills(const char* path) const {
    const auto& checks = refills->rows();
    if (checks.size() != rows.back().audio.render_checks) {
        std::fputs("Incomplete refill log (limit 1000000 checks)\n", stderr);
        return false;
    }
    std::FILE* out = nullptr;
    if (fopen_s(&out, path, "wx") != 0) {
        std::fprintf(stderr, "Cannot create refill log: %s\n", path);
        return false;
    }
    std::fputs("frame,check,trigger,check_ns,gap_ns,previous_refill_ns,waits,wait_ns,"
               "last_wait_ns,padding_ns,other_ns,refill_ns,padding,queued_before,submitted,silence,"
               "pump_ns,core_ns\n", out);
    size_t index = 0;
    for (size_t frame = 0; frame < rows.size(); ++frame) {
        while (index < rows[frame].audio.render_checks) {
            const auto& check = checks[index++];
            const auto elapsed = std::chrono::duration_cast<std::chrono::nanoseconds>(
                check.checked - rows.front().scheduled);
            const char* trigger = check.trigger == RefillTrigger::batch ? "batch" :
                                  check.trigger == RefillTrigger::poll ? "poll" : "event";
            std::fprintf(out, "%zu,%zu,%s,%lld,%lld,%lld,%llu,%lld,%lld,%lld,%lld,%lld,%u,%u,%u,%u,%lld,%lld\n",
                         frame, index, trigger, elapsed.count(), check.gap_ns,
                         check.previous_refill_ns, check.waits, check.wait_ns, check.last_wait_ns,
                         check.padding_ns, check.other_ns(), check.refill_ns, check.padding,
                         check.queued_before, check.submitted, check.silence, check.pump_ns, check.core_ns);
        }
    }
    const auto write_failed = std::ferror(out);
    if (std::fclose(out) != 0 || write_failed) {
        std::fprintf(stderr, "Cannot write complete refill log: %s\n", path);
        return false;
    }
    std::fprintf(stderr, "Logged %zu render checks\n", checks.size());
    return true;
}

static bool run_preview(void (*run)(), const retro_system_av_info& av,
                        const CaptureOptions& options, const std::vector<uint16_t>& input,
                        PreviewLog& log) {
    const auto timer = frame_timer(true);
    if (!timer) return false;
    PreviewAudio audio;
    if (!options.muted && !audio.open(av.timing.sample_rate, options.audio_log != nullptr,
                                      options.prebuffer_ms)) {
        std::fputs("Use --play --mute to preview without an audio device\n", stderr);
        return false;
    }
    preview->set_geometry(av.geometry);
    if (!preview->open()) return false;
    if (!options.muted) preview_audio = &audio;
    if (options.audio_log) {
        log.frequency = audio.clock_frequency();
        log.sample_rate = std::lround(av.timing.sample_rate);
        log.prebuffer_ms = options.prebuffer_ms;
        log.endpoint_frames = audio.buffer_frames();
        log.refill_before_batch = options.refill_before_batch;
        log.rows.reserve(options.frames);
        if (options.refill_log) log.refills.emplace(options.frames);
    }
    const auto period = std::chrono::duration_cast<Clock::duration>(
        std::chrono::duration<double>(1 / av.timing.fps));
    const auto initial_audio = audio_frames;
    auto next = Clock::now();
    bool output_ok = true;
    while (!preview_frame_failed && !bin_read_failed.load(std::memory_order_relaxed)) {
        const auto frame = log.rows.size();
        const bool done = stopped || (options.audio_log && frame == static_cast<size_t>(options.frames));
        if (!done && !wait_for_frame(next, timer.get(), preview_audio,
                                     log.refills ? &*log.refills : nullptr)) {
            output_ok = false;
            break;
        }
        // Finish the previous row after its refills, including the final
        // frame even when the core stops or the user closes the window.
        if (frame) {
            if (!audio.snapshot(log.rows.back().audio)) {
                output_ok = false;
                break;
            }
            log.rows.back().snapshot = Clock::now();
        }
        MessageTiming pump;
        if (done || !preview->pump_messages(options.audio_log ? &pump : nullptr)) break;
        joypad_mask = scripted_input ? input[frame] : preview->buttons();
        if (options.audio_log) {
            auto& row = log.rows.emplace_back();
            row.pump = pump;
            row.buttons = joypad_mask;
            row.scheduled = next;
            preview_reads = &row.bin;
            active_log = &log;
            row.start = Clock::now();
        }
        run();
        if (options.audio_log) {
            auto& row = log.rows.back();
            row.finish = Clock::now();
            preview_reads = nullptr;
            active_log = nullptr;
            row.produced = audio_frames - initial_audio;
            // The first gap begins after start_if_ready(), so exclude the
            // frame that fills the endpoint and all earlier frames.
            if (log.refills && audio.event()) {
                // An in-core poll has already accounted for the pump and
                // the part of the core call that preceded it.
                if (row.batch.polled) {
                    log.refills->ran_frame({}, row.finish - row.batch.finish);
                } else {
                    log.refills->ran_frame(pump.finish - pump.start, row.finish - row.start);
                }
            }
        }
        if (preview_frame_failed) break;
        if (preview_audio && !stopped && !audio.start_if_ready()) {
            output_ok = false;
            break;
        }
        // After a stall, resume normal pacing without a burst of catch-up frames.
        next = std::max(next + period, Clock::now());
    }
    preview_audio = nullptr;
    if (options.audio_log) log.stream_start = audio.start_time();
    if (!options.muted) audio.report();
    return output_ok && !preview_frame_failed && !bin_read_failed.load(std::memory_order_relaxed);
}

// Only the core rewinds. Host input, trace offsets and deadlines keep advancing.
struct CaptureRewind {
    HMODULE core;
    std::vector<uint8_t> state;

    bool before_frame(long frame, const CaptureOptions& options) {
        if (frame == options.save_frame) {
            auto size = reinterpret_cast<decltype(&::retro_serialize_size)>(
                GetProcAddress(core, "retro_serialize_size"));
            auto save = reinterpret_cast<decltype(&::retro_serialize)>(
                GetProcAddress(core, "retro_serialize"));
            const size_t bytes = size ? size() : 0;
            if (save && bytes && bytes <= 64 * 1024 * 1024) {
                state.resize(bytes);
                if (save(state.data(), bytes)) return true;
            }
            std::fprintf(stderr, "Cannot save core state at frame %ld (%zu bytes)\n", frame, bytes);
            return false;
        }
        if (frame == options.restore_frame) {
            auto restore = reinterpret_cast<decltype(&::retro_unserialize)>(
                GetProcAddress(core, "retro_unserialize"));
            if (restore && restore(state.data(), state.size())) return true;
            std::fprintf(stderr, "Cannot restore core state at frame %ld\n", frame);
            return false;
        }
        return true;
    }
};

static std::vector<FrameTiming> run_timed(void (*run)(), CaptureRewind& rewind, const CaptureOptions& options,
                                         const std::vector<uint16_t>& input, double fps) {
    const bool high_resolution = options.high_resolution;
    const auto timer = frame_timer(high_resolution);
    if (high_resolution && !timer) return {};
    const bool paced = !options.core_log || high_resolution;
    if (paced) std::fprintf(stderr, "Pacing with %s\n",
                 high_resolution ? "a high-resolution Windows waitable timer" : "sleep_until");
    std::vector<FrameTiming> timings;
    timings.reserve(options.frames);
    const auto origin = Clock::now();
    // Derive each deadline from the same origin so one late frame does not
    // shift the schedule for every subsequent frame.
    const auto scheduled = [origin, fps](long frame) {
        const auto elapsed = std::chrono::duration<double>(frame / fps);
        return origin + std::chrono::duration_cast<Clock::duration>(elapsed);
    };
    for (long i = 0; i < options.frames && !stopped; ++i) {
        FrameTiming timing{};
        timing.scheduled_start = scheduled(i);
        timing.deadline = scheduled(i + 1);
        if (paced && !wait_for_frame(timing.scheduled_start, timer.get())) return {};
        uint64_t bin_ns_before = 0;
        if (!options.core_log) timing.trace_begin = cdla_read_stats(&bin_ns_before);
        if (timing.trace_begin < 0) return {};
        if (scripted_input) joypad_mask = input[i];
        timing.joypad_mask = joypad_mask;
        current_frame = &timing;
        timing.start = Clock::now();
        if (!rewind.before_frame(i, options)) {
            current_frame = nullptr;
            return {};
        }
        // Only state operations need an extra snapshot before retro_run.
        timing.trace_run_begin = timing.trace_begin;
        if (i == options.save_frame || i == options.restore_frame) {
            uint64_t ignored_ns = 0;
            timing.trace_run_begin = cdla_read_stats(&ignored_ns);
            if (timing.trace_run_begin < 0) {
                current_frame = nullptr;
                return {};
            }
        }
        run();
        timing.finish = Clock::now();
        current_frame = nullptr;
        uint64_t bin_ns_after = 0;
        if (!options.core_log) timing.trace_end = cdla_read_stats(&bin_ns_after);
        if (timing.trace_end < 0) return {};
        timing.bin_read_ns = bin_ns_after - bin_ns_before;
        timings.push_back(timing);
    }
    return timings;
}

static bool save_timings(const CaptureOptions& options, const std::vector<FrameTiming>& timings) {
    const auto path = options.core_log ? options.core_log : options.timings_path;
    std::FILE* out = nullptr;
    if (fopen_s(&out, path, "wx") != 0) {
        std::fprintf(stderr, "Cannot create timings file: %s\n", path);
        return false;
    }
    const auto elapsed_ns = [origin = timings.front().scheduled_start](Clock::time_point point) {
        return static_cast<long long>(
            std::chrono::duration_cast<std::chrono::nanoseconds>(point - origin).count());
    };
    if (options.core_log) {
        std::fputs("frame,core_ns,late_ns,joypad_mask,joypad_queried,audio_frames,video_buffers,width,height,"
                   "audio_crc32,video_crc32\n", out);
    } else std::fputs("frame,scheduled_start_ns,start_ns,deadline_ns,finish_ns,"
               "audio_frames,late_audio_frames,trace_begin,trace_end,bin_read_ns,"
               "joypad_mask,joypad_queried,trace_run_begin\n", out);
    size_t late_frames = 0;
    uint64_t late_audio = 0;
    for (size_t i = 0; i < timings.size(); ++i) {
        const auto& timing = timings[i];
        if (options.core_log) {
            std::fprintf(out, "%zu,%lld,", i, elapsed_ns(timing.finish) - elapsed_ns(timing.start));
            if (options.high_resolution)
                std::fprintf(out, "%lld", std::max(0LL, elapsed_ns(timing.finish) - elapsed_ns(timing.deadline)));
            std::fprintf(out, ",%u,%d,%llu,%u,%u,%u,", static_cast<unsigned>(timing.joypad_mask),
                         timing.joypad_queried, timing.audio_frames, timing.video_buffers, timing.width, timing.height);
            if (options.check_av) std::fprintf(out, "%08x,%08x\n", timing.audio_crc, timing.video_crc);
            else std::fputs(",\n", out);
            continue;
        }
        std::fprintf(out, "%zu,%lld,%lld,%lld,%lld,%llu,%llu,%lld,%lld,%llu,%u,%d,%lld\n", i,
                     elapsed_ns(timing.scheduled_start), elapsed_ns(timing.start),
                     elapsed_ns(timing.deadline), elapsed_ns(timing.finish),
                     timing.audio_frames, timing.late_audio_frames, timing.trace_begin,
                     timing.trace_end, timing.bin_read_ns,
                     static_cast<unsigned>(timing.joypad_mask), timing.joypad_queried,
                     timing.trace_run_begin);
        if (timing.finish > timing.deadline) ++late_frames;
        late_audio += timing.late_audio_frames;
    }
    const auto write_failed = std::ferror(out);
    if (std::fclose(out) != 0 || write_failed) {
        std::fprintf(stderr, "Cannot write complete timings file: %s\n", path);
        return false;
    }
    if (!options.core_log) std::fprintf(stderr, "%zu/%zu core frames finished late, %llu audio frames delivered late\n",
                 late_frames, timings.size(), late_audio);
    return true;
}

static bool checking_playlist;
static retro_disk_control_callback tray{};
static int64_t (*playlist_reads)(unsigned);

static bool check_playlist(unsigned count, void (*run)(), void (*reset)()) {
    if (!tray.get_num_images || !tray.get_image_index || !tray.set_image_index ||
        !tray.set_eject_state || !tray.get_eject_state || tray.get_num_images() != count) {
        std::fprintf(stderr, "Missing disk controls or unexpected disc count\n");
        return false;
    }
    // Include the return to disc one. An accepted index alone doesn't
    // establish that the core opened the selected disc's BIN.
    for (unsigned step = 0; step <= count; ++step) {
        const auto index = step % count;
        if (step && (!tray.set_eject_state(true) || !tray.get_eject_state() ||
                     !tray.set_image_index(index) || !tray.set_eject_state(false))) {
            std::fprintf(stderr, "Disc %u change rejected\n", index + 1);
            return false;
        }
        // Exclude the file probes made while loading or closing the tray.
        // Reset requests a fresh boot without needing an in-game prompt.
        std::vector<int64_t> before(count);
        for (unsigned disc = 0; disc < count; ++disc) {
            before[disc] = playlist_reads(disc);
            if (before[disc] < 0) return false;
        }
        const auto previous_frames = video_frames;
        if (step) reset();
        for (unsigned frame = 0; frame < 360 && !stopped; ++frame) run();
        const auto reads = playlist_reads(index) - before[index];
        std::fprintf(stderr, "Disc %u of %u: %lld BIN reads\n", index + 1, count, reads);
        for (unsigned disc = 0; disc < count; ++disc) {
            if (disc != index && playlist_reads(disc) != before[disc]) {
                std::fprintf(stderr, "Unexpected read from disc %u\n", disc + 1);
                return false;
            }
        }
        if (stopped || bin_read_failed || video_frames == previous_frames || tray.get_eject_state() ||
            tray.get_image_index() != index || reads <= 0) return false;
    }
    return true;
}

static bool environment(unsigned cmd, void* data) {
    switch (cmd) {
    case RETRO_ENVIRONMENT_SET_DISK_CONTROL_INTERFACE:
        if (!checking_playlist || !data) return false;
        tray = *static_cast<const retro_disk_control_callback*>(data);
        return true;
    case RETRO_ENVIRONMENT_GET_VFS_INTERFACE: {
        static auto vfs = filesystem();
        auto* info = static_cast<retro_vfs_interface_info*>(data);
        if (info->required_interface_version > 3) return false;
        info->iface = &vfs;
        connected = true;
        return true;
    }
    case RETRO_ENVIRONMENT_SET_PIXEL_FORMAT:
        if (!data) return false;
        pixel_bytes = *static_cast<retro_pixel_format*>(data) == RETRO_PIXEL_FORMAT_XRGB8888 ? 4 : 2;
        return !preview || (data && preview->set_pixel_format(*static_cast<retro_pixel_format*>(data)));
    case RETRO_ENVIRONMENT_SET_GEOMETRY:
        if (!preview || !data) return false;
        preview->set_geometry(*static_cast<const retro_game_geometry*>(data));
        return true;
    case RETRO_ENVIRONMENT_GET_CAN_DUPE: *static_cast<bool*>(data) = true; return true;
    case RETRO_ENVIRONMENT_GET_INPUT_BITMASKS: return scripted_input || preview;
    case RETRO_ENVIRONMENT_SHUTDOWN: stopped = true; return true;
    default: return false;
    }
}

int main(int argc, char** argv) {
    CaptureOptions options;
    checking_playlist = argc == 4 && std::string_view(argv[3]) == "--check-playlist";
    const bool chd = argc > 2 && std::string_view(argv[2]) == "--chd";
    if (!checking_playlist && (!parse_options(argc - chd, argv + chd, options) || (chd && !options.core_log))) {
        std::fprintf(stderr, "retro discs.m3u catalog.dat --check-playlist\n"
                             "retro (archive.cdla | original.cue | reference.chd --chd) --core-log new.csv frames"
                             " [--input script.txt] [--check-av | --paced-hires]\n"
                             "retro archive.cdla --play [--mute | --prebuffer-ms 0..80]\n"
                             "retro archive.cdla --play --audio-log new.csv frames(1..36000)"
                             " [--refill-log checks.csv] [--refill-before-batch]"
                             " [--prebuffer-ms 0..80] [--input script.txt]\n"
                             "retro archive.cdla new-trace.txt frames(1..36000)"
                             " [--paced|--paced-hires new-timings.csv] [--input script.txt]"
                             " [--rewind save_frame,restore_frame]\n");
        return 1;
    }
    const bool playing = options.playing;
    if (options.core_log) {
        std::error_code error;
        if (std::filesystem::exists(options.core_log, error) || error) {
            std::fprintf(stderr, "Core log needs a new file\n");
            return 1;
        }
        if (chd) {
            if (!std::filesystem::is_regular_file(argv[1], error) ||
                _wcsicmp(std::filesystem::path(argv[1]).extension().c_str(), L".chd")) return 1;
            // Reject unrelated files before the core can fall back to raw sector reads.
            std::ifstream file(argv[1], std::ios::binary);
            char magic[8];
            if (!file.read(magic, sizeof(magic)) || std::string_view(magic, sizeof(magic)) != "MComprHD") {
                std::fprintf(stderr, "Expected a checked CHD reference\n");
                return 1;
            }
            chd_path = argv[1];
        }
    }
    const bool playback = playing || options.core_log;
    const bool raw_cue = options.core_log && !chd_path &&
        !_wcsicmp(std::filesystem::path(argv[1]).extension().c_str(), L".cue");
    const bool direct_files = raw_cue || checking_playlist;
    if (options.audio_log) {
        std::error_code error;
        if (std::filesystem::exists(options.audio_log, error) || error) {
            std::fprintf(stderr, "Audio log needs a new file: %s\n", options.audio_log);
            return 1;
        }
        if (options.refill_log) {
            const auto frames = std::filesystem::absolute(options.audio_log, error).lexically_normal();
            if (error) return 1;
            const auto checks = std::filesystem::absolute(options.refill_log, error).lexically_normal();
            if (error || !_wcsicmp(frames.c_str(), checks.c_str()) ||
                std::filesystem::exists(options.refill_log, error) || error) {
                std::fprintf(stderr, "Refill log needs a separate new file: %s\n", options.refill_log);
                return 1;
            }
        }
    }
    scripted_input = options.input_path != nullptr;
    std::vector<uint16_t> input;
    if (scripted_input && !load_input(options.input_path, options.frames, input)) return 1;
    const bool paced = options.timings_path != nullptr;
    PreviewWindow window;
    if (playing) preview = &window;
    // Never look up either library relative to a disc or trace directory.
    wchar_t exe[32768];
    const auto size = GetModuleFileNameW(nullptr, exe, 32768);
    if (!size || size >= 32768) return 1;
    const auto folder = std::filesystem::path(exe).parent_path();
    const auto flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;
    auto bridge = LoadLibraryExW((folder / L"cdla_vfs.dll").c_str(), nullptr, flags);
    if (!bridge) { std::fprintf(stderr, "Missing CDLA bridge\n"); return 1; }
    if (options.check_av) {
        core_crc32 = reinterpret_cast<decltype(core_crc32)>(GetProcAddress(bridge, "core_crc32"));
        if (!core_crc32) { std::fprintf(stderr, "Rebuild the bridge for AV checks\n"); return 1; }
    }
    const char* open_name = raw_cue ? "cue_mount_playback" : playback ? "cdla_mount_playback" : "cdla_mount_trace";
    auto mount = reinterpret_cast<int64_t (*)(const char*)>(GetProcAddress(bridge, open_name));
    auto check = reinterpret_cast<int64_t (*)(const char*, const char*)>(GetProcAddress(bridge, "playlist_open"));
    cdla_size = reinterpret_cast<decltype(cdla_size)>(
        GetProcAddress(bridge, direct_files ? "playlist_size" : "cdla_size"));
    cdla_read = reinterpret_cast<decltype(cdla_read)>(
        GetProcAddress(bridge, direct_files ? "playlist_read" : "cdla_read"));
    if ((checking_playlist ? !check : !mount) || !cdla_size || !cdla_read) {
        std::fprintf(stderr, "Rebuild the CDLA bridge for this host\n");
        return 1;
    }
    if (direct_files) {
        playlist_reads = reinterpret_cast<decltype(playlist_reads)>(GetProcAddress(bridge, "playlist_reads"));
        if (!playlist_reads) return 1;
    } else if (playback) {
        cdla_close = reinterpret_cast<decltype(cdla_close)>(GetProcAddress(bridge, "cdla_close"));
        if (!cdla_close) return 1;
    } else {
        cdla_finish = reinterpret_cast<decltype(cdla_finish)>(GetProcAddress(bridge, "cdla_finish"));
        if (!cdla_finish) return 1;
    }
    if (paced) {
        cdla_read_stats = reinterpret_cast<decltype(cdla_read_stats)>(
            GetProcAddress(bridge, "cdla_read_stats"));
        if (!cdla_read_stats) { std::fprintf(stderr, "Rebuild the CDLA bridge for paced capture\n"); return 1; }
    }
    auto core = LoadLibraryExW((folder / L"pcsx_rearmed_libretro.dll").c_str(), nullptr, flags);
    if (!core) { std::fprintf(stderr, "Missing PCSX-ReARMed core\n"); return 1; }
#define BIND(symbol) auto symbol = reinterpret_cast<decltype(&::symbol)>(GetProcAddress(core, #symbol)); \
    if (!symbol) { std::fprintf(stderr, "Missing %s\n", #symbol); return 1; }
    BIND(retro_api_version)
    BIND(retro_get_system_info)
    BIND(retro_get_system_av_info)
    BIND(retro_set_environment)
    BIND(retro_set_video_refresh)
    BIND(retro_set_audio_sample)
    BIND(retro_set_audio_sample_batch)
    BIND(retro_set_input_poll)
    BIND(retro_set_input_state)
    BIND(retro_init)
    BIND(retro_load_game)
    BIND(retro_run)
    BIND(retro_unload_game)
    BIND(retro_deinit)
#undef BIND
    if (retro_api_version() != RETRO_API_VERSION) return 1;
    retro_system_info info{};
    retro_get_system_info(&info);
    std::fprintf(stderr, "%s %s\n", info.library_name, info.library_version);
    retro_set_environment(environment);
    if (!connected) { std::fprintf(stderr, "Core did not request VFS\n"); return 1; }
    const auto opened = chd_path ? 0 : checking_playlist ? check(argv[1], argv[2]) : mount(argv[1]);
    if (checking_playlist ? opened < 2 : opened != (raw_cue ? 1 : 0)) return 1;
    retro_set_video_refresh([](const void* data, unsigned width, unsigned height, size_t pitch) {
        if (data) ++video_frames;
        if (current_frame && data) {
            ++current_frame->video_buffers;
            current_frame->width = width;
            current_frame->height = height;
            if (core_crc32) {
                const auto bytes = size_t(width) * pixel_bytes;
                if (!bytes || bytes > pitch || !height || height > 4096 || pitch > 65536 ||
                    data == RETRO_HW_FRAME_BUFFER_VALID) { stopped = true; return; }
                for (unsigned y = 0; y < height; ++y)
                    current_frame->video_crc = core_crc32(current_frame->video_crc,
                        static_cast<const uint8_t*>(data) + pitch * y, bytes);
            }
        }
        if (preview && !preview_frame_failed && !preview->submit_frame(data, width, height, pitch)) {
            preview_frame_failed = true;
            std::fprintf(stderr, "Core supplied an invalid or unsupported video buffer\n");
        }
    });
    retro_set_audio_sample([](int16_t left, int16_t right) {
        count_audio(1);
        const int16_t samples[] = {left, right};
        if (core_crc32 && current_frame)
            current_frame->audio_crc = core_crc32(current_frame->audio_crc, samples, sizeof(samples));
        push_audio(samples, 1);
    });
    retro_set_audio_sample_batch([](const int16_t* samples, size_t n) {
        count_audio(n);
        if (core_crc32 && current_frame && n) {
            if (!samples || n > SIZE_MAX / 4) { stopped = true; return size_t{0}; }
            current_frame->audio_crc = core_crc32(current_frame->audio_crc, samples, n * 4);
        }
        push_audio(samples, n);
        return n;
    });
    retro_set_input_poll([]() {});
    retro_set_input_state(input_state);
    retro_init();
    retro_game_info game{checking_playlist ? "./discs.m3u" : chd_path ? "./disc.chd" : "./disc.cue", nullptr, 0, nullptr};
    if (!retro_load_game(&game)) {
        retro_deinit();
        if (playback && !chd_path && !raw_cue) cdla_close();
        std::fprintf(stderr, "Core rejected the virtual disc\n");
        return 1;
    }
    std::vector<FrameTiming> timings;
    PreviewLog log;
    bool preview_ok = false;
    CaptureRewind rewind{core, {}};
    if (checking_playlist) {
        auto reset = reinterpret_cast<decltype(&::retro_reset)>(GetProcAddress(core, "retro_reset"));
        preview_ok = reset && check_playlist(static_cast<unsigned>(opened), retro_run, reset);
    } else if (playback || paced) {
        retro_system_av_info av{};
        retro_get_system_av_info(&av);
        const auto fps = av.timing.fps;
        if (std::isfinite(fps) && fps >= 1 && fps <= 1000) {
            if (playing) preview_ok = run_preview(retro_run, av, options, input, log);
            else timings = run_timed(retro_run, rewind, options, input, fps);
        } else {
            std::fprintf(stderr, "Invalid core frame rate: %g\n", fps);
        }
    } else {
        for (long i = 0; i < options.frames && !stopped; ++i) {
            if (scripted_input) joypad_mask = input[i];
            if (!rewind.before_frame(i, options)) {
                stopped = true;
                break;
            }
            retro_run();
        }
    }
    retro_unload_game();
    retro_deinit();
    std::fprintf(stderr, "%u video buffers, %llu audio frames\n", video_frames, audio_frames);
    if (checking_playlist) return preview_ok ? 0 : 1;
    if (options.core_log) {
        if (raw_cue && playlist_reads(0) <= 0) return 1;
        if (!raw_cue && !chd_path && cdla_close() != 0) return 1;
        if (stopped || bin_read_failed || !video_frames || !audio_frames ||
            timings.size() != static_cast<size_t>(options.frames)) return 1;
        return save_timings(options, timings) ? 0 : 1;
    }
    if (playing) {
        if (cdla_close() != 0 || !preview_ok) return 1;
        if (options.audio_log && !log.save(options.audio_log)) return 1;
        if (options.refill_log && !log.save_refills(options.refill_log)) return 1;
        return 0;
    }
    if (stopped || !video_frames || (paced && timings.empty())) return 1;
    if (cdla_finish(argv[2]) != 0) return 1;
    return !paced || save_timings(options, timings) ? 0 : 1;
}

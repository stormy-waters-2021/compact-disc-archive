#pragma once

#include <windows.h>
#include <libretro.h>
#include <chrono>
#include <cstdint>
#include <vector>

struct MessageTiming {
    std::chrono::steady_clock::time_point start, finish;
    uint64_t messages = 0, paints = 0;
    std::chrono::nanoseconds paint_time{};
};

// The window and the core's software video callbacks run on the same thread.
class PreviewWindow {
public:
    PreviewWindow() = default;
    ~PreviewWindow();
    PreviewWindow(const PreviewWindow&) = delete;
    PreviewWindow& operator=(const PreviewWindow&) = delete;

    bool open();
    bool pump_messages(MessageTiming* timing);
    uint16_t buttons() const { return buttons_; }
    bool set_pixel_format(retro_pixel_format format);
    void set_geometry(const retro_game_geometry& geometry);
    bool submit_frame(const void* data, unsigned width, unsigned height, size_t pitch);

private:
    static LRESULT CALLBACK window_proc(HWND window, UINT message, WPARAM key, LPARAM parameter);
    void paint();

    HWND window_ = nullptr;
    bool closing_ = false;
    uint16_t buttons_ = 0;
    retro_pixel_format format_ = RETRO_PIXEL_FORMAT_0RGB1555;
    double aspect_ = 0;
    BITMAPINFO bitmap_{};
    std::vector<uint32_t> pixels_;
};

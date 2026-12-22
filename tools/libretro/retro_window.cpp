#define NOMINMAX
#define UNICODE
#include "retro_window.h"
#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>

static uint16_t key_mask(WPARAM key) {
    switch (key) {
    case VK_UP: return 1u << RETRO_DEVICE_ID_JOYPAD_UP;
    case VK_DOWN: return 1u << RETRO_DEVICE_ID_JOYPAD_DOWN;
    case VK_LEFT: return 1u << RETRO_DEVICE_ID_JOYPAD_LEFT;
    case VK_RIGHT: return 1u << RETRO_DEVICE_ID_JOYPAD_RIGHT;
    case 'Z': return 1u << RETRO_DEVICE_ID_JOYPAD_B;
    case 'X': return 1u << RETRO_DEVICE_ID_JOYPAD_A;
    case 'A': return 1u << RETRO_DEVICE_ID_JOYPAD_Y;
    case 'S': return 1u << RETRO_DEVICE_ID_JOYPAD_X;
    case 'Q': return 1u << RETRO_DEVICE_ID_JOYPAD_L;
    case 'W': return 1u << RETRO_DEVICE_ID_JOYPAD_R;
    case '1': return 1u << RETRO_DEVICE_ID_JOYPAD_L2;
    case '2': return 1u << RETRO_DEVICE_ID_JOYPAD_R2;
    case VK_RETURN: return 1u << RETRO_DEVICE_ID_JOYPAD_START;
    case VK_BACK: return 1u << RETRO_DEVICE_ID_JOYPAD_SELECT;
    default: return 0;
    }
}

PreviewWindow::~PreviewWindow() {
    if (window_) DestroyWindow(window_);
}

bool PreviewWindow::open() {
    const auto instance = GetModuleHandleW(nullptr);
    WNDCLASSW window_class{};
    window_class.style = CS_HREDRAW | CS_VREDRAW;
    window_class.lpfnWndProc = window_proc;
    window_class.hInstance = instance;
    window_class.hCursor = LoadCursorW(nullptr, IDC_ARROW);
    window_class.lpszClassName = L"CompactDiscArchivePreview";
    if (!RegisterClassW(&window_class)) {
        std::fprintf(stderr, "Cannot register preview window (Windows error %lu)\n", GetLastError());
        return false;
    }

    constexpr auto style = WS_OVERLAPPEDWINDOW;
    RECT bounds{0, 0, 640, 480};
    if (!AdjustWindowRect(&bounds, style, FALSE)) return false;
    window_ = CreateWindowExW(0, window_class.lpszClassName, L"Compact Disc Archive", style,
                              CW_USEDEFAULT, CW_USEDEFAULT, bounds.right - bounds.left,
                              bounds.bottom - bounds.top, nullptr, nullptr, instance, this);
    if (!window_) {
        std::fprintf(stderr, "Cannot create preview window (Windows error %lu)\n", GetLastError());
        return false;
    }
    ShowWindow(window_, SW_SHOW);
    return true;
}

bool PreviewWindow::pump_messages(MessageTiming* timing) {
    using Clock = std::chrono::steady_clock;
    if (timing) timing->start = Clock::now();
    MSG message{};
    while (!closing_ && PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
        if (message.message == WM_QUIT) return false;
        if (timing) ++timing->messages;
        // Time only paints dispatched by this loop. Synchronous and nested
        // messages are already included in the enclosing wall time.
        if (timing && message.hwnd == window_ && message.message == WM_PAINT) {
            ++timing->paints;
            const auto start = Clock::now();
            DispatchMessageW(&message);
            timing->paint_time += Clock::now() - start;
        } else {
            DispatchMessageW(&message);
        }
    }
    if (timing) timing->finish = Clock::now();
    return !closing_;
}

bool PreviewWindow::set_pixel_format(retro_pixel_format format) {
    if (format != RETRO_PIXEL_FORMAT_0RGB1555 && format != RETRO_PIXEL_FORMAT_RGB565 &&
        format != RETRO_PIXEL_FORMAT_XRGB8888) return false;
    format_ = format;
    return true;
}

void PreviewWindow::set_geometry(const retro_game_geometry& geometry) {
    aspect_ = geometry.aspect_ratio;
    if (window_) InvalidateRect(window_, nullptr, FALSE);
}

bool PreviewWindow::submit_frame(const void* data, unsigned width, unsigned height, size_t pitch) {
    // A null buffer asks the frontend to keep showing the last frame.
    if (!data) return true;
    if (data == RETRO_HW_FRAME_BUFFER_VALID || !width || !height || width > 4096 || height > 4096) {
        return false;
    }
    const bool xrgb = format_ == RETRO_PIXEL_FORMAT_XRGB8888;
    const size_t row_bytes = width * (xrgb ? sizeof(uint32_t) : sizeof(uint16_t));
    if (pitch < row_bytes || (height > 1 && pitch > (SIZE_MAX - row_bytes) / (height - 1))) {
        return false;
    }

    pixels_.resize(static_cast<size_t>(width) * height);
    auto& header = bitmap_.bmiHeader;
    header.biSize = sizeof(BITMAPINFOHEADER);
    header.biWidth = static_cast<LONG>(width);
    header.biHeight = -static_cast<LONG>(height); // Top row first.
    header.biPlanes = 1;
    header.biBitCount = 32;
    header.biCompression = BI_RGB;

    const auto* bytes = static_cast<const uint8_t*>(data);
    const bool rgb565 = format_ == RETRO_PIXEL_FORMAT_RGB565;
    for (unsigned y = 0; y < height; ++y) {
        const auto* src = bytes + y * pitch;
        auto* dst = pixels_.data() + y * width;
        if (xrgb) {
            std::memcpy(dst, src, row_bytes);
            continue;
        }
        for (unsigned x = 0; x < width; ++x) {
            uint16_t pixel;
            std::memcpy(&pixel, src + x * sizeof(pixel), sizeof(pixel));
            const auto red = ((pixel >> (rgb565 ? 11 : 10)) & 31u) * 255 / 31;
            const auto green = rgb565 ? ((pixel >> 5) & 63u) * 255 / 63
                                      : ((pixel >> 5) & 31u) * 255 / 31;
            const auto blue = (pixel & 31u) * 255 / 31;
            dst[x] = (red << 16) | (green << 8) | blue;
        }
    }
    if (window_) InvalidateRect(window_, nullptr, FALSE);
    return true;
}

void PreviewWindow::paint() {
    PAINTSTRUCT paint{};
    const auto dc = BeginPaint(window_, &paint);
    RECT client{};
    GetClientRect(window_, &client);
    const auto black = static_cast<HBRUSH>(GetStockObject(BLACK_BRUSH));
    const auto width = client.right;
    const auto height = client.bottom;
    if (pixels_.empty() || width <= 0 || height <= 0) {
        FillRect(dc, &client, black);
    } else {
        const auto source_width = bitmap_.bmiHeader.biWidth;
        const auto source_height = -bitmap_.bmiHeader.biHeight;
        const auto aspect = std::isfinite(aspect_) && aspect_ > 0
            ? aspect_ : static_cast<double>(source_width) / source_height;
        auto dest_width = width;
        auto dest_height = height;
        if (static_cast<double>(width) / height > aspect) {
            dest_width = std::max(1L, static_cast<LONG>(height * aspect));
        } else {
            dest_height = std::max(1L, static_cast<LONG>(width / aspect));
        }
        const auto left = (width - dest_width) / 2;
        const auto top = (height - dest_height) / 2;
        RECT borders[] = {{0, 0, width, top}, {0, top + dest_height, width, height},
                          {0, top, left, top + dest_height},
                          {left + dest_width, top, width, top + dest_height}};
        for (const auto& border : borders) FillRect(dc, &border, black);
        SetStretchBltMode(dc, COLORONCOLOR);
        StretchDIBits(dc, left, top, dest_width, dest_height, 0, 0, source_width, source_height,
                      pixels_.data(), &bitmap_, DIB_RGB_COLORS, SRCCOPY);
    }
    EndPaint(window_, &paint);
}

LRESULT CALLBACK PreviewWindow::window_proc(HWND window, UINT message, WPARAM key, LPARAM parameter) {
    if (message == WM_NCCREATE) {
        const auto* create = reinterpret_cast<const CREATESTRUCTW*>(parameter);
        auto* preview = static_cast<PreviewWindow*>(create->lpCreateParams);
        preview->window_ = window;
        SetWindowLongPtrW(window, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(preview));
    }
    auto* preview = reinterpret_cast<PreviewWindow*>(GetWindowLongPtrW(window, GWLP_USERDATA));
    if (!preview) return DefWindowProcW(window, message, key, parameter);
    switch (message) {
    case WM_PAINT:
        preview->paint();
        return 0;
    case WM_KILLFOCUS:
        preview->buttons_ = 0;
        break;
    case WM_KEYDOWN:
        if (key == VK_ESCAPE) preview->closing_ = true;
        preview->buttons_ |= key_mask(key);
        return 0;
    case WM_KEYUP:
        preview->buttons_ &= static_cast<uint16_t>(~key_mask(key));
        return 0;
    case WM_CLOSE:
        preview->closing_ = true;
        return 0;
    }
    return DefWindowProcW(window, message, key, parameter);
}

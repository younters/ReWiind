#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdint.h>

// The renderer still uses Vulkan on virtual displays whose driver cannot
// map a swapchain image. The source includes padding at the end of each row.
bool rewiind_vulkan_bitmap(uint64_t handle, uint32_t width, uint32_t height, uint32_t stride, const void *pixels) {
    HWND window = (HWND)(uintptr_t)handle;
    RECT r;
    if (!GetClientRect(window, &r) || !r.right || !r.bottom) return false;
    BITMAPINFO info = {.bmiHeader = {.biSize = sizeof(BITMAPINFOHEADER), .biWidth = (LONG)(stride / 4),
        .biHeight = -(LONG)height, .biPlanes = 1, .biBitCount = 32, .biCompression = BI_RGB}};
    HDC dc = GetDC(window);
    if (!dc) return false;
    int rows = StretchDIBits(dc, 0, 0, r.right, r.bottom, 0, 0, (int)width, (int)height,
                             pixels, &info, DIB_RGB_COLORS, SRCCOPY);
    ReleaseDC(window, dc);
    return rows != 0 && rows != GDI_ERROR;
}

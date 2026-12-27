// Win32 owns the caption, its Settings button and the native popups. A
// separate child window holds the Vulkan surface so no chrome is drawn over
// the game. SDL translates that child's input, including file drops.
#define WIN32_LEAN_AND_MEAN
#define UNICODE
#define _UNICODE
#include <windows.h>
#include <windowsx.h>
#include <commctrl.h>
#include <dwmapi.h>
#include <stdlib.h>
#include <wchar.h>
#include <SDL3/SDL.h>
#include "file_menu.h"

enum { SETTINGS = 40, ABOUT, LICENSES, OPEN_MENU = WM_APP + 1 };

static struct {
    HWND frame, content, settings, licenses;
    HINSTANCE instance;
    SDL_Window *window;
    HFONT font;
    HBRUSH brush;
    UINT dpi, flags, command;
    bool fullscreen, dark, tracking;
} ui;

static wchar_t *wide(const char *s) {
    int n = MultiByteToWideChar(CP_UTF8, 0, s, -1, NULL, 0);
    wchar_t *text = n ? malloc((size_t)n * sizeof *text) : NULL;
    if (text) MultiByteToWideChar(CP_UTF8, 0, s, -1, text, n);
    return text;
}

static int px(int points) { return MulDiv(points, ui.dpi, 96); }
static int border(void) {
    return GetSystemMetricsForDpi(SM_CYFRAME, ui.dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, ui.dpi);
}
static int caption(void) {
    return ui.fullscreen ? 0 : max(px(38), GetSystemMetricsForDpi(SM_CYCAPTION, ui.dpi) + border());
}

int rewiind_desktop_system_theme(void) {
    DWORD light = 1, bytes = sizeof light;
    RegGetValueW(HKEY_CURRENT_USER, L"Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
                 L"AppsUseLightTheme", RRF_RT_REG_DWORD, NULL, &light, &bytes);
    return light ? 1 : 2;
}

static void theme(HWND window) {
    HIGHCONTRASTW contrast = {.cbSize = sizeof contrast};
    SystemParametersInfoW(SPI_GETHIGHCONTRAST, sizeof contrast, &contrast, 0);
    ui.dark = !(contrast.dwFlags & HCF_HIGHCONTRASTON) && rewiind_desktop_system_theme() == 2;
    BOOL dark = ui.dark;
    DwmSetWindowAttribute(window, 20 /* DWMWA_USE_IMMERSIVE_DARK_MODE */, &dark, sizeof dark);
    if (ui.brush) DeleteObject(ui.brush);
    ui.brush = CreateSolidBrush(ui.dark ? RGB(35, 36, 39) : GetSysColor(COLOR_WINDOW));
    NONCLIENTMETRICSW metrics = {.cbSize = sizeof metrics};
    SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS, sizeof metrics, &metrics, 0, ui.dpi);
    HFONT font = CreateFontIndirectW(&metrics.lfMessageFont);
    if (ui.settings) SendMessageW(ui.settings, WM_SETFONT, (WPARAM)font, TRUE);
    if (ui.licenses) SendDlgItemMessageW(ui.licenses, 1, WM_SETFONT, (WPARAM)font, TRUE);
    if (ui.font) DeleteObject(ui.font);
    ui.font = font;
    InvalidateRect(window, NULL, TRUE);
}

static void arrange(HWND frame) {
    RECT r;
    GetClientRect(frame, &r);
    int top = caption(), width = px(112);
    int reserve = max(3 * GetSystemMetricsForDpi(SM_CXSIZE, ui.dpi), px(138)) + px(12);
    if (ui.settings) {
        SetWindowPos(ui.settings, NULL, max(0, r.right - reserve - width), (top - px(28)) / 2,
                     width, px(28), SWP_NOZORDER | SWP_NOACTIVATE);
        ShowWindow(ui.settings, ui.fullscreen ? SW_HIDE : SW_SHOWNOACTIVATE);
    }
    if (ui.content)
        SetWindowPos(ui.content, NULL, 0, top, max(1, r.right), max(1, r.bottom - top), SWP_NOACTIVATE | SWP_NOZORDER);
}

static void section(HMENU menu, RWSection group) {
    if (!group.heading) return;
    wchar_t *title = wide(group.heading);
    AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, title);
    free(title);
    int start = GetMenuItemCount(menu);
    for (int i = 0; i < 2; ++i) {
        RWItem row = group.items[i];
        wchar_t *label = wide(row.label);
        AppendMenuW(menu, MF_STRING | (ui.flags & RW_LOCKED ? MF_GRAYED : 0), row.command, label);
        free(label);
    }
    CheckMenuRadioItem(menu, start, start + 1, start + (group.items[1].selected ? 1 : 0), MF_BYPOSITION);
    AppendMenuW(menu, MF_SEPARATOR, 0, NULL);
}

static LRESULT CALLBACK notices(HWND w, UINT message, WPARAM wp, LPARAM lp) {
    switch (message) {
    case WM_CREATE: {
        HWND text = CreateWindowExW(WS_EX_CLIENTEDGE, L"EDIT", L"",
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL,
            0, 0, 0, 0, w, (HMENU)1, ui.instance, NULL);
        SendMessageW(text, WM_SETFONT, (WPARAM)ui.font, FALSE);
        SendMessageW(text, EM_SETMARGINS, EC_LEFTMARGIN | EC_RIGHTMARGIN, MAKELPARAM(px(12), px(12)));
        size_t length = 1;
        for (size_t i = 0; i < ARRAYSIZE(rw_notices); i++)
            length += 2 * (strlen(rw_notices[i].title) + strlen(rw_notices[i].text)) + 8;
        char *all = malloc(length);
        if (!all) return -1;
        char *to = all;
        for (size_t i = 0; i < ARRAYSIZE(rw_notices); i++) {
            const char *parts[] = {rw_notices[i].title, rw_notices[i].text};
            for (int part = 0; part < 2; ++part) {
                for (const char *p = parts[part]; *p; ++p) {
                    if (*p == '\r') continue;
                    if (*p == '\n') *to++ = '\r';
                    *to++ = *p;
                }
                memcpy(to, "\r\n\r\n", 4);
                to += 4;
            }
        }
        *to = 0;
        wchar_t *body = wide(all);
        free(all);
        SetWindowTextW(text, body);
        free(body);
        return 0;
    }
    case WM_SETFOCUS: SetFocus(GetDlgItem(w, 1)); return 0;
    case WM_SIZE: MoveWindow(GetDlgItem(w, 1), 0, 0, LOWORD(lp), HIWORD(lp), TRUE); return 0;
    case WM_DESTROY: ui.licenses = NULL; return 0;
    }
    return DefWindowProcW(w, message, wp, lp);
}

static void show_licenses(void) {
    if (!ui.licenses) {
        RECT r;
        GetWindowRect(ui.frame, &r);
        int width = min(px(720), r.right - r.left), height = min(px(520), r.bottom - r.top);
        ui.licenses = CreateWindowExW(0, L"ReWiindNotices", L"ReWiind Licenses", WS_OVERLAPPEDWINDOW,
            (r.right + r.left - width) / 2, (r.bottom + r.top - height) / 2, width, height, ui.frame, NULL, ui.instance, NULL);
    }
    ShowWindow(ui.licenses, SW_RESTORE);
    SetForegroundWindow(ui.licenses);
}

static void choose(HWND w) {
    if (ui.tracking) return;
    HMENU menu = CreatePopupMenu();
    if (!menu) return;
    ui.tracking = true;
    section(menu, rw_main_section(ui.flags));
    section(menu, rw_home_section(ui.flags));
    if (ui.flags & RW_HAS_DISPLAY) {
        AppendMenuW(menu, MF_STRING | (ui.flags & RW_LOCKED ? MF_GRAYED : 0), RW_DISPLAY, L"&Display Settings…");
        AppendMenuW(menu, MF_SEPARATOR, 0, NULL);
    }
    AppendMenuW(menu, MF_STRING, ABOUT, L"&About ReWiind");
    AppendMenuW(menu, MF_STRING, LICENSES, L"&Licenses…");
    AppendMenuW(menu, MF_SEPARATOR, 0, NULL);
    AppendMenuW(menu, MF_STRING, RW_CLOSE, L"&Close Window\tAlt+F4");
    RECT from;
    GetWindowRect(ui.fullscreen ? ui.frame : ui.settings, &from);
    int action = TrackPopupMenuEx(menu, TPM_RETURNCMD | TPM_RIGHTALIGN | TPM_RIGHTBUTTON,
                                  from.right, ui.fullscreen ? from.top : from.bottom, w, NULL);
    DestroyMenu(menu);
    ui.tracking = false;
    SetFocus(ui.content);
    if (action == ABOUT) {
        wchar_t *text = wide(rw_about);
        wchar_t *site = wide(rw_site);
        TASKDIALOGCONFIG info = {.cbSize = sizeof info, .hwndParent = w, .hInstance = ui.instance,
            .dwFlags = TDF_POSITION_RELATIVE_TO_WINDOW | TDF_SIZE_TO_CONTENT,
            .dwCommonButtons = TDCBF_OK_BUTTON, .pszWindowTitle = L"About ReWiind",
            .pszMainIcon = MAKEINTRESOURCEW(1), .pszMainInstruction = L"ReWiind", .pszContent = text, .pszFooter = site};
        if (FAILED(TaskDialogIndirect(&info, NULL, NULL, NULL))) MessageBoxW(w, text, L"About ReWiind", MB_OK);
        free(site);
        free(text);
    } else if (action == LICENSES) show_licenses();
    else if (action) ui.command = action;
}

static bool menu_key(UINT message, WPARAM wp, LPARAM lp) {
    return (message == WM_KEYDOWN || message == WM_SYSKEYDOWN) &&
           (wp == VK_F10 || (wp == 'S' && (lp & (1u << 29))));
}

static LRESULT CALLBACK input(HWND w, UINT msg, WPARAM wp, LPARAM lp, UINT_PTR id, DWORD_PTR data) {
    (void)id; (void)data;
    if (menu_key(msg, wp, lp)) { PostMessageW(ui.frame, OPEN_MENU, 0, 0); return 0; }
    if (msg == WM_SYSKEYDOWN && wp == VK_F4) { PostMessageW(ui.frame, WM_CLOSE, 0, 0); return 0; }
    return DefSubclassProc(w, msg, wp, lp);
}

static LRESULT CALLBACK frame(HWND w, UINT msg, WPARAM wp, LPARAM lp) {
    LRESULT result;
    if (!ui.fullscreen && DwmDefWindowProc(w, msg, wp, lp, &result)) return result;
    if (menu_key(msg, wp, lp)) { PostMessageW(w, OPEN_MENU, 0, 0); return 0; }
    switch (msg) {
    case WM_NCCALCSIZE:
        if (wp && !ui.fullscreen) {
            RECT *r = &((NCCALCSIZE_PARAMS *)lp)->rgrc[0];
            LONG top = r->top;
            DefWindowProcW(w, msg, wp, lp);
            r->top = top + (IsZoomed(w) ? border() : 0);
            return 0;
        }
        break;
    case WM_NCHITTEST: {
        if (ui.fullscreen) return HTCLIENT;
        POINT p = {GET_X_LPARAM(lp), GET_Y_LPARAM(lp)};
        ScreenToClient(w, &p);
        result = DefWindowProcW(w, msg, wp, lp);
        if (result != HTCLIENT) return result;
        if (p.y < border() && !IsZoomed(w)) return HTTOP;
        if (p.y < caption()) return p.x < px(35) ? HTSYSMENU : HTCAPTION;
        return HTCLIENT;
    }
    case WM_GETMINMAXINFO:
        ((MINMAXINFO *)lp)->ptMinTrackSize = (POINT){px(420), px(300)};
        return 0;
    case WM_CREATE: {
        ui.dpi = GetDpiForWindow(w);
        MARGINS margins = {0, 0, 1, 0};
        DwmExtendFrameIntoClientArea(w, &margins);
        ui.settings = CreateWindowExW(0, L"BUTTON", L"&Settings  ▾", WS_CHILD | WS_TABSTOP | BS_PUSHBUTTON,
                                      0, 0, 0, 0, w, (HMENU)SETTINGS, ui.instance, NULL);
        theme(w);
        return ui.settings ? 0 : -1;
    }
    case WM_DPICHANGED: {
        ui.dpi = HIWORD(wp);
        RECT *r = (RECT *)lp;
        SetWindowPos(w, NULL, r->left, r->top, r->right - r->left, r->bottom - r->top, SWP_NOZORDER | SWP_NOACTIVATE);
        theme(w);
        arrange(w);
        return 0;
    }
    case WM_SETTINGCHANGE: case WM_THEMECHANGED: theme(w); break;
    case WM_SIZE: if (wp != SIZE_MINIMIZED) arrange(w); return 0;
    case WM_PAINT: {
        PAINTSTRUCT ps;
        HDC dc = BeginPaint(w, &ps);
        if (!ui.fullscreen) {
            RECT r;
            GetClientRect(w, &r);
            r.bottom = caption();
            FillRect(dc, &r, ui.brush);
            int icon = px(20);
            DrawIconEx(dc, px(10), (r.bottom - icon) / 2, LoadIconW(ui.instance, MAKEINTRESOURCEW(1)),
                       icon, icon, 0, NULL, DI_NORMAL);
            RECT button;
            GetWindowRect(ui.settings, &button);
            MapWindowPoints(NULL, w, (POINT *)&button, 2);
            r.left = px(40);
            r.right = max(r.left, button.left - px(12));
            wchar_t title[1024] = {0};
            GetWindowTextW(w, title, ARRAYSIZE(title));
            HGDIOBJ old = SelectObject(dc, ui.font);
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, ui.dark ? RGB(244,246,248) : GetSysColor(COLOR_WINDOWTEXT));
            DrawTextW(dc, title, -1, &r, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
            SelectObject(dc, old);
        }
        EndPaint(w, &ps);
        return 0;
    }
    case WM_SETFOCUS: if (ui.content) SetFocus(ui.content); return 0;
    case WM_COMMAND:
        if (LOWORD(wp) != SETTINGS || HIWORD(wp) != BN_CLICKED) break;
        // fall through
    case OPEN_MENU: choose(w); return 0;
    case WM_CLOSE: ui.command = RW_CLOSE; return 0;
    }
    return DefWindowProcW(w, msg, wp, lp);
}

bool rewiind_desktop_start_video(uint32_t flags) {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    if (!SDL_InitSubSystem(flags)) return false;
    ui.instance = GetModuleHandleW(NULL);
    INITCOMMONCONTROLSEX init = {sizeof init, ICC_STANDARD_CLASSES};
    InitCommonControlsEx(&init);
    WNDCLASSW wc = {.style = CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS, .lpfnWndProc = frame,
        .hInstance = ui.instance, .hIcon = LoadIconW(ui.instance, MAKEINTRESOURCEW(1)), .hCursor = LoadCursorW(NULL, IDC_ARROW),
        .lpszClassName = L"ReWiindFrame"};
    RegisterClassW(&wc);
    wc.lpszClassName = L"ReWiindNotices";
    wc.lpfnWndProc = notices;
    RegisterClassW(&wc);
    return true;
}

void rewiind_desktop_drop_menu(uint64_t handle) {
    if ((uintptr_t)ui.window != handle) return;
    if (ui.content) RemoveWindowSubclass(ui.content, input, 1);
    if (ui.window) SDL_DestroyWindow(ui.window);
    if (ui.frame) DestroyWindow(ui.frame);
    if (ui.brush) DeleteObject(ui.brush);
    if (ui.font) DeleteObject(ui.font);
    ui = (typeof(ui)){0};
}

uint64_t rewiind_desktop_window(const char *title, int width, int height, bool active) {
    ui.dpi = GetDpiForSystem();
    RECT work;
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0);
    width = min(px(width) + 2 * border(), work.right - work.left);
    height = min(px(height) + caption() + border(), work.bottom - work.top);
    wchar_t *name = wide(title);
    ui.frame = CreateWindowExW(0, L"ReWiindFrame", name, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
        work.left + (work.right - work.left - width) / 2, work.top + (work.bottom - work.top - height) / 2,
        width, height, NULL, NULL, ui.instance, NULL);
    free(name);
    if (ui.frame) ui.content = CreateWindowExW(0, L"STATIC", L"", WS_CHILD | WS_VISIBLE | SS_NOTIFY,
                                            0, 0, 1, 1, ui.frame, NULL, ui.instance, NULL);
    if (!ui.content) {
        SDL_SetError("Could not create the ReWiind window (Windows error %lu)", GetLastError());
        rewiind_desktop_drop_menu(0);
        return 0;
    }
    SetWindowPos(ui.frame, NULL, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    arrange(ui.frame);
    SDL_PropertiesID props = SDL_CreateProperties();
    SDL_SetPointerProperty(props, SDL_PROP_WINDOW_CREATE_WIN32_HWND_POINTER, ui.content);
    SDL_SetBooleanProperty(props, SDL_PROP_WINDOW_CREATE_HIGH_PIXEL_DENSITY_BOOLEAN, true);
    ui.window = SDL_CreateWindowWithProperties(props);
    SDL_DestroyProperties(props);
    if (!ui.window) { rewiind_desktop_drop_menu(0); return 0; }
    SetWindowSubclass(ui.content, input, 1, 0);
    ShowWindow(ui.frame, active ? SW_SHOW : SW_SHOWNOACTIVATE);
    if (active) SetFocus(ui.content);
    return (uintptr_t)ui.window;
}

void rewiind_desktop_file_menu(uint64_t handle, uint32_t flags) {
    if ((uintptr_t)ui.window == handle) ui.flags = flags;
}

uint32_t rewiind_desktop_menu_command(uint64_t handle) {
    if ((uintptr_t)ui.window != handle) return 0;
    UINT command = ui.command;
    ui.command = 0;
    return command;
}

int rewiind_desktop_surface(uint64_t handle, uint64_t *instance, uint64_t *drawable) {
    if ((uintptr_t)ui.window != handle || !ui.content) return 0;
    *instance = (uintptr_t)ui.instance;
    *drawable = (uintptr_t)ui.content;
    return 3;
}

void rewiind_desktop_cursor(bool visible) {
    if (visible) SDL_ShowCursor(); else SDL_HideCursor();
}

void rewiind_desktop_rename(uint64_t handle, const char *title) {
    if ((uintptr_t)ui.window != handle) return;
    wchar_t *text = wide(title);
    SetWindowTextW(ui.frame, text);
    InvalidateRect(ui.frame, NULL, FALSE);
    free(text);
}

void rewiind_desktop_hide(uint64_t handle) {
    if ((uintptr_t)ui.window == handle) ShowWindow(ui.frame, SW_HIDE);
}

void rewiind_desktop_restore(uint64_t handle, bool move, int x, int y, bool maximize, bool fullscreen) {
    if ((uintptr_t)ui.window != handle) return;
    if (move) SetWindowPos(ui.frame, NULL, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    if (fullscreen) {
        ui.fullscreen = true;
        MONITORINFO mi = {.cbSize = sizeof mi};
        GetMonitorInfoW(MonitorFromWindow(ui.frame, MONITOR_DEFAULTTONEAREST), &mi);
        RECT r = mi.rcMonitor;
        SetWindowLongPtrW(ui.frame, GWL_STYLE, WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN);
        SetWindowPos(ui.frame, HWND_TOP, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_FRAMECHANGED);
        arrange(ui.frame);
    } else if (maximize) ShowWindow(ui.frame, SW_MAXIMIZE);
}

uint64_t rewiind_desktop_frame(uint64_t handle, int *x, int *y, int *width, int *height, int *scale) {
    if (!handle || (uintptr_t)ui.window != handle) return SDL_WINDOW_HIDDEN;
    RECT r, view;
    GetWindowRect(ui.frame, &r);
    GetClientRect(ui.content, &view);
    *x = r.left;
    *y = r.top;
    *width = view.right;
    *height = view.bottom;
    *scale = (int)ui.dpi;
    return (ui.fullscreen ? SDL_WINDOW_FULLSCREEN : 0)
        | (IsZoomed(ui.frame) ? SDL_WINDOW_MAXIMIZED : 0) | (IsIconic(ui.frame) ? SDL_WINDOW_MINIMIZED : 0)
        | (!IsWindowVisible(ui.frame) ? SDL_WINDOW_HIDDEN : 0);
}

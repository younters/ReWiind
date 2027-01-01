// Windows owns the frame and notification area. The native popup is also
// reachable with F10. SDL handles input and drops on the Vulkan child window.
#define WIN32_LEAN_AND_MEAN
#define UNICODE
#define _UNICODE
#include <windows.h>
#include <windowsx.h>
#include <shellapi.h>
#include <commctrl.h>
#include <dwmapi.h>
#include <stdlib.h>
#include <wchar.h>
#include <SDL3/SDL.h>
#include "file_menu.h"

enum { ABOUT = 40, LICENSES, OPEN_MENU = WM_APP + 1, STATUS_MENU };

static struct {
    HWND frame, content, licenses;
    HINSTANCE instance;
    SDL_Window *window;
    HFONT font;
    NOTIFYICONDATAW status;
    UINT restart;
    UINT dpi, flags, command;
    bool fullscreen, tracking, modern, playing;
    wchar_t version[32];
} ui;

static wchar_t *wide(const char *s) {
    int n = MultiByteToWideChar(CP_UTF8, 0, s, -1, NULL, 0);
    wchar_t *text = n ? malloc((size_t)n * sizeof *text) : NULL;
    if (text) MultiByteToWideChar(CP_UTF8, 0, s, -1, text, n);
    return text;
}

static int px(int points) { return MulDiv(points, ui.dpi, 96); }
static void install_status(HWND window) {
    ui.status = (NOTIFYICONDATAW){.cbSize = sizeof ui.status, .hWnd = window, .uID = 1,
        .uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_SHOWTIP, .uCallbackMessage = STATUS_MENU,
        .hIcon = LoadIconW(ui.instance, MAKEINTRESOURCEW(1))};
    wcscpy_s(ui.status.szTip, ARRAYSIZE(ui.status.szTip), L"ReWiind");
    if (Shell_NotifyIconW(NIM_ADD, &ui.status)) {
        ui.status.uVersion = NOTIFYICON_VERSION_4;
        ui.modern = Shell_NotifyIconW(NIM_SETVERSION, &ui.status);
    }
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
    BOOL dark = !(contrast.dwFlags & HCF_HIGHCONTRASTON) && rewiind_desktop_system_theme() == 2;
    DwmSetWindowAttribute(window, 20 /* DWMWA_USE_IMMERSIVE_DARK_MODE */, &dark, sizeof dark);
    NONCLIENTMETRICSW metrics = {.cbSize = sizeof metrics};
    SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS, sizeof metrics, &metrics, 0, ui.dpi);
    HFONT font = CreateFontIndirectW(&metrics.lfMessageFont);
    if (ui.licenses) SendDlgItemMessageW(ui.licenses, 1, WM_SETFONT, (WPARAM)font, TRUE);
    if (ui.font) DeleteObject(ui.font);
    ui.font = font;
    InvalidateRect(window, NULL, TRUE);
}

static void arrange(HWND frame) {
    RECT r;
    GetClientRect(frame, &r);
    if (ui.content)
        SetWindowPos(ui.content, NULL, 0, 0, max(1, r.right), max(1, r.bottom), SWP_NOACTIVATE | SWP_NOZORDER);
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

static void choose(HWND w, POINT anchor) {
    if (ui.tracking) return;
    HMENU menu = CreatePopupMenu();
    if (!menu) return;
    ui.tracking = true;
    section(menu, rw_main_section(ui.flags));
    section(menu, rw_home_section(ui.flags));
    if (ui.flags & RW_HAS_DISPLAY) {
        UINT flags = MF_STRING | (ui.flags & RW_LOCKED ? MF_GRAYED : 0);
        AppendMenuW(menu, flags, RW_DISPLAY, L"&Display Settings…");
        AppendMenuW(menu, flags, RW_CONTROLLERS, L"&Controllers…");
        AppendMenuW(menu, MF_SEPARATOR, 0, NULL);
    }
    AppendMenuW(menu, MF_STRING, ABOUT, L"&About ReWiind");
    AppendMenuW(menu, MF_STRING, LICENSES, L"&Licenses…");
    AppendMenuW(menu, MF_SEPARATOR, 0, NULL);
    AppendMenuW(menu, MF_STRING, RW_CLOSE, L"&Close Window\tAlt+F4");
    SetForegroundWindow(w);
    int action = TrackPopupMenuEx(menu, TPM_RETURNCMD | TPM_RIGHTALIGN | TPM_RIGHTBUTTON,
                                  anchor.x, anchor.y, w, NULL);
    PostMessageW(w, WM_NULL, 0, 0);
    DestroyMenu(menu);
    ui.tracking = false;
    if (action && action != RW_CLOSE) {
        if (IsIconic(w)) ShowWindow(w, SW_RESTORE);
        SetFocus(ui.content);
    }
    if (action == ABOUT) {
        wchar_t *text = wide(rw_about);
        wchar_t *site = wide(rw_site);
        wchar_t name[48];
        swprintf(name, ARRAYSIZE(name), L"ReWiind %ls", ui.version);
        TASKDIALOGCONFIG info = {.cbSize = sizeof info, .hwndParent = w, .hInstance = ui.instance,
            .dwFlags = TDF_POSITION_RELATIVE_TO_WINDOW | TDF_SIZE_TO_CONTENT,
            .dwCommonButtons = TDCBF_OK_BUTTON, .pszWindowTitle = L"About ReWiind",
            .pszMainIcon = MAKEINTRESOURCEW(1), .pszMainInstruction = name, .pszContent = text, .pszFooter = site};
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
    if (msg == ui.restart && ui.restart) {
        if (IsWindowVisible(w)) install_status(w);
        return 0;
    }
    if (menu_key(msg, wp, lp)) { PostMessageW(w, OPEN_MENU, 0, 0); return 0; }
    switch (msg) {
    case WM_SYSCOMMAND:
        if (ui.playing && ((wp & 0xfff0) == SC_SCREENSAVE || (wp & 0xfff0) == SC_MONITORPOWER))
            return 0;
        break;
    case STATUS_MENU: {
        UINT event = LOWORD(lp);
        POINT at;
        if (ui.modern) {
            if (event != NIN_SELECT && event != NIN_KEYSELECT && event != WM_CONTEXTMENU) return 0;
            at = (POINT){GET_X_LPARAM(wp), GET_Y_LPARAM(wp)};
            if (at.x == -1 && at.y == -1) GetCursorPos(&at);
        } else {
            if (event != WM_LBUTTONUP && event != WM_RBUTTONUP) return 0;
            GetCursorPos(&at);
        }
        choose(w, at);
        return 0;
    }
    case WM_GETMINMAXINFO:
        ((MINMAXINFO *)lp)->ptMinTrackSize = (POINT){px(420), px(300)};
        return 0;
    case WM_CREATE: {
        ui.dpi = GetDpiForWindow(w);
        theme(w);
        return 0;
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
    case WM_SETFOCUS: if (ui.content) SetFocus(ui.content); return 0;
    case OPEN_MENU: {
        RECT area;
        GetWindowRect(ui.content, &area);
        choose(w, (POINT){area.right, area.top});
        return 0;
    }
    case WM_CLOSE: ui.command = RW_CLOSE; return 0;
    }
    return DefWindowProcW(w, msg, wp, lp);
}

bool rewiind_desktop_start_video(uint32_t flags) {
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    if (!SDL_InitSubSystem(flags)) return false;
    // SDL starts with a blanket inhibit. Only the foreground game needs it.
    SDL_EnableScreenSaver();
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

void rewiind_desktop_keep_awake(bool on) {
    if (ui.playing == on) return;
    ui.playing = on;
    SetThreadExecutionState(ES_CONTINUOUS | (on ? ES_DISPLAY_REQUIRED : 0));
}

void rewiind_desktop_drop_menu(uint64_t handle) {
    if ((uintptr_t)ui.window != handle) return;
    rewiind_desktop_keep_awake(false);
    if (ui.status.hWnd) Shell_NotifyIconW(NIM_DELETE, &ui.status);
    if (ui.content) RemoveWindowSubclass(ui.content, input, 1);
    if (ui.window) SDL_DestroyWindow(ui.window);
    if (ui.frame) DestroyWindow(ui.frame);
    if (ui.font) DeleteObject(ui.font);
    ui = (typeof(ui)){0};
}

uint64_t rewiind_desktop_window(const char *title, int width, int height, bool active) {
    ui.dpi = GetDpiForSystem();
    RECT work;
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0);
    RECT desired = {0, 0, px(width), px(height)};
    AdjustWindowRectExForDpi(&desired, WS_OVERLAPPEDWINDOW, FALSE, 0, ui.dpi);
    width = min(desired.right - desired.left, work.right - work.left);
    height = min(desired.bottom - desired.top, work.bottom - work.top);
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
    ui.restart = RegisterWindowMessageW(L"TaskbarCreated");
    install_status(ui.frame);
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

void rewiind_desktop_version(const char *version) {
    wchar_t *text = wide(version);
    wcsncpy(ui.version, text ? text : L"", ARRAYSIZE(ui.version) - 1);
    free(text);
}

void rewiind_desktop_hide(uint64_t handle) {
    if ((uintptr_t)ui.window == handle) {
        Shell_NotifyIconW(NIM_DELETE, &ui.status);
        ShowWindow(ui.frame, SW_HIDE);
    }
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

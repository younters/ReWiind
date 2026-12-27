// The Blood runtime and game loader use the same dynamic library interface
// on every desktop. Resolve game DLLs by full path, including Unicode names.
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static _Thread_local char load_error[1024];

static void remember(DWORD error) {
    wchar_t message[512];
    int count = FormatMessageW(FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS, NULL,
                               error, 0, message, 512, NULL);
    while (count && (message[count - 1] == '\r' || message[count - 1] == '\n')) --count;
    int n = WideCharToMultiByte(CP_UTF8, 0, message, count, load_error, sizeof load_error - 1, NULL, NULL);
    if (n) load_error[n] = 0;
    else snprintf(load_error, sizeof load_error, "Windows error %lu", error);
}

void *dlopen(const char *name, int mode) {
    (void)mode;
    load_error[0] = 0;
    if (!name) return GetModuleHandleW(NULL);
    int n = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, name, -1, NULL, 0);
    if (n <= 0) { remember(GetLastError()); return NULL; }
    wchar_t *w = calloc(n, sizeof *w);
    if (!w) { remember(ERROR_OUTOFMEMORY); return NULL; }
    MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, name, -1, w, n);
    HMODULE library = NULL;
    if (wcschr(w, L'/') || wcschr(w, L'\\') || wcschr(w, L':')) {
        DWORD size = GetFullPathNameW(w, 0, NULL, NULL);
        wchar_t *full = size ? calloc(size, sizeof *full) : NULL;
        if (full) {
            DWORD length = GetFullPathNameW(w, size, full, NULL);
            if (length && length < size)
                library = LoadLibraryExW(full, NULL, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
        }
        if (!library) remember(GetLastError());
        free(full);
    } else {
        library = LoadLibraryExW(w, NULL, LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
        if (!library) remember(GetLastError());
    }
    free(w);
    return library;
}

void *dlsym(void *library, const char *name) {
    FARPROC function = GetProcAddress((HMODULE)library, name);
    if (!function) remember(GetLastError());
    else load_error[0] = 0;
    return (void *)function;
}

int dlclose(void *library) { return FreeLibrary((HMODULE)library) ? 0 : -1; }
const char *dlerror(void) { return load_error[0] ? load_error : NULL; }

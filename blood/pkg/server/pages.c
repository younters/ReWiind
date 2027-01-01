/* The page that makes a phone the console's GamePad, in the program itself: it is there wherever a title plays. */
#ifndef __wasm__
#include <stddef.h>
#include <string.h>

static const unsigned char gamepad_html[] = {
#embed "../../../web/gamepad.html"
};
static const unsigned char gamepad_mjs[] = {
#embed "../../../web/gamepad.mjs"
};
static const unsigned char phone_motion_mjs[] = {
#embed "../../../web/phone-motion.mjs"
};
static const unsigned char phone_touch_mjs[] = {
#embed "../../../web/phone-touch.mjs"
};
static const unsigned char phone_screen_mjs[] = {
#embed "../../../web/phone-screen.mjs"
};
static const unsigned char picture_stream_mjs[] = {
#embed "../../../web/picture-stream.mjs"
};
static const unsigned char remote_boot_js[] = {
#embed "../../../web/remote-boot.js"
};

static const struct { const char *name; const unsigned char *data; size_t length; } files[] = {
    { "gamepad.html", gamepad_html, sizeof(gamepad_html) },
    { "gamepad.mjs", gamepad_mjs, sizeof(gamepad_mjs) },
    { "phone-motion.mjs", phone_motion_mjs, sizeof(phone_motion_mjs) },
    { "phone-touch.mjs", phone_touch_mjs, sizeof(phone_touch_mjs) },
    { "phone-screen.mjs", phone_screen_mjs, sizeof(phone_screen_mjs) },
    { "picture-stream.mjs", picture_stream_mjs, sizeof(picture_stream_mjs) },
    { "remote-boot.js", remote_boot_js, sizeof(remote_boot_js) },
};

/* How long the file is, or 0 if there is none of that name. Copies it if there is room. */
size_t rewiind_server_page(const unsigned char *name, size_t name_length, unsigned char *out, size_t room)
{
    size_t i;
    for (i = 0; i < sizeof(files) / sizeof(files[0]); i++) {
        if (strlen(files[i].name) == name_length && memcmp(files[i].name, name, name_length) == 0) {
            if (files[i].length <= room) {
                memcpy(out, files[i].data, files[i].length);
            }
            return files[i].length;
        }
    }
    return 0;
}
#endif

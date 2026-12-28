// GameCube video adapter for bobjrsenior's public-domain Triangle Transmission.
// Only the rules, player state and controller loop come from the game. The
// sample builder leaves out the tutorial renderer and its console setup.
#include <gccore.h>
#include <math.h>
#include <stdlib.h>

static void present(const PADStatus *pads);
#include "game.inc"

static _Alignas(32) unsigned char fifo[128 * 1024];
static void *screens[2];
static unsigned back;
static const u32 colors[] = {0x3cd6ffff, 0xff667fff, 0xffcd47ff, 0x86ef92ff};

static void vertex(float x, float y, u32 color) {
    GX_Position3f32(x, y, -1);
    GX_Color1u32(color);
}

// A triangular marker in playfield coordinates, pointing along the stick
// or the projectile's velocity. No angle conversion is needed.
static void marker(float x, float y, float dx, float dy, float size, u32 color) {
    if (!dx && !dy) dy = 1;
    float k = size / sqrtf(dx * dx + dy * dy);
    dx *= k;
    dy *= k;
    GX_Begin(GX_TRIANGLES, GX_VTXFMT0, 3);
    vertex(x + dx, y + dy, color);
    vertex(x - dx - dy, y - dy + dx, color);
    vertex(x - dx + dy, y - dy - dx, color);
    GX_End();
}

static void present(const PADStatus *pads) {
    for (int i = 0; i < MAX_PLAYER_COUNT; ++i) {
        const Player *p = &players[i];
        if (p->active && !p->dead)
            marker(p->xPos, p->yPos, pads[i].stickX, pads[i].stickY,
                   fminf(9, p->scale * .25f), colors[i]);
    }
    for (int i = 0; i < MAX_BULLET_COUNT; ++i) {
        const Bullet *b = &bullets[i];
        if (b->active)
            marker(b->xPos, b->yPos, b->xVelocity, b->yVelocity,
                   players[b->ownerNumber].scale * .1f, colors[b->ownerNumber]);
    }
    GX_CopyDisp(screens[back], GX_TRUE);
    GX_DrawDone();
    VIDEO_SetNextFramebuffer(screens[back]);
    VIDEO_SetBlack(false);
    VIDEO_Flush();
    VIDEO_WaitVSync();
    back ^= 1;
}

int main(void) {
    VIDEO_Init();
    PAD_Init();
    GXRModeObj *mode = VIDEO_GetPreferredMode(NULL);
    VIDEO_Configure(mode);
    for (unsigned i = 0; i < 2; ++i)
        screens[i] = MEM_K0_TO_K1(SYS_AllocateFramebuffer(mode));

    const u16 w = mode->fbWidth, h = mode->efbHeight;
    GX_Init(fifo, sizeof fifo);
    GX_SetViewport(0, 0, w, h, 0, 1);
    GX_SetScissor(0, 0, w, h);
    GX_SetDispCopySrc(0, 0, w, h);
    GX_SetDispCopyDst(w, GX_SetDispCopyYScale(GX_GetYScaleFactor(h, mode->xfbHeight)));
    GX_SetCopyClear((GXColor){12, 23, 52, 255}, 0xffffff);
    GX_SetCopyFilter(mode->aa, mode->sample_pattern, GX_TRUE, mode->vfilter);
    GX_SetZMode(GX_FALSE, GX_ALWAYS, GX_FALSE);
    GX_SetCullMode(GX_CULL_NONE);
    GX_ClearVtxDesc();
    GX_SetVtxDesc(GX_VA_POS, GX_DIRECT);
    GX_SetVtxDesc(GX_VA_CLR0, GX_DIRECT);
    GX_SetVtxAttrFmt(GX_VTXFMT0, GX_VA_POS, GX_POS_XYZ, GX_F32, 0);
    GX_SetVtxAttrFmt(GX_VTXFMT0, GX_VA_CLR0, GX_CLR_RGBA, GX_RGBA8, 0);
    GX_SetNumChans(1);
    GX_SetChanCtrl(GX_COLOR0A0, GX_DISABLE, GX_SRC_REG, GX_SRC_VTX, 0, GX_DF_NONE, GX_AF_NONE);
    GX_SetNumTexGens(0);
    GX_SetNumTevStages(1);
    GX_SetTevOrder(GX_TEVSTAGE0, GX_TEXCOORDNULL, GX_TEXMAP_NULL, GX_COLOR0A0);
    GX_SetTevOp(GX_TEVSTAGE0, GX_PASSCLR);

    Mtx44 field;
    guOrtho(field, 4, -4, -5, 5, 0, 10);
    GX_LoadProjectionMtx(field, GX_ORTHOGRAPHIC);
    Mtx identity;
    guMtxIdentity(identity);
    GX_LoadPosMtxImm(identity, GX_PNMTX0);
    GX_SetCurrentMtx(GX_PNMTX0);
    play();
    return 0;
}

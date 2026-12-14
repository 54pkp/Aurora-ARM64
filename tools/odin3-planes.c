/* Read-only snapshot for the Odin 3's internal panel. No buffer mappings,
 * pixel reads, modesets, input devices or writes to global configuration.
 * Client capability negotiation affects only this newly opened fd.
 */
#define _GNU_SOURCE
#include <drm_fourcc.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <xf86drm.h>
#include <xf86drmMode.h>

struct plane {
    uint32_t fb, crtc, x, y, w, h, width, height;
    int32_t dst_x, dst_y;
    uint64_t rotation, type, zpos, alpha, blend;
};

static bool read_plane(int fd, uint32_t id, struct plane *out)
{
    drmModeObjectPropertiesPtr props = drmModeObjectGetProperties(fd, id, DRM_MODE_OBJECT_PLANE);
    if (!props)
        return false;
    *out = (struct plane){ .type = UINT64_MAX, .zpos = UINT64_MAX,
        .alpha = UINT64_MAX, .blend = UINT64_MAX };
    bool got_fb = false, got_crtc = false;
    for (uint32_t i = 0; i < props->count_props; i++) {
        drmModePropertyPtr p = drmModeGetProperty(fd, props->props[i]);
        if (!p)
            continue;
        uint64_t v = props->prop_values[i];
        if (!strcmp(p->name, "FB_ID")) { out->fb = v; got_fb = true; }
        else if (!strcmp(p->name, "CRTC_ID")) { out->crtc = v; got_crtc = true; }
        else if (!strcmp(p->name, "type")) out->type = v;
        else if (!strcmp(p->name, "rotation")) out->rotation = v;
        else if (!strcmp(p->name, "zpos")) out->zpos = v;
        else if (!strcmp(p->name, "alpha")) out->alpha = v;
        else if (!strcmp(p->name, "pixel blend mode")) out->blend = v;
        else if (!strcmp(p->name, "SRC_X")) out->x = v;
        else if (!strcmp(p->name, "SRC_Y")) out->y = v;
        else if (!strcmp(p->name, "SRC_W")) out->w = v;
        else if (!strcmp(p->name, "SRC_H")) out->h = v;
        else if (!strcmp(p->name, "CRTC_X")) out->dst_x = (int32_t)v;
        else if (!strcmp(p->name, "CRTC_Y")) out->dst_y = (int32_t)v;
        else if (!strcmp(p->name, "CRTC_W")) out->width = v;
        else if (!strcmp(p->name, "CRTC_H")) out->height = v;
        drmModeFreeProperty(p);
    }
    drmModeFreeObjectProperties(props);
    return got_fb && got_crtc;
}

/* A handheld can expose more than one active primary, even with no external
 * monitor. Identify DSI-1 through its current connector properties. Never use
 * drmModeGetConnector (which can reprobe connectors) or guess by plane id.
 */
static uint32_t panel_crtc(int fd)
{
    drmModeResPtr resources = drmModeGetResources(fd);
    uint32_t result = 0;
    if (!resources)
        return 0;
    for (int i = 0; i < resources->count_connectors; ++i) {
        uint32_t id = resources->connectors[i];
        drmModeConnectorPtr c = drmModeGetConnectorCurrent(fd, id);
        if (!c)
            continue;
        bool internal = c->connector_type == DRM_MODE_CONNECTOR_DSI &&
            c->connector_type_id == 1 && c->connection == DRM_MODE_CONNECTED;
        drmModeFreeConnector(c);
        if (!internal)
            continue;
        drmModeObjectPropertiesPtr props = drmModeObjectGetProperties(
            fd, id, DRM_MODE_OBJECT_CONNECTOR);
        if (!props)
            break;
        for (uint32_t j = 0; j < props->count_props; ++j) {
            drmModePropertyPtr p = drmModeGetProperty(fd, props->props[j]);
            if (!p)
                continue;
            if (!strcmp(p->name, "CRTC_ID"))
                result = props->prop_values[j];
            drmModeFreeProperty(p);
        }
        drmModeFreeObjectProperties(props);
        break;
    }
    drmModeFreeResources(resources);
    return result;
}

static void emit_optional(const char *name, uint64_t value)
{
    if (value == UINT64_MAX)
        printf("\"%s\":null,", name);
    else
        printf("\"%s\":%" PRIu64 ",", name, value);
}

static bool snapshot(int fd, uint32_t id, uint32_t internal)
{
    struct plane p, after;
    if (!read_plane(fd, id, &p))
        return false;
    if (!p.crtc || !p.fb)
        return true;

    drmModeFB2Ptr fb = drmModeGetFB2(fd, p.fb);
    /* Non-master clients without privileges receive no GEM handles.
     * This is a one-shot process. close(fd) releases any handles. */
    bool stable = read_plane(fd, id, &after) && p.fb == after.fb &&
        p.crtc == after.crtc && p.rotation == after.rotation &&
        p.w == after.w && p.h == after.h && p.x == after.x && p.y == after.y &&
        p.width == after.width && p.height == after.height &&
        p.dst_x == after.dst_x && p.dst_y == after.dst_y && p.type == after.type &&
        p.zpos == after.zpos && p.alpha == after.alpha && p.blend == after.blend;
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts)) {
        if (fb)
            drmModeFreeFB2(fb);
        return false;
    }
    const char *type = p.type == DRM_PLANE_TYPE_PRIMARY ? "primary" :
        p.type == DRM_PLANE_TYPE_OVERLAY ? "overlay" :
        p.type == DRM_PLANE_TYPE_CURSOR ? "cursor" : "unknown";
    printf("{\"t_ns\":%" PRIu64 ",\"plane\":%u,\"type\":\"%s\","
           "\"crtc\":%u,\"fb\":%u,\"stable\":%s,\"rotation_mask\":%" PRIu64 ","
           "\"source_xywh\":[%.4f,%.4f,%.4f,%.4f],\"destination\":[%u,%u],",
           (uint64_t)ts.tv_sec * UINT64_C(1000000000) + (uint64_t)ts.tv_nsec,
           id, type, p.crtc, p.fb, stable ? "true" : "false", p.rotation,
           p.x / 65536., p.y / 65536., p.w / 65536., p.h / 65536., p.width, p.height);
    printf("\"origin\":[%" PRId32 ",%" PRId32 "],\"panel_crtc\":%u,",
           p.dst_x, p.dst_y, internal);
    emit_optional("zpos", p.zpos);
    emit_optional("alpha", p.alpha);
    emit_optional("pixel_blend_mode", p.blend);
    if (fb && stable) {
        char fourcc[5] = {0};
        for (int i = 0; i < 4; i++) {
            int ch = (fb->pixel_format >> (8 * i)) & 0xff;
            fourcc[i] = ch >= 32 && ch <= 126 && ch != '"' && ch != '\\' ? ch : '?';
        }
        printf("\"buffer\":[%u,%u],\"fourcc\":\"%s\",\"modifier\":",
               fb->width, fb->height, fourcc);
        if ((fb->flags & DRM_MODE_FB_MODIFIERS) && fb->modifier != DRM_FORMAT_MOD_INVALID) {
            printf("\"0x%016" PRIx64 "\",\"qcom_compressed\":%s", fb->modifier,
                   fb->modifier == DRM_FORMAT_MOD_QCOM_COMPRESSED ? "true" : "false");
        } else {
            printf("null,\"qcom_compressed\":null");
        }
    } else {
        printf("\"buffer\":null,\"fourcc\":null,\"modifier\":null,\"qcom_compressed\":null");
    }
    puts("}");
    if (fb)
        drmModeFreeFB2(fb);
    return true;
}

int main(void)
{
    if (geteuid() == 0 || access("/sys/class/drm/card1-DSI-1/status", R_OK)) {
        fputs("Requires an unprivileged user and the Odin panel connector.\n", stderr);
        return 2;
    }
    int fd = open("/dev/dri/card1", O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0) {
        perror("open DRM");
        return 1;
    }
    if (drmIsMaster(fd) || drmSetClientCap(fd, DRM_CLIENT_CAP_ATOMIC, 1)) {
        fputs("Requires a running DRM session and atomic properties.\n", stderr);
        close(fd);
        return 1;
    }
    drmModePlaneResPtr list = drmModeGetPlaneResources(fd);
    if (!list) {
        close(fd);
        return 1;
    }
    uint32_t internal = panel_crtc(fd);
    bool ok = true;
    for (uint32_t i = 0; i < list->count_planes; i++)
        ok &= snapshot(fd, list->planes[i], internal);
    if (panel_crtc(fd) != internal)
        ok = false;
    drmModeFreePlaneResources(list);
    close(fd);
    return ok ? 0 : 1;
}

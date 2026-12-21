/* Read-only snapshot for the Odin 3's internal panel. No buffer mappings,
 * pixel reads, modesets, input devices or writes to global configuration.
 * Client capability negotiation affects only this newly opened fd.
 */
#define _GNU_SOURCE
#include <drm_fourcc.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <limits.h>
#include <sys/stat.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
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
static uint32_t panel_crtc(int fd, uint32_t *connector)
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
        if (connector)
            *connector = id;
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

static bool snapshot(int fd, uint32_t id, uint32_t internal, uint64_t sample_ts_ns, bool multi_sample)
{
    struct plane p, after;
    if (!read_plane(fd, id, &p))
        return false;
    if (!p.crtc || !p.fb)
        return true;

    drmModeFB2Ptr fb = drmModeGetFB2(fd, p.fb);
    /* Non-master clients without privileges receive no GEM handles.
     * This is a bounded read-only process; close(fd) releases any handles. */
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
    uint64_t t_ns = (uint64_t)ts.tv_sec * UINT64_C(1000000000) + (uint64_t)ts.tv_nsec;
    const char *type = p.type == DRM_PLANE_TYPE_PRIMARY ? "primary" :
        p.type == DRM_PLANE_TYPE_OVERLAY ? "overlay" :
        p.type == DRM_PLANE_TYPE_CURSOR ? "cursor" : "unknown";
    if (multi_sample) {
        printf("{\"t_ns\":%" PRIu64 ",\"sample_ts_ns\":%" PRIu64 ",\"plane\":%u,\"type\":\"%s\","
               "\"crtc\":%u,\"fb\":%u,\"fb_id\":%u,\"stable\":%s,\"rotation_mask\":%" PRIu64 ","
               "\"source_xywh\":[%.4f,%.4f,%.4f,%.4f],\"destination\":[%u,%u],",
               t_ns, sample_ts_ns, id, type, p.crtc, p.fb, p.fb, stable ? "true" : "false", p.rotation,
               p.x / 65536., p.y / 65536., p.w / 65536., p.h / 65536., p.width, p.height);
    } else {
        printf("{\"t_ns\":%" PRIu64 ",\"plane\":%u,\"type\":\"%s\","
               "\"crtc\":%u,\"fb\":%u,\"stable\":%s,\"rotation_mask\":%" PRIu64 ","
               "\"source_xywh\":[%.4f,%.4f,%.4f,%.4f],\"destination\":[%u,%u],",
               t_ns, id, type, p.crtc, p.fb, stable ? "true" : "false", p.rotation,
               p.x / 65536., p.y / 65536., p.w / 65536., p.h / 65536., p.width, p.height);
    }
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

/* Some build hosts ship libdrm headers older than the plane colour API.
 * These are the stable Linux UAPI ids. Only negotiate on the private
 * read-only descriptor. Never attach a blob or select a pipeline. */
#ifndef DRM_CLIENT_CAP_PLANE_COLOR_PIPELINE
#define DRM_CLIENT_CAP_PLANE_COLOR_PIPELINE 7
#endif
#ifndef DRM_MODE_OBJECT_COLOROP
#define DRM_MODE_OBJECT_COLOROP 0xfafafafa
#endif

static void name_json(const char *s)
{
    putchar('"');
    for (size_t i = 0; i < DRM_PROP_NAME_LEN && s[i]; ++i) {
        unsigned char c = s[i];
        if (c < 32 || c > 126 || c == '\\' || c == '"')
            printf("\\u%04x", (unsigned)c);
        else
            putchar(c);
    }
    putchar('"');
}

/* A colour pipeline is an enum on a plane. Each nonzero enum value is
 * the id of a chain of colour operations. NEXT is immutable. No EDID,
 * LUT data, actual colour settings or framebuffer ids are emitted here. */
struct links {
    uint32_t heads[32], length, next;
    bool got_next;
};

static bool describe(int fd, uint32_t id, uint32_t kind, struct links *links)
{
    drmModeObjectPropertiesPtr props = drmModeObjectGetProperties(fd, id, kind);
    if (!props) {
        fputs("null", stdout);
        return false;
    }
    bool ok = true;
    putchar('[');
    for (uint32_t i = 0; i < props->count_props; ++i) {
        drmModePropertyPtr p = drmModeGetProperty(fd, props->props[i]);
        if (i)
            putchar(',');
        if (!p) {
            fputs("null", stdout);
            ok = false;
            continue;
        }
        fputs("{\"name\":", stdout);
        name_json(p->name);
        printf(",\"flags\":%u", p->flags);
        bool pipeline = kind == DRM_MODE_OBJECT_PLANE && !strcmp(p->name, "COLOR_PIPELINE");
        bool op = kind == DRM_MODE_OBJECT_COLOROP;
        if (p->flags & DRM_MODE_PROP_IMMUTABLE) {
            uint64_t v = props->prop_values[i];
            if (op && !strcmp(p->name, "NEXT") && v <= UINT32_MAX) {
                links->next = (uint32_t)v;
                links->got_next = true;
            }
            if ((op && (!strcmp(p->name, "TYPE") || !strcmp(p->name, "SIZE"))) ||
                    (kind == DRM_MODE_OBJECT_PLANE && !strcmp(p->name, "type")) ||
                    (kind == DRM_MODE_OBJECT_CRTC && strstr(p->name, "LUT_SIZE")))
                printf(",\"constant\":%" PRIu64, v);
        }
        if ((p->flags & DRM_MODE_PROP_RANGE) && p->count_values == 2)
            printf(",\"bounds\":[%" PRIu64 ",%" PRIu64 "]", p->values[0], p->values[1]);
        if ((p->flags & DRM_MODE_PROP_ENUM) || (p->flags & DRM_MODE_PROP_BITMASK)) {
            fputs(",\"options\":[", stdout);
            for (int j = 0; j < p->count_enums; ++j) {
                uint64_t v = p->enums[j].value;
                if (j)
                    putchar(',');
                printf("[%" PRIu64 ",", v);
                name_json(p->enums[j].name);
                putchar(']');
                if (pipeline && v) {
                    if (v > UINT32_MAX || links->length == sizeof(links->heads) / sizeof(links->heads[0]))
                        ok = false;
                    else
                        links->heads[links->length++] = (uint32_t)v;
                }
            }
            putchar(']');
        }
        putchar('}');
        drmModeFreeProperty(p);
    }
    putchar(']');
    drmModeFreeObjectProperties(props);
    return ok;
}

static bool pipeline_json(int fd, uint32_t id)
{
    uint32_t seen[64], count = 0;
    bool ok = true;
    putchar('[');
    while (id && ok) {
        for (uint32_t i = 0; i < count; ++i)
            if (seen[i] == id)
                ok = false;
        if (!ok || count == sizeof(seen) / sizeof(seen[0])) {
            ok = false;
            break;
        }
        if (count)
            putchar(',');
        seen[count++] = id;
        struct links op = {0};
        printf("{\"id\":%u,\"props\":", id);
        ok = describe(fd, id, DRM_MODE_OBJECT_COLOROP, &op) && op.got_next;
        printf(",\"next\":%u}", op.next);
        id = op.next;
    }
    putchar(']');
    return ok;
}

static bool color_caps(int fd, drmModePlaneResPtr list, uint32_t internal, uint32_t connector)
{
    if (!internal || !connector)
        return false;
    drmModeResPtr res = drmModeGetResources(fd);
    if (!res)
        return false;
    uint32_t mask = 0;
    for (int i = 0; i < res->count_crtcs && i < 32; ++i)
        if (res->crtcs[i] == internal)
            mask = UINT32_C(1) << i;
    drmModeFreeResources(res);
    if (!mask)
        return false;
    bool api = !drmSetClientCap(fd, DRM_CLIENT_CAP_PLANE_COLOR_PIPELINE, 1);
    printf("{\"panel_crtc\":%u,\"connector\":%u,\"plane_color_api\":%s,\"connector_props\":",
           internal, connector, api ? "true" : "false");
    bool ok = describe(fd, connector, DRM_MODE_OBJECT_CONNECTOR, NULL);
    fputs(",\"crtc_props\":", stdout);
    ok &= describe(fd, internal, DRM_MODE_OBJECT_CRTC, NULL);
    fputs(",\"planes\":[", stdout);
    bool first = true;
    for (uint32_t i = 0; i < list->count_planes; ++i) {
        drmModePlanePtr plane = drmModeGetPlane(fd, list->planes[i]);
        if (!plane) {
            ok = false;
            continue;
        }
        if (!(plane->possible_crtcs & mask)) {
            drmModeFreePlane(plane);
            continue;
        }
        if (!first)
            putchar(',');
        first = false;
        struct links pipelines = {0};
        printf("{\"id\":%u,\"formats\":[", plane->plane_id);
        for (uint32_t j = 0; j < plane->count_formats; ++j)
            printf("%s%u", j ? "," : "", plane->formats[j]);
        fputs("],\"props\":", stdout);
        ok &= describe(fd, plane->plane_id, DRM_MODE_OBJECT_PLANE, &pipelines);
        drmModeFreePlane(plane);
        fputs(",\"pipelines\":[", stdout);
        for (uint32_t j = 0; j < pipelines.length; ++j) {
            if (j)
                putchar(',');
            ok &= pipeline_json(fd, pipelines.heads[j]);
        }
        fputs("]}", stdout);
    }
    ok &= !first && panel_crtc(fd, NULL) == internal;
    printf("],\"complete\":%s}\n", ok ? "true" : "false");
    return ok;
}

/* Use the programmed timing, not the rounded vrefresh field. The physical
 * screen under test supports progressive scan. Do not reinterpret an
 * interlaced, doublescan or multiplied mode as a progressive one. */
static uint32_t refresh_mhz(const drmModeModeInfo *mode)
{
    if (!mode->clock || mode->hdisplay != 1080 || mode->vdisplay != 1920 ||
        mode->htotal < mode->hdisplay || mode->vtotal < mode->vdisplay ||
        (mode->flags & (DRM_MODE_FLAG_INTERLACE | DRM_MODE_FLAG_DBLSCAN)) ||
        mode->vscan > 1)
        return 0;
    uint64_t rate = ((uint64_t)mode->clock * 1000000 / mode->htotal
                     + mode->vtotal / 2) / mode->vtotal;
    return rate <= UINT32_MAX ? (uint32_t)rate : 0;
}

static void emit_mode(const drmModeModeInfo *m)
{
    printf("{\"width\":%u,\"height\":%u,\"refresh_mhz\":%" PRIu32
           ",\"clock_khz\":%" PRIu32 ",\"htotal\":%u,\"vtotal\":%u}",
           (unsigned)m->hdisplay, (unsigned)m->vdisplay, refresh_mhz(m),
           m->clock, (unsigned)m->htotal, (unsigned)m->vtotal);
}

static bool panel_modes(int fd, uint32_t internal, uint32_t connector)
{
    if (!internal || !connector)
        return false;
    drmModeConnectorPtr c = drmModeGetConnectorCurrent(fd, connector);
    drmModeCrtcPtr crtc = drmModeGetCrtc(fd, internal);
    bool ok = c && c->connection == DRM_MODE_CONNECTED && crtc && crtc->mode_valid
        && refresh_mhz(&crtc->mode) && c->count_modes > 0 && c->count_modes <= 128
        && panel_crtc(fd, NULL) == internal;
    if (ok) {
        printf("{\"active\":");
        emit_mode(&crtc->mode);
        printf(",\"advertised\":[");
        bool first = true;
        for (int i = 0; i < c->count_modes; i++) {
            if (!refresh_mhz(&c->modes[i]))
                continue;
            if (!first)
                putchar(',');
            first = false;
            emit_mode(&c->modes[i]);
        }
        puts("]}");
        ok = !first;
    }
    if (crtc)
        drmModeFreeCrtc(crtc);
    if (c)
        drmModeFreeConnector(c);
    return ok;
}

static bool parse_u32_range(const char *s, uint32_t min_v, uint32_t max_v, uint32_t *out)
{
    if (!s || !*s || s[0] == '-')
        return false;
    char *end = NULL;
    errno = 0;
    unsigned long v = strtoul(s, &end, 10);
    if (errno || !end || *end != '\0' || v < min_v || v > max_v)
        return false;
    *out = (uint32_t)v;
    return true;
}

/* Query sequence zero: return the current vblank, do not schedule a flip.
 * Bracket the plane enumeration with two such queries to reject torn samples.
 * A KMS sample is NOT a page-flip completion or proof of buffer ownership. */
static bool vblank_now(int fd, unsigned pipe, uint32_t *seq, uint64_t *ns)
{
    drmVBlank v = {0};
    if (pipe > (DRM_VBLANK_HIGH_CRTC_MASK >> DRM_VBLANK_HIGH_CRTC_SHIFT))
        return false;
    v.request.type = (drmVBlankSeqType)(DRM_VBLANK_RELATIVE |
            (pipe << DRM_VBLANK_HIGH_CRTC_SHIFT));
    if (drmWaitVBlank(fd, &v) || v.reply.tval_sec < 0 ||
            v.reply.tval_usec < 0 || v.reply.tval_usec >= 1000000)
        return false;
    *seq = v.reply.sequence;
    *ns = (uint64_t)v.reply.tval_sec * UINT64_C(1000000000)
            + (uint64_t)v.reply.tval_usec * 1000;
    return *ns != 0;
}

static uint64_t mono_ns(void)
{
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t))
        return 0;
    return (uint64_t)t.tv_sec * UINT64_C(1000000000) + (uint64_t)t.tv_nsec;
}

static bool trace_planes(int fd, uint32_t samples, uint32_t interval)
{
    struct stat got, want;
    uint64_t cap = 0;
    /* Never open a primary node here: first-open can implicitly become master
     * even with O_RDONLY. ATOMIC negotiates read visibility of atomic properties
     * and universal planes on this private FD; no commit is made. Use only
     * a supplied dedicated non-master measurement FD, or
     * the X server's normally negotiated DRI3 FD. Render-only nodes fail. */
    if (fstat(fd, &got) || stat("/dev/dri/card1", &want) || !S_ISCHR(got.st_mode)
            || got.st_rdev != want.st_rdev || drmIsMaster(fd)
            || drmGetCap(fd, DRM_CAP_TIMESTAMP_MONOTONIC, &cap) || cap != 1
            || drmSetClientCap(fd, DRM_CLIENT_CAP_ATOMIC, 1)) {
        fputs("Need a dedicated non-master KMS-capable card1 FD and monotonic vblank clock; no device opened\n", stderr);
        return false;
    }
    const uint32_t internal = panel_crtc(fd, NULL);
    drmModeCrtcPtr c = internal ? drmModeGetCrtc(fd, internal) : NULL;
    bool panel_ok = c && c->mode_valid && refresh_mhz(&c->mode);
    if (c) drmModeFreeCrtc(c);
    if (!panel_ok) return false;
    drmModeResPtr res = drmModeGetResources(fd);
    if (!res) return false;
    int pipe = 0;
    while (pipe < res->count_crtcs && res->crtcs[pipe] != internal) ++pipe;
    bool found = pipe < res->count_crtcs;
    drmModeFreeResources(res);
    if (!found) return false;
    drmModePlaneResPtr list = drmModeGetPlaneResources(fd);
    if (!list) return false;
    bool ok = false;
    if (!list->count_planes || list->count_planes > 256) goto done;
    bool primary[256];
    for (uint32_t i = 0; i < list->count_planes; ++i) {
        struct plane p;
        if (!read_plane(fd, list->planes[i], &p) || p.type == UINT64_MAX) goto done;
        primary[i] = p.type == DRM_PLANE_TYPE_PRIMARY;
    }
    uint64_t deadline = mono_ns();
    for (uint32_t n = 0; n < samples; ++n) {
        bool stable = false;
        for (unsigned attempt = 0; attempt < 3 && !stable; ++attempt) {
            uint32_t seq, next_seq, count = 0, id = 0, fb = 0;
            uint64_t at, next_at, begin = mono_ns();
            if (!begin || !vblank_now(fd, (unsigned)pipe, &seq, &at)) goto done;
            for (uint32_t i = 0; i < list->count_planes; ++i) {
                drmModePlanePtr p = drmModeGetPlane(fd, list->planes[i]);
                if (!p) goto done;
                if (p->crtc_id == internal) {
                    if (!p->fb_id) { drmModeFreePlane(p); goto done; }
                    ++count;
                    if (primary[i]) {
                        if (id) { drmModeFreePlane(p); goto done; }
                        id = p->plane_id; fb = p->fb_id;
                    }
                }
                drmModeFreePlane(p);
            }
            if (!vblank_now(fd, (unsigned)pipe, &next_seq, &next_at)) goto done;
            uint64_t end = mono_ns();
            if (seq != next_seq || at != next_at || at > begin) continue;
            if (!end || end < begin || begin - at > 50000000) goto done;
            printf("{\"source\":\"odin3-planes\",\"vblank_source\":\"drm_wait_vblank\","
                   "\"clock\":\"CLOCK_MONOTONIC\",\"output\":\"DSI-1\",\"crtc\":%u,"
                   "\"plane_count\":%u,\"primary_plane_id\":%u,\"primary_fb_id\":%u,"
                   "\"seq\":%u,\"vblank_ns\":%" PRIu64 ",\"begin_ns\":%" PRIu64
                   ",\"end_ns\":%" PRIu64 "}\n", internal, count, id, fb, seq, at, begin, end);
            if (fflush(stdout)) goto done;
            stable = true;
        }
        if (!stable) goto done;
        deadline += (uint64_t)interval * UINT64_C(1000000);
        struct timespec next = { .tv_sec = (time_t)(deadline / 1000000000),
                                 .tv_nsec = (long)(deadline % 1000000000) };
        if (n + 1 < samples) {
            int err;
            do { err = clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &next, NULL); }
            while (err == EINTR);
            if (err) goto done;
        }
    }
    ok = panel_crtc(fd, NULL) == internal;
done:
    drmModeFreePlaneResources(list);
    return ok;
}

static int trace_main(int argc, char **argv)
{
    uint32_t count = 120, interval = 4, fdno = 0;
    bool got_fd = false, got_samples = false, got_interval = false;
    for (int i = 2; i < argc; ++i) {
        if (i + 1 >= argc) return 2;
        if (!strcmp(argv[i], "--samples") && !got_samples) {
            if (!parse_u32_range(argv[++i], 3, 120, &count)) return 2;
            got_samples = true;
        } else if (!strcmp(argv[i], "--interval-ms") && !got_interval) {
            if (!parse_u32_range(argv[++i], 1, 7, &interval)) return 2;
            got_interval = true;
        } else if (!strcmp(argv[i], "--drm-fd") && !got_fd) {
            if (!parse_u32_range(argv[++i], 3, INT_MAX, &fdno)) return 2;
            got_fd = true;
        } else return 2;
    }
    if (geteuid() == 0) return 2;
    if (!got_fd) {
        /* Ask the already-running, authorized local X server for its DRI3 FD,
         * not /dev/dri/card1. Exec our sibling, not an entry from PATH. */
        char path[PATH_MAX], n[16], ms[16];
        ssize_t len = readlink("/proc/self/exe", path, sizeof(path) - 1);
        if (len <= 0 || (size_t)len >= sizeof(path) - 1) return 1;
        path[len] = 0;
        char *name = strrchr(path, '/');
        if (!name || (size_t)(name + 1 - path) + sizeof("odin3-xwayland-present") > sizeof(path)) return 1;
        strcpy(name + 1, "odin3-xwayland-present");
        snprintf(n, sizeof(n), "%u", count); snprintf(ms, sizeof(ms), "%u", interval);
        execl(path, path, "--kms-sampler", n, ms, (char *)NULL);
        perror("exec DRI3 fd provider");
        return 1;
    }
    return trace_planes((int)fdno, count, interval) ? 0 : 1;
}

int main(int argc, char **argv)
{
    if (argc > 1 && !strcmp(argv[1], "--flip-trace")) return trace_main(argc, argv);
    bool caps = false;
    bool modes = false;
    bool multi_sample = false;
    uint32_t samples = 1;
    uint32_t interval_ms = 16;

    if (argc == 2 && !strcmp(argv[1], "--color-caps")) {
        caps = true;
    } else if (argc == 2 && !strcmp(argv[1], "--panel-modes")) {
        modes = true;
    } else if (argc > 1) {
        bool saw_samples = false;
        bool saw_interval = false;
        for (int i = 1; i < argc; ++i) {
            if (!strcmp(argv[i], "--samples") && i + 1 < argc && !saw_samples) {
                if (!parse_u32_range(argv[++i], 1, 120, &samples)) {
                    fputs("invalid --samples (expected 1..120)\n", stderr);
                    return 2;
                }
                saw_samples = true;
                multi_sample = true;
            } else if (!strcmp(argv[i], "--interval-ms") && i + 1 < argc && !saw_interval) {
                if (!parse_u32_range(argv[++i], 1, 1000, &interval_ms)) {
                    fputs("invalid --interval-ms (expected 1..1000)\n", stderr);
                    return 2;
                }
                saw_interval = true;
                multi_sample = true;
            } else {
                fputs("usage: odin3-planes [--color-caps|--panel-modes|--samples N [--interval-ms M]]\n", stderr);
                return 2;
            }
        }
        if (!saw_samples) {
            fputs("usage: odin3-planes [--color-caps|--panel-modes|--samples N [--interval-ms M]]\n", stderr);
            return 2;
        }
    }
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
    uint32_t connector = 0;
    uint32_t internal = panel_crtc(fd, &connector);
    if (caps || modes) {
        bool ok = caps ? color_caps(fd, list, internal, connector) : panel_modes(fd, internal, connector);
        drmModeFreePlaneResources(list);
        close(fd);
        return ok ? 0 : 1;
    }
    bool ok = true;
    struct timespec next_ts;
    if (clock_gettime(CLOCK_MONOTONIC, &next_ts)) {
        drmModeFreePlaneResources(list);
        close(fd);
        return 1;
    }
    for (uint32_t s = 0; s < samples; ++s) {
        struct timespec sample_ts;
        if (clock_gettime(CLOCK_MONOTONIC, &sample_ts)) {
            ok = false;
            break;
        }
        uint64_t sample_ts_ns =
            (uint64_t)sample_ts.tv_sec * UINT64_C(1000000000) + (uint64_t)sample_ts.tv_nsec;
        for (uint32_t i = 0; i < list->count_planes; i++)
            ok &= snapshot(fd, list->planes[i], internal, sample_ts_ns, multi_sample);
        if (s + 1 < samples) {
            uint64_t add_ns = (uint64_t)interval_ms * UINT64_C(1000000);
            uint64_t next_ns =
                (uint64_t)next_ts.tv_sec * UINT64_C(1000000000) + (uint64_t)next_ts.tv_nsec + add_ns;
            next_ts.tv_sec = (time_t)(next_ns / UINT64_C(1000000000));
            next_ts.tv_nsec = (long)(next_ns % UINT64_C(1000000000));
            while (clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &next_ts, NULL) == EINTR) {
            }
        }
    }
    if (panel_crtc(fd, NULL) != internal)
        ok = false;
    drmModeFreePlaneResources(list);
    close(fd);
    return ok ? 0 : 1;
}

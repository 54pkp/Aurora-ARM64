/*
 * Snapshot the Wayland color manager and the current output descriptions.
 * No surface, buffer, input, ICC reads, DRM node or compositor control socket.
 * This reports expectations for encoding, never HDR activation or scan-out.
 */
#define _POSIX_C_SOURCE 200809L
#include <inttypes.h>
#include <signal.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <wayland-client.h>
#include "color-management-client.h"

enum { MAX_OUTPUTS = 32, MAX_ENUMS = 64 };

struct enums {
    uint32_t values[MAX_ENUMS];
    size_t count;
};

struct number {
    uint32_t value;
    bool set;
};

struct coordinates {
    int32_t xy[8];
    bool set;
};

struct output {
    struct wl_output *wl;
    struct wp_color_management_output_v1 *color;
    struct wp_image_description_v1 *description;
    uint32_t global, version;
    char name[256];
    bool done, icc;
    enum { UNAVAILABLE, PENDING, READING, READY, FAILED } state;
    struct number failure_cause, tf_named, tf_power, primaries_named;
    struct coordinates primaries, target_primaries;
    struct number min_lum, max_lum, reference_lum;
    struct number target_min_lum, target_max_lum, target_max_cll, target_max_fall;
};

static struct wp_color_manager_v1 *manager;
static uint32_t manager_global, manager_version, bound_version;
static struct enums intents, features, transfer_functions, primaries;
static struct output outputs[MAX_OUTPUTS];
static size_t num_outputs, pending;
static bool listed, manager_done;

static _Noreturn void fail(const char *reason)
{
    fprintf(stderr, "odin3-hdr-probe: %s\n", reason);
    exit(1);
}

static void timeout(int sig)
{
    (void)sig;
    _exit(124);
}

static void discard_log(const char *format, va_list args)
{
    /* libwayland errors can quote compositor messages and socket paths. */
    (void)format; (void)args;
}

static void add_enum(struct enums *list, uint32_t value)
{
    if (manager_done || list->count == MAX_ENUMS)
        fail("unexpected manager event");
    for (size_t i = 0; i < list->count; ++i) {
        if (list->values[i] == value)
            fail("duplicate manager capability");
    }
    list->values[list->count++] = value;
}

#define CAPABILITY(callback, list) \
    static void callback(void *data, struct wp_color_manager_v1 *cm, uint32_t value) \
    { \
        (void)data; (void)cm; \
        add_enum(&list, value); \
    }

CAPABILITY(supported_intent, intents)
CAPABILITY(supported_feature, features)
CAPABILITY(supported_tf, transfer_functions)
CAPABILITY(supported_primaries, primaries)

static void capabilities_done(void *data, struct wp_color_manager_v1 *cm)
{
    (void)data; (void)cm;
    if (manager_done)
        fail("duplicate manager done");
    manager_done = true;
}

static const struct wp_color_manager_v1_listener manager_listener = {
    .supported_intent = supported_intent,
    .supported_feature = supported_feature,
    .supported_tf_named = supported_tf,
    .supported_primaries_named = supported_primaries,
    .done = capabilities_done,
};

/* Only wl_output.name is useful for correlation. Do not log make/model. */
static void geometry(void *data, struct wl_output *wl, int32_t x, int32_t y,
                     int32_t w, int32_t h, int32_t subpixel, const char *make,
                     const char *model, int32_t transform)
{
    (void)data; (void)wl; (void)x; (void)y; (void)w; (void)h;
    (void)subpixel; (void)make; (void)model; (void)transform;
}

static void mode(void *data, struct wl_output *wl, uint32_t flags,
                 int32_t w, int32_t h, int32_t refresh)
{
    (void)data; (void)wl; (void)flags; (void)w; (void)h; (void)refresh;
}

static void output_done(void *data, struct wl_output *wl)
{
    (void)wl;
    struct output *o = data;
    if (o->done)
        fail("output changed during snapshot");
    o->done = true;
}

static void scale(void *data, struct wl_output *wl, int32_t factor)
{
    (void)data; (void)wl; (void)factor;
}

static void output_name(void *data, struct wl_output *wl, const char *name)
{
    (void)wl;
    struct output *o = data;
    if (o->name[0] || !name[0] || strlen(name) >= sizeof(o->name))
        fail("invalid output name");
    for (size_t i = 0; i < num_outputs; ++i) {
        if (!strcmp(outputs[i].name, name))
            fail("duplicate output name");
    }
    strcpy(o->name, name);
}

static void description(void *data, struct wl_output *wl, const char *text)
{
    (void)data; (void)wl; (void)text;
}

static const struct wl_output_listener output_listener = {
    .geometry = geometry, .mode = mode, .done = output_done, .scale = scale,
    .name = output_name, .description = description,
};

static void global(void *data, struct wl_registry *registry, uint32_t id,
                   const char *interface, uint32_t version)
{
    (void)data;
    if (!strcmp(interface, wp_color_manager_v1_interface.name)) {
        if (listed || manager || !version)
            fail("ambiguous color manager");
        manager_global = id;
        manager_version = version;
        bound_version = 1;
#ifdef WP_IMAGE_DESCRIPTION_V1_READY2_SINCE_VERSION
        if (version >= 2)
            bound_version = 2;
#endif
        manager = wl_registry_bind(registry, id, &wp_color_manager_v1_interface,
                                   bound_version);
        if (!manager || wp_color_manager_v1_add_listener(manager, &manager_listener, NULL))
            fail("cannot bind color manager");
    } else if (!strcmp(interface, wl_output_interface.name)) {
        if (listed || num_outputs == MAX_OUTPUTS || !version)
            fail("unexpected output");
        struct output *o = &outputs[num_outputs++];
        o->global = id;
        o->version = version < 4 ? version : 4;
        o->wl = wl_registry_bind(registry, id, &wl_output_interface, o->version);
        if (!o->wl || wl_output_add_listener(o->wl, &output_listener, o))
            fail("cannot bind output");
    }
}

static void removed(void *data, struct wl_registry *registry, uint32_t id)
{
    (void)data; (void)registry;
    if (manager && manager_global == id)
        fail("color manager disappeared");
    for (size_t i = 0; i < num_outputs; ++i) {
        if (outputs[i].global == id)
            fail("output disappeared");
    }
}

static const struct wl_registry_listener registry_listener = {
    .global = global, .global_remove = removed,
};

static void changed(void *data, struct wp_color_management_output_v1 *color)
{
    (void)data; (void)color;
    fail("output image description changed");
}

static const struct wp_color_management_output_v1_listener color_listener = {
    .image_description_changed = changed,
};

static void set_number(struct number *n, uint32_t value)
{
    if (n->set)
        fail("duplicate image description field");
    *n = (struct number){value, true};
}

typedef struct wp_image_description_info_v1 info_t;

#define NUMBER(callback, field) \
    static void callback(void *data, info_t *info, uint32_t value) \
    { \
        (void)info; \
        struct output *o = data; \
        set_number(&o->field, value); \
    }

NUMBER(info_tf, tf_named)
NUMBER(info_power, tf_power)
NUMBER(info_primaries_named, primaries_named)
NUMBER(info_cll, target_max_cll)
NUMBER(info_fall, target_max_fall)

#define COORDINATES(callback, field) \
    static void callback(void *data, info_t *info, int32_t rx, int32_t ry, \
                         int32_t gx, int32_t gy, int32_t bx, int32_t by, \
                         int32_t wx, int32_t wy) \
    { \
        (void)info; \
        struct output *o = data; \
        if (o->field.set) \
            fail("duplicate color coordinates"); \
        o->field = (struct coordinates){{rx, ry, gx, gy, bx, by, wx, wy}, true}; \
    }

COORDINATES(info_primaries, primaries)
COORDINATES(info_target, target_primaries)

static void luminances(void *data, info_t *info, uint32_t min_lum,
                       uint32_t max_lum, uint32_t reference_lum)
{
    (void)info;
    struct output *o = data;
    set_number(&o->min_lum, min_lum);
    set_number(&o->max_lum, max_lum);
    set_number(&o->reference_lum, reference_lum);
}

static void target_luminance(void *data, info_t *info, uint32_t min_lum,
                             uint32_t max_lum)
{
    (void)info;
    struct output *o = data;
    set_number(&o->target_min_lum, min_lum);
    set_number(&o->target_max_lum, max_lum);
}

static void icc_file(void *data, info_t *info, int32_t fd, uint32_t size)
{
    (void)info; (void)size;
    close(fd);
    struct output *o = data;
    if (o->icc)
        fail("duplicate ICC file");
    o->icc = true;
}

static void info_done(void *data, info_t *info)
{
    struct output *o = data;
    if (o->state != READING)
        fail("unexpected information completion");
    if (!o->icc && (!o->primaries.set || (!o->tf_named.set && !o->tf_power.set)
                    || !o->min_lum.set || !o->target_primaries.set || !o->target_min_lum.set))
        fail("incomplete parametric description");
    o->state = READY;
    --pending;
    /* done is a server-side destructor. Release the local proxy too. */
    wp_image_description_info_v1_destroy(info);
}

static const struct wp_image_description_info_v1_listener info_listener = {
    .done = info_done, .icc_file = icc_file,
    .primaries = info_primaries, .primaries_named = info_primaries_named,
    .tf_power = info_power, .tf_named = info_tf, .luminances = luminances,
    .target_primaries = info_target, .target_luminance = target_luminance,
    .target_max_cll = info_cll, .target_max_fall = info_fall,
};

static void failed(void *data, struct wp_image_description_v1 *desc,
                   uint32_t cause, const char *message)
{
    (void)desc; (void)message;
    struct output *o = data;
    if (o->state != PENDING)
        fail("unexpected description failure");
    set_number(&o->failure_cause, cause);
    o->state = FAILED;
    --pending;
}

static void ready(void *data, struct wp_image_description_v1 *desc, uint32_t identity)
{
    (void)identity;
    struct output *o = data;
    if (o->state != PENDING)
        fail("unexpected description readiness");
    o->state = READING;
    info_t *info = wp_image_description_v1_get_information(desc);
    if (!info || wp_image_description_info_v1_add_listener(info, &info_listener, o))
        fail("cannot request description information");
}

#ifdef WP_IMAGE_DESCRIPTION_V1_READY2_SINCE_VERSION
static void ready2(void *data, struct wp_image_description_v1 *desc,
                   uint32_t identity_hi, uint32_t identity_lo)
{
    (void)identity_hi;
    ready(data, desc, identity_lo);
}
#endif

static const struct wp_image_description_v1_listener description_listener = {
    .failed = failed, .ready = ready,
#ifdef WP_IMAGE_DESCRIPTION_V1_READY2_SINCE_VERSION
    .ready2 = ready2,
#endif
};

static void snapshot(struct wl_display *display)
{
    struct wl_registry *registry = wl_display_get_registry(display);
    if (!registry || wl_registry_add_listener(registry, &registry_listener, NULL)
        || wl_display_roundtrip(display) < 0)
        fail("registry discovery failed");
    listed = true;

    /* The initial sync preceded the bind requests queued by global(). */
    if (wl_display_roundtrip(display) < 0 || (manager && !manager_done))
        fail("incomplete capabilities");
    for (size_t i = 0; i < num_outputs; ++i) {
        struct output *o = &outputs[i];
        if ((o->version >= 2 && !o->done) || (o->version >= 4 && !o->name[0]))
            fail("incomplete output");
        if (!manager)
            continue;
        o->color = wp_color_manager_v1_get_output(manager, o->wl);
        if (!o->color ||
            wp_color_management_output_v1_add_listener(o->color, &color_listener, o))
            fail("cannot query output color");
        o->description = wp_color_management_output_v1_get_image_description(o->color);
        if (!o->description || wp_image_description_v1_add_listener(
                o->description, &description_listener, o))
            fail("cannot request image description");
        o->state = PENDING;
        ++pending;
    }
    /* Block for the actual terminal events, including asynchronous ICC data. */
    while (pending) {
        if (wl_display_dispatch(display) < 0)
            fail("cannot receive output descriptions");
    }
    if (wl_display_roundtrip(display) < 0)
        fail("final sync failed");
    for (size_t i = 0; i < num_outputs; ++i) {
        struct output *o = &outputs[i];
        if (o->description)
            wp_image_description_v1_destroy(o->description);
        if (o->color)
            wp_color_management_output_v1_destroy(o->color);
        wl_output_destroy(o->wl);
    }
    if (manager)
        wp_color_manager_v1_destroy(manager);
    wl_registry_destroy(registry);
}

static void print_name(const char *name)
{
    if (!name[0]) {
        fputs("null", stdout);
        return;
    }
    putchar('"');
    for (const unsigned char *p = (const unsigned char *)name; *p; ++p) {
        if (*p < 0x20 || *p == '"' || *p == '\\')
            printf("\\u%04x", (unsigned)*p);
        else
            putchar(*p);
    }
    putchar('"');
}

static void print_enums(const char *key, const struct enums *list)
{
    printf(",\"%s\":[", key);
    for (size_t i = 0; i < list->count; ++i)
        printf("%s%" PRIu32, i ? "," : "", list->values[i]);
    putchar(']');
}

static void print_coordinates(const char *key, const struct coordinates *c)
{
    printf(",\"%s\":", key);
    if (!c->set) {
        fputs("null", stdout);
        return;
    }
    putchar('[');
    for (size_t i = 0; i < 8; ++i)
        printf("%s%" PRId32, i ? "," : "", c->xy[i]);
    putchar(']');
}

static void print_number(const char *key, struct number n)
{
    printf(",\"%s\":", key);
    if (n.set)
        printf("%" PRIu32, n.value);
    else
        fputs("null", stdout);
}

static void print_snapshot(void)
{
    printf("{\"schema\":\"odin3-hdr-probe-v1\",\"complete\":true,"
           "\"manager_version\":%" PRIu32 ",\"bound_version\":%" PRIu32,
           manager_version, bound_version);
    print_enums("features", &features);
    print_enums("intents", &intents);
    print_enums("transfer_functions", &transfer_functions);
    print_enums("primaries", &primaries);
    fputs(",\"outputs\":[", stdout);
    for (size_t i = 0; i < num_outputs; ++i) {
        const struct output *o = &outputs[i];
        const char *state = o->state == READY ? "ready" :
                            o->state == FAILED ? "failed" : "unavailable";
        printf("%s{\"name\":", i ? "," : "");
        print_name(o->name);
        printf(",\"status\":\"%s\",\"icc\":%s", state, o->icc ? "true" : "false");
        print_number("failure_cause", o->failure_cause);
        print_number("tf_named", o->tf_named);
        print_number("tf_power_x10000", o->tf_power);
        print_number("primaries_named", o->primaries_named);
        print_coordinates("primaries_xy", &o->primaries);
        print_number("min_lum_x10000", o->min_lum);
        print_number("max_lum", o->max_lum);
        print_number("reference_lum", o->reference_lum);
        print_coordinates("target_primaries_xy", &o->target_primaries);
        print_number("target_min_lum_x10000", o->target_min_lum);
        print_number("target_max_lum", o->target_max_lum);
        print_number("target_max_cll", o->target_max_cll);
        print_number("target_max_fall", o->target_max_fall);
        putchar('}');
    }
    puts("]}");
    if (fflush(stdout) || ferror(stdout))
        fail("cannot write snapshot");
}

int main(int argc, char **argv)
{
    (void)argv;
    if (unsetenv("WAYLAND_DEBUG"))
        fail("cannot disable protocol trace");
    const char *name = getenv("WAYLAND_DISPLAY");
    if (argc != 1 || !name || !name[0] || getenv("WAYLAND_SOCKET")) {
        fputs("usage: set WAYLAND_DISPLAY explicitly, unset WAYLAND_SOCKET, "
              "then run odin3-hdr-probe without arguments\n", stderr);
        return 2;
    }

    struct sigaction action = {.sa_handler = timeout};
    sigset_t signals;
    sigemptyset(&action.sa_mask);
    sigemptyset(&signals);
    sigaddset(&signals, SIGALRM);
    if (sigaction(SIGALRM, &action, NULL) || sigprocmask(SIG_UNBLOCK, &signals, NULL))
        fail("cannot install timeout");
    alarm(5);
    wl_log_set_handler_client(discard_log);
    struct wl_display *display = wl_display_connect(name);
    if (!display)
        fail("cannot connect to Wayland display");
    snapshot(display);
    wl_display_disconnect(display);
    print_snapshot();
    return 0;
}

/*
 * Native Wayland compositor microbench. One submitting thread, one opaque
 * 1920x1080 fullscreen EGL window, one full-surface ES2 draw per submission.
 * Run inside the isolated virtual session, with an explicit WAYLAND_DISPLAY:
 *   AURORA_ISOLATED_PROBE=1 ./odin3-present 120 180 30
 * An explicitly approved physical test can set AURORA_ALLOW_PHYSICAL_PROBE=1
 * instead. The environment declares the test type, it does not create a sandbox.
 * AURORA_PROBE_PRE_ROTATE=1 selects a second, single-output control. It draws
 * directly into a portrait buffer using the transform announced by wl_output.
 * This does not change the behavior of an unmodified game.
 *
 * "submit" is immediately before eglSwapBuffers, which commits the surface.
 * wp_presentation reports compositor presentation, not photons or input latency.
 * ZERO_COPY describes this buffer, not the entire display pipeline.
 */
#define _GNU_SOURCE
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES2/gl2.h>
#include <errno.h>
#include <inttypes.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/timerfd.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>
#include <wayland-egl.h>
#include "xdg-shell-client.h"
#include "presentation-time-client.h"
#include "text-input-client.h"

#define NS INT64_C(1000000000)
enum { WIDTH = 1920, HEIGHT = 1080 };

struct sample {
    int64_t submit, swap, presented, feedback, late;
    uint64_t seq;
    uint32_t flags, refresh;
    int slot;
    enum { PENDING, PRESENTED, DISCARDED } state;
};

/* All Wayland callbacks run on the same thread. Records stay alive until exit. */
static struct wl_display *display;
static struct wl_compositor *compositor;
static struct xdg_wm_base *wm;
static struct wp_presentation *presentation;
static struct wl_surface *surface;
static struct wl_egl_window *window;
static EGLDisplay egl;
static EGLSurface drawable;
static EGLint interval_min, red, green, blue, alpha, visual;
static bool enabled(const char *name);
static GLint phase;
static int tick_fd, pending, width, height;
static bool configured, fullscreen, pending_fullscreen;
static int pending_width, pending_height;
static clockid_t presentation_clock;
static bool got_clock;
static bool pre_rotate;
static int output_count, output_transform = -1, buffer_transform;
static uint32_t output_id;
static int buffer_w = WIDTH, buffer_h = HEIGHT;

static _Noreturn void fail(const char *message)
{
    /* Only fixed ASCII error strings are accepted. */
    printf("{\"ok\":false,\"error\":\"%s\"}\n", message);
    exit(1);
}

static void watchdog(int sig)
{
    (void)sig;
    static const char msg[] = "{\"ok\":false,\"error\":\"watchdog_timeout\"}\n";
    ssize_t ignored = write(STDOUT_FILENO, msg, sizeof(msg) - 1);
    (void)ignored;
    _exit(124);
}

static int64_t now(clockid_t clock)
{
    struct timespec ts;
    if (clock_gettime(clock, &ts) < 0)
        fail("unsupported_clock");
    return ts.tv_sec * NS + ts.tv_nsec;
}

static void ping(void *data, struct xdg_wm_base *base, uint32_t serial)
{
    (void)data;
    xdg_wm_base_pong(base, serial);
}

static void clock_id(void *data, struct wp_presentation *p, uint32_t id)
{
    (void)data; (void)p;
    presentation_clock = (clockid_t)id;
    got_clock = true;
}

static void geometry(void *data, struct wl_output *out, int32_t x, int32_t y,
                     int32_t w, int32_t h, int32_t subpixel, const char *make,
                     const char *model, int32_t transform)
{
    (void)data; (void)out; (void)x; (void)y; (void)w; (void)h;
    (void)subpixel; (void)make; (void)model;
    if (surface && output_transform != transform)
        fail("output_transform_changed");
    output_transform = transform;
}

static void mode(void *data, struct wl_output *out, uint32_t flags, int32_t w,
                 int32_t h, int32_t refresh)
{
    (void)data; (void)out; (void)flags; (void)w; (void)h; (void)refresh;
}

/* Synthetic text sink for the private headless fixture only. Do not read
 * the seat's keyboard, surrounding text, clipboard or any real window. */
static bool text_probe, protected_field, text_enabled, received, accepted;
static struct wl_seat *text_seat;
static struct zwp_text_input_manager_v3 *text_manager;

static void text_capabilities(void *data, struct wl_seat *seat, uint32_t capabilities)
{
    (void)data; (void)seat; (void)capabilities;
}

static void text_enter(void *data, struct zwp_text_input_v3 *input, struct wl_surface *target)
{
    (void)data;
    if (target != surface || text_enabled)
        fail("unexpected_text_focus");
    text_enabled = true;
    zwp_text_input_v3_enable(input);
    zwp_text_input_v3_set_content_type(input,
        protected_field ? ZWP_TEXT_INPUT_V3_CONTENT_HINT_SENSITIVE_DATA : ZWP_TEXT_INPUT_V3_CONTENT_HINT_NONE,
        protected_field ? ZWP_TEXT_INPUT_V3_CONTENT_PURPOSE_PASSWORD : ZWP_TEXT_INPUT_V3_CONTENT_PURPOSE_NORMAL);
    zwp_text_input_v3_set_cursor_rectangle(input, 60, 72, 680, 48);
    zwp_text_input_v3_commit(input);
    puts("{\"input\":\"entered\"}");
    fflush(stdout);
}

static void text_leave(void *data, struct zwp_text_input_v3 *input, struct wl_surface *target)
{
    (void)data; (void)input;
    if (target != surface)
        fail("unexpected_text_leave");
    text_enabled = false;
    puts("{\"input\":\"left\"}");
    fflush(stdout);
}

static void text_preedit(void *data, struct zwp_text_input_v3 *input,
                         const char *text, int32_t begin, int32_t end)
{
    (void)data; (void)input; (void)begin; (void)end;
    if (text && *text)
        fail("uncommitted_text_received");
}

static void text_receive(void *data, struct zwp_text_input_v3 *input, const char *text)
{
    (void)data; (void)input;
    if (!text_enabled || protected_field || received || !text || strcmp(text, "你好游戏库"))
        fail("invalid_text_commit");
    received = true;
}

static void text_delete(void *data, struct zwp_text_input_v3 *input, uint32_t before, uint32_t after)
{
    (void)data; (void)input; (void)before; (void)after;
    fail("unexpected_text_deletion");
}

static void text_done(void *data, struct zwp_text_input_v3 *input, uint32_t serial)
{
    (void)data; (void)input; (void)serial;
    if (received && !accepted) {
        accepted = true;
        puts("{\"input\":\"accepted\"}");
        fflush(stdout);
    }
}

static void text_start(void)
{
    static const struct zwp_text_input_v3_listener events = {
        .enter = text_enter, .leave = text_leave, .preedit_string = text_preedit,
        .commit_string = text_receive, .delete_surrounding_text = text_delete, .done = text_done
    };
    if (!text_seat || !text_manager)
        fail("text_input_missing");
    struct zwp_text_input_v3 *input =
        zwp_text_input_manager_v3_get_text_input(text_manager, text_seat);
    if (!input || zwp_text_input_v3_add_listener(input, &events, NULL) < 0)
        fail("text_input_setup");
}

static void global(void *data, struct wl_registry *registry, uint32_t id,
                   const char *name, uint32_t version)
{
    (void)data;
    static const struct wl_output_listener outputs = { .geometry = geometry, .mode = mode };
    static const struct xdg_wm_base_listener wm_events = { .ping = ping };
    static const struct wp_presentation_listener clock_events = { .clock_id = clock_id };
    if (text_probe && !text_manager && !strcmp(name, zwp_text_input_manager_v3_interface.name)) {
        text_manager = wl_registry_bind(registry, id, &zwp_text_input_manager_v3_interface, 1);
    } else if (text_probe && !text_seat && !strcmp(name, wl_seat_interface.name)) {
        static const struct wl_seat_listener seat_events = { .capabilities = text_capabilities };
        text_seat = wl_registry_bind(registry, id, &wl_seat_interface, 1);
        if (!text_seat || wl_seat_add_listener(text_seat, &seat_events, NULL) < 0)
            fail("text_seat_setup");
    } else if (!compositor && !strcmp(name, wl_compositor_interface.name)) {
        compositor = wl_registry_bind(registry, id, &wl_compositor_interface,
                                      version >= 2 ? 2 : 1);
    } else if (pre_rotate && !strcmp(name, wl_output_interface.name)) {
        if (++output_count != 1)
            fail("pre_rotation_requires_one_output");
        output_id = id;
        struct wl_output *out = wl_registry_bind(registry, id, &wl_output_interface, 1);
        if (!out || wl_output_add_listener(out, &outputs, NULL) < 0)
            fail("output_bind");
    } else if (!wm && !strcmp(name, xdg_wm_base_interface.name)) {
        wm = wl_registry_bind(registry, id, &xdg_wm_base_interface, 1);
        if (!wm || xdg_wm_base_add_listener(wm, &wm_events, NULL) < 0)
            fail("xdg_bind");
    } else if (!presentation && !strcmp(name, wp_presentation_interface.name)) {
        presentation = wl_registry_bind(registry, id, &wp_presentation_interface, 1);
        if (!presentation || wp_presentation_add_listener(presentation, &clock_events, NULL) < 0)
            fail("presentation_bind");
    }
}

static void removed(void *data, struct wl_registry *registry, uint32_t id)
{
    (void)data; (void)registry;
    if (pre_rotate && output_count && id == output_id)
        fail("output_removed");
}

static void top_configure(void *data, struct xdg_toplevel *top, int32_t w,
                          int32_t h, struct wl_array *states)
{
    (void)data; (void)top;
    pending_width = w;
    pending_height = h;
    pending_fullscreen = false;
    uint32_t *state;
    wl_array_for_each(state, states)
        if (*state == XDG_TOPLEVEL_STATE_FULLSCREEN)
            pending_fullscreen = true;
}

static void configure(void *data, struct xdg_surface *xdg, uint32_t serial)
{
    (void)data;
    width = pending_width;
    height = pending_height;
    fullscreen = pending_fullscreen;
    configured = true;
    xdg_surface_ack_configure(xdg, serial);
}

static void close_requested(void *data, struct xdg_toplevel *top)
{
    (void)data; (void)top;
    fail("compositor_closed_window");
}

static bool ready(void)
{
    /* A zero configure dimension means that the client chooses that size. */
    return configured && fullscreen && (!width || width == WIDTH) &&
           (!height || height == HEIGHT);
}

static void sync_output(void *data, struct wp_presentation_feedback *f,
                        struct wl_output *output)
{
    (void)data; (void)f; (void)output;
}

static void presented(void *data, struct wp_presentation_feedback *f,
                      uint32_t sec_hi, uint32_t sec_lo, uint32_t nsec,
                      uint32_t refresh, uint32_t seq_hi, uint32_t seq_lo,
                      uint32_t flags)
{
    struct sample *s = data;
    uint64_t sec = ((uint64_t)sec_hi << 32) | sec_lo;
    if (nsec >= NS || sec > (uint64_t)((INT64_MAX - nsec) / NS))
        fail("invalid_presentation_time");
    s->presented = (int64_t)sec * NS + nsec;
    s->feedback = now(presentation_clock);
    s->flags = flags;
    s->refresh = refresh;
    s->seq = ((uint64_t)seq_hi << 32) | seq_lo;
    s->state = PRESENTED;
    --pending;
    wp_presentation_feedback_destroy(f);
}

static void discarded(void *data, struct wp_presentation_feedback *f)
{
    struct sample *s = data;
    s->state = DISCARDED;
    s->feedback = now(presentation_clock);
    --pending;
    wp_presentation_feedback_destroy(f);
}

enum wait_for { CONFIGURE, FULLSCREEN, DEADLINE, DRAIN };

/* Keep servicing pings, configure events and feedback even between submissions.
 * Re-arm from the original origin, never from the end of the previous frame. */
static void wait_until(enum wait_for goal, int64_t deadline)
{
    struct itimerspec timer = { .it_value = { deadline / NS, deadline % NS } };
    if (timerfd_settime(tick_fd, TFD_TIMER_ABSTIME, &timer, NULL) < 0)
        fail("timer_arm");
    for (;;) {
        while (wl_display_prepare_read(display) != 0)
            if (wl_display_dispatch_pending(display) < 0)
                fail("wayland_dispatch");
        struct pollfd p[2] = {
            { .fd = wl_display_get_fd(display), .events = POLLIN },
            { .fd = tick_fd, .events = POLLIN }
        };
        if (wl_display_flush(display) < 0) {
            if (errno != EAGAIN)
                fail("wayland_flush");
            p[0].events |= POLLOUT;
        }
        if ((goal == CONFIGURE && configured) || (goal == FULLSCREEN && ready()) ||
            (goal == DRAIN && !pending)) {
            wl_display_cancel_read(display);
            return;
        }
        int rc;
        do {
            rc = poll(p, 2, -1);
        } while (rc < 0 && errno == EINTR);
        if (rc < 0 || ((p[0].revents | p[1].revents) & (POLLERR | POLLHUP | POLLNVAL)))
            fail("display_or_timer_lost");
        if (p[0].revents & POLLIN) {
            if (wl_display_read_events(display) < 0)
                fail("wayland_read");
        } else {
            wl_display_cancel_read(display);
        }
        if (wl_display_dispatch_pending(display) < 0)
            fail("wayland_dispatch");
        if (p[1].revents & POLLIN)
            return;
    }
}

static void setup_wayland(void)
{
    static const struct wl_registry_listener globals = {
        .global = global, .global_remove = removed
    };
    static const struct xdg_surface_listener surface_events = { .configure = configure };
    static const struct xdg_toplevel_listener top_events = {
        .configure = top_configure, .close = close_requested
    };
    display = wl_display_connect(NULL);
    if (!display)
        fail("wayland_connect");
    struct wl_registry *registry = wl_display_get_registry(display);
    if (!registry || wl_registry_add_listener(registry, &globals, NULL) < 0 ||
        wl_display_roundtrip(display) < 0 || wl_display_roundtrip(display) < 0)
        fail("wayland_registry");
    if (!wm || !compositor)
        fail("missing_xdg_shell_or_compositor");
    if (!presentation || !got_clock)
        fail("missing_wp_presentation");
    (void)now(presentation_clock);

    surface = wl_compositor_create_surface(compositor);
    if (!surface)
        fail("surface_create");
    if (pre_rotate) {
        if (wl_surface_get_version(surface) < WL_SURFACE_SET_BUFFER_TRANSFORM_SINCE_VERSION ||
            (output_transform != WL_OUTPUT_TRANSFORM_90 &&
             output_transform != WL_OUTPUT_TRANSFORM_270))
            fail("expected_rotated_panel");
        buffer_w = HEIGHT;
        buffer_h = WIDTH;
        buffer_transform = output_transform;
        wl_surface_set_buffer_transform(surface, buffer_transform);
    }
    if (text_probe && !enabled("AURORA_PROBE_TEXT_LATE"))
        text_start();
    struct xdg_surface *xdg = xdg_wm_base_get_xdg_surface(wm, surface);
    if (!xdg || xdg_surface_add_listener(xdg, &surface_events, NULL) < 0)
        fail("xdg_surface");
    struct xdg_toplevel *top = xdg_surface_get_toplevel(xdg);
    if (!top || xdg_toplevel_add_listener(top, &top_events, NULL) < 0)
        fail("xdg_toplevel");
    xdg_toplevel_set_app_id(top, "org.aurora.Odin3Present");
    xdg_toplevel_set_title(top, "Aurora presentation probe");
    xdg_toplevel_set_fullscreen(top, NULL);
    struct wl_region *region = wl_compositor_create_region(compositor);
    if (!region)
        fail("opaque_region");
    wl_region_add(region, 0, 0, WIDTH, HEIGHT);
    wl_surface_set_opaque_region(surface, region);
    wl_region_destroy(region);
    wl_surface_commit(surface);
    wait_until(CONFIGURE, now(CLOCK_MONOTONIC) + 4 * NS);
    if (!configured)
        fail("xdg_configure_timeout");
}

static GLuint compile(GLenum type, const char *source)
{
    GLuint shader = glCreateShader(type);
    glShaderSource(shader, 1, &source, NULL);
    glCompileShader(shader);
    GLint ok = 0;
    glGetShaderiv(shader, GL_COMPILE_STATUS, &ok);
    if (!ok)
        fail("shader_compile");
    return shader;
}

static void draw(int slot, int hz)
{
    glUniform1f(phase, (float)(slot % (hz * 4)) / (hz * 4));
    glDrawArrays(GL_TRIANGLES, 0, 3);
    if (glGetError() != GL_NO_ERROR)
        fail("gles_draw");
}

static void setup_egl(void)
{
    /* The explicit Wayland platform rules out accidentally testing Xwayland. */
    egl = eglGetPlatformDisplay(EGL_PLATFORM_WAYLAND_KHR, display, NULL);
    if (egl == EGL_NO_DISPLAY || !eglInitialize(egl, NULL, NULL) ||
        !eglBindAPI(EGL_OPENGL_ES_API))
        fail("egl_wayland_display");
    const EGLint attributes[] = {
        EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT,
        EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_NONE
    };
    EGLConfig config = NULL;
    EGLint count;
    if (!eglChooseConfig(egl, attributes, NULL, 0, &count) || count < 1 || count > 4096)
        fail("egl_config_count");
    EGLConfig *modes = calloc((size_t)count, sizeof(*modes));
    if (!modes || !eglChooseConfig(egl, attributes, modes, count, &count))
        fail("egl_choose_config");
    /* EGL component sizes are minima. A request for 8 bits may select 10.
     * Preserve the original first match for the control. In the 8-bit
     * trial require exact RGBA8888 with no MSAA and keep the visual ID as
     * evidence only. EGL does not prove the KMS plane format. */
    const bool rgba8 = enabled("AURORA_PROBE_RGBA8");
    for (EGLint i = 0; i < count; i++) {
        EGLint samples;
        if (!eglGetConfigAttrib(egl, modes[i], EGL_RED_SIZE, &red) ||
            !eglGetConfigAttrib(egl, modes[i], EGL_GREEN_SIZE, &green) ||
            !eglGetConfigAttrib(egl, modes[i], EGL_BLUE_SIZE, &blue) ||
            !eglGetConfigAttrib(egl, modes[i], EGL_ALPHA_SIZE, &alpha) ||
            !eglGetConfigAttrib(egl, modes[i], EGL_SAMPLE_BUFFERS, &samples))
            fail("egl_config_format");
        if (rgba8 && (red != 8 || green != 8 || blue != 8 || alpha != 8 || samples != 0))
            continue;
        config = modes[i];
        break;
    }
    free(modes);
    if (!config)
        fail("egl_missing_rgba8888");
    if (!eglGetConfigAttrib(egl, config, EGL_MIN_SWAP_INTERVAL, &interval_min) ||
        !eglGetConfigAttrib(egl, config, EGL_NATIVE_VISUAL_ID, &visual))
        fail("egl_config");
    const EGLint attrs[] = { EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE };
    EGLContext context = eglCreateContext(egl, config, EGL_NO_CONTEXT, attrs);
    window = wl_egl_window_create(surface, buffer_w, buffer_h);
    if (context == EGL_NO_CONTEXT || !window)
        fail("egl_context_or_window");
    drawable = eglCreatePlatformWindowSurface(egl, config, window, NULL);
    if (drawable == EGL_NO_SURFACE || !eglMakeCurrent(egl, drawable, drawable, context) ||
        !eglSwapInterval(egl, 0))
        fail("egl_drawable");
    EGLint w, h;
    if (!eglQuerySurface(egl, drawable, EGL_WIDTH, &w) ||
        !eglQuerySurface(egl, drawable, EGL_HEIGHT, &h) || w != buffer_w || h != buffer_h)
        fail("egl_wrong_extent");

    GLuint program = glCreateProgram();
    glAttachShader(program, compile(GL_VERTEX_SHADER,
        "attribute vec2 position; void main(){gl_Position=vec4(position,0.,1.);}"));
    glAttachShader(program, compile(GL_FRAGMENT_SHADER,
        "precision mediump float; uniform float phase; uniform mat3 uv; void main(){"
        "vec2 p=(uv*vec3(gl_FragCoord.xy,1.)).xy;"
        "gl_FragColor=vec4(0.12+p.x*0.23,0.18+p.y*0.30,"
        "0.28+0.22*abs(phase*2.-1.),1.);}"));
    glBindAttribLocation(program, 0, "position");
    glLinkProgram(program);
    GLint linked = 0;
    glGetProgramiv(program, GL_LINK_STATUS, &linked);
    if (!linked)
        fail("shader_link");
    glUseProgram(program);
    phase = glGetUniformLocation(program, "phase");
    /* Inverse mapping in bottom-left GL coordinates, column-major. */
    const GLfloat x = 1.f / buffer_w, y = 1.f / buffer_h;
    const GLfloat normal[] = { x,0,0, 0,y,0, 0,0,1 };
    const GLfloat ccw[] = { 0,-x,0, y,0,0, 0,1,1 };
    const GLfloat cw[] = { 0,x,0, -y,0,0, 1,0,1 };
    glUniformMatrix3fv(glGetUniformLocation(program, "uv"), 1, GL_FALSE,
        buffer_transform == WL_OUTPUT_TRANSFORM_90 ? ccw :
        buffer_transform == WL_OUTPUT_TRANSFORM_270 ? cw : normal);
    static const GLfloat triangle[] = { -1, -1, 3, -1, -1, 3 };
    glViewport(0, 0, buffer_w, buffer_h);
    glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, triangle);
    glEnableVertexAttribArray(0);
    /* Some compositors grant fullscreen only after mapping the first buffer.
     * This identical bootstrap frame is outside both warmup and measurement. */
    draw(0, 60);
    if (!eglSwapBuffers(egl, drawable))
        fail("egl_bootstrap");
    wait_until(FULLSCREEN, now(CLOCK_MONOTONIC) + 3 * NS);
    if (!ready())
        fail("fullscreen_1920x1080_not_granted");
}

static void submit(struct sample *s, int hz, int64_t origin, int *slot)
{
    static const struct wp_presentation_feedback_listener events = {
        .sync_output = sync_output, .presented = presented, .discarded = discarded
    };
    wait_until(DEADLINE, origin + *slot * NS / hz);
    if (!ready())
        fail("fullscreen_or_size_changed");
    /* Do not burst queued frames to compensate for a late swap or scheduler. */
    const int elapsed = (int)((now(CLOCK_MONOTONIC) - origin) * hz / NS);
    if (elapsed > *slot)
        *slot = elapsed;
    s->slot = (*slot)++;
    draw(s->slot, hz);
    struct wp_presentation_feedback *f = wp_presentation_feedback(presentation, surface);
    if (!f || wp_presentation_feedback_add_listener(f, &events, s) < 0)
        fail("request_feedback");
    ++pending;
    int64_t before = now(CLOCK_MONOTONIC);
    s->late = before - (origin + s->slot * NS / hz);
    s->submit = now(presentation_clock);
    if (!eglSwapBuffers(egl, drawable))
        fail("egl_swap");
    s->swap = now(CLOCK_MONOTONIC) - before;
}

static int totals(const struct sample *samples, int n, int first_slot)
{
    int shown = 0, discarded_count = 0, vsync = 0, zero_copy = 0, hw_clock = 0, hw_completion = 0;
    for (int i = 0; i < n; ++i) {
        const struct sample *s = &samples[i];
        if (s->state == DISCARDED)
            ++discarded_count;
        if (s->state != PRESENTED)
            continue;
        ++shown;
        vsync += !!(s->flags & WP_PRESENTATION_FEEDBACK_KIND_VSYNC);
        zero_copy += !!(s->flags & WP_PRESENTATION_FEEDBACK_KIND_ZERO_COPY);
        hw_clock += !!(s->flags & WP_PRESENTATION_FEEDBACK_KIND_HW_CLOCK);
        hw_completion += !!(s->flags & WP_PRESENTATION_FEEDBACK_KIND_HW_COMPLETION);
    }
    printf("{\"submitted\":%d,\"presented\":%d,\"discarded\":%d,\"timed_out\":%d,"
           "\"missed_slots\":%d,\"zero_copy\":%d,\"hw_clock\":%d,"
           "\"hw_completion\":%d,\"vsync\":%d}",
           n, shown, discarded_count, n - shown - discarded_count,
           n ? samples[n - 1].slot + 1 - first_slot - n : 0,
           zero_copy, hw_clock, hw_completion, vsync);
    return shown;
}

static int report(const struct sample *samples, int hz, int n, int warmup, bool isolated)
{
    printf("{\"protocol\":\"wp_presentation\",\"scope\":\"%s\","
           "\"size\":[%d,%d],\"fullscreen\":true,\"hz\":%d,\"clock_id\":%d,"
           "\"buffer\":[%d,%d],\"wl_transform\":%d,"
           "\"rgb_bits\":[%d,%d,%d],\"alpha_bits\":%d,\"egl_visual\":%d,"
           "\"swap_interval_request\":0,\"swap_interval_min\":%d,"
           "\"submit_point\":\"before_eglSwapBuffers\",\"warmup\":",
           isolated ? "isolated" : "physical_opt_in", WIDTH, HEIGHT, hz,
           (int)presentation_clock, buffer_w, buffer_h, buffer_transform,
           red, green, blue, alpha, visual, interval_min);
    totals(samples, warmup, 0);
    printf(",\"measured\":");
    int shown = totals(samples + warmup, n, warmup ? samples[warmup-1].slot + 1 : 0);
    const char *error = pending ? "feedback_timeout" : !shown ? "no_presented_frames" : NULL;
    if (error)
        printf(",\"ok\":false,\"error\":\"%s\"", error);
    else
        printf(",\"ok\":true");
    printf(",\"columns\":[\"slot\",\"state\",\"submit_ns\",\"present_ns\","
           "\"submit_to_present_ns\",\"interval_ns\",\"swap_ns\",\"late_ns\","
           "\"feedback_delay_ns\",\"refresh_ns\",\"sequence\",\"flags\"],\"frames\":[");
    /* Rows cover measured frames only. Intervals skip discarded/timed-out rows,
     * and never span the warmup boundary. Negative measurements stay visible. */
    int64_t previous = 0;
    bool have_previous = false;
    for (int i = 0; i < n; ++i) {
        const struct sample *s = &samples[warmup + i];
        printf("%s[%d,\"%s\",%" PRId64 ",", i ? "," : "", s->slot,
               s->state == PRESENTED ? "presented" :
               s->state == DISCARDED ? "discarded" : "timeout", s->submit);
        if (s->state == PRESENTED) {
            printf("%" PRId64 ",%" PRId64 ",", s->presented, s->presented - s->submit);
            if (have_previous)
                printf("%" PRId64, s->presented - previous);
            else
                printf("null");
            previous = s->presented;
            have_previous = true;
        } else {
            printf("null,null,null");
        }
        printf(",%" PRId64 ",%" PRId64 ",", s->swap, s->late);
        if (s->state != PENDING)
            printf("%" PRId64, s->feedback - s->submit);
        else
            printf("null");
        if (s->state == PRESENTED)
            printf(",%" PRIu32 ",%" PRIu64 ",%" PRIu32 "]", s->refresh, s->seq, s->flags);
        else
            printf(",null,null,null]");
    }
    puts("]}");
    return error ? 1 : 0;
}

static int number(const char *s, int min, int max)
{
    char *end;
    long n = strtol(s, &end, 10);
    if (s == end || *end || n < min || n > max)
        fail("invalid_numeric_argument");
    return (int)n;
}

static bool enabled(const char *name)
{
    const char *value = getenv(name);
    return value && !strcmp(value, "1");
}

int main(int argc, char **argv)
{
    if (argc < 2 || argc > 4)
        fail("usage: odin3-present 60|120 [frames] [warmup]");
    int hz = number(argv[1], 60, 120);
    if (hz != 60 && hz != 120)
        fail("expected_60_or_120_hz");
    int n = argc > 2 ? number(argv[2], 1, 7200) : 180;
    int warmup = argc > 3 ? number(argv[3], 0, 1200) : 30;
    bool isolated = enabled("AURORA_ISOLATED_PROBE");
    pre_rotate = enabled("AURORA_PROBE_PRE_ROTATE");
    text_probe = enabled("AURORA_PROBE_TEXT");
    protected_field = enabled("AURORA_PROBE_PROTECTED");
    if (text_probe && (!isolated || !enabled("AURORA_PROBE_HOLD") ||
        access("/dev/input", F_OK) == 0 || access("/dev/dri/card1", F_OK) == 0 ||
        !getenv("XDG_RUNTIME_DIR") || strcmp(getenv("XDG_RUNTIME_DIR"), "/tmp/run")))
        fail("text_sink_requires_virtual_fixture");
    const char *socket_name = getenv("WAYLAND_DISPLAY");
    if ((!isolated && !enabled("AURORA_ALLOW_PHYSICAL_PROBE")) ||
        !socket_name || !*socket_name || getenv("WAYLAND_SOCKET"))
        fail("explicit_wayland_display_and_opt_in_required");

    /* Bound blocking EGL driver calls and roundtrips as well as poll waits. */
    struct sigaction action = { .sa_handler = watchdog };
    sigemptyset(&action.sa_mask);
    if (sigaction(SIGALRM, &action, NULL) < 0)
        fail("watchdog_setup");
    alarm(12 + 2 * (n + warmup + hz - 1) / hz);
    tick_fd = timerfd_create(CLOCK_MONOTONIC, TFD_CLOEXEC | TFD_NONBLOCK);
    struct sample *samples = calloc((size_t)n + warmup, sizeof(*samples));
    if (tick_fd < 0 || !samples)
        fail("probe_setup");
    setup_wayland();
    setup_egl();

    int slot = 0;
    int64_t origin = now(CLOCK_MONOTONIC) + NS / hz;
    for (int i = 0; i < n + warmup; ++i)
        submit(&samples[i], hz, origin, &slot);
    wait_until(DRAIN, now(CLOCK_MONOTONIC) + 2 * NS);
    if (!ready())
        fail("fullscreen_or_size_changed");
    /* An isolated menu stress test needs an occluding, stationary game.
     * Keep the last actually presented buffer mapped, answer pings and
     * configure events, and do not queue any more GPU work. */
    if (isolated && enabled("AURORA_PROBE_HOLD")) {
        if (samples[n + warmup - 1].state != PRESENTED)
            fail("no_static_frame");
        if (text_probe && enabled("AURORA_PROBE_TEXT_LATE"))
            text_start();
        alarm(46);
        puts("{\"stationary\":true,\"fullscreen\":true}");
        fflush(stdout);
        wait_until(DEADLINE, now(CLOCK_MONOTONIC) + 42 * NS);
        _exit(0);
    }
    alarm(0);
    int rc = report(samples, hz, n, warmup, isolated);
    /* This is a one-shot process. Never tear down a blocked driver or dispatch
     * additional feedback after closing the sample set. */
    fflush(stdout);
    _exit(rc);
}
